//! Our own history of the conversations, for the screen. It keeps what an agent told us and later forgot,
//! such as the messages before a compaction. It never reads the files of an agent.

mod around;
mod carried;
mod delete;
mod forks;
mod index;
mod item;
mod merge;
mod page;
mod pictures;
mod prompts;
mod rewind;
mod search;
mod store;
mod told;
mod unused;
mod work;

use std::{
    collections::{HashMap, HashSet},
    mem,
    num::NonZeroUsize,
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use anyhow::Result;
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{sync::Notify, time::sleep};

pub use around::{Around, Step};
pub use delete::{Fork, Kept, Size};
pub use forks::Last;
pub use item::{Item, Role};
pub use prompts::PromptVersion;
pub use search::{Found, Hit, Place, Search, Writer};
pub use store::{About, ClosedChat, Conversation, Message, Owner, Page, Store};
pub use work::{Work, told_part_length};

use crate::{
    convert::meta::{BACKGROUND, FROM_CORE, PARENT_CALL, TIME, add_meta},
    extensions::ENTRIES,
    journal::AgentLog,
    waiting::waiting,
};
use item::{key_of, key_of_call};
use rewind::rewound_to;
use told::{Replay, Told};
use work::{Extent, Look, Next, Rules, WorkId};

/// `_meta` of `replay_complete`: where the older part of the conversation ends.
const HISTORY: &str = "app.circus/history";
/// A message comes in many small parts. The file gets them together.
const SAVE_DELAY: Duration = Duration::from_millis(500);

fn tell(session: &str, update: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": { "sessionId": session, "update": update },
    })
}

/// The script that made this call.
fn script_of(update: &Value) -> &str {
    let id = update["toolCallId"].as_str().unwrap_or_default();
    id.rsplit_once('/').map_or(id, |(script, _)| script)
}

/// The newest call that runs this code. An agent can run the same code twice, so a call with the calls of another
/// script does not count.
fn call_with(code: &str, updates: &[Value], script: &str) -> Option<String> {
    let is_of_another = |call: &Value| {
        let mut inner = updates.iter().filter(|update| update["_meta"][PARENT_CALL] == *call);
        inner.any(|update| script_of(update) != script)
    };
    let mut calls = updates.iter().rev().filter(|update| update["rawInput"]["code"] == code);
    let call = calls.find(|update| !is_of_another(&update["toolCallId"]))?;
    call["toolCallId"].as_str().map(str::to_owned)
}

/// Writes down what one agent tells, and tells the stored conversation in place of its replay. A slow disk stops the
/// methods that use the store, so call them only where a thread may wait. [`Self::sent`] never waits.
pub struct Recorder {
    agent: String,
    store: Arc<Store>,
    log: AgentLog,
    /// Each update of a replay has a time. So an update without one is live, also while a replay is on its way.
    has_dated_replays: bool,
    /// The lock stays taken while the store reads and writes.
    state: Mutex<State>,
    /// What `state` does not know yet.
    sent: Mutex<Vec<Sent>>,
    /// A block of work can be finished now, or the interface got older ones.
    work_changed: Notify,
}

/// A message to the agent that the history needs.
enum Sent {
    ReplayRequest { id: String, session: String },
    ForkRequest { id: String, source: String, cursor: Option<String> },
    FromCore { session: String, text: String },
}

/// How the tool that runs a script names the call of the agent.
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum Script {
    Call {
        call: String,
    },
    /// OpenCode does not tell its tools the ID of the call.
    Code {
        session: String,
        code: String,
    },
}

#[derive(Default)]
struct State {
    sessions: HashMap<String, Session>,
    /// Requests for a replay without an answer, with their sessions.
    requests: HashMap<String, String>,
    /// Requests for a fork without an answer, with what the fork shares.
    forks: HashMap<String, Last>,
    saves_soon: bool,
    /// Work whose line failed.
    failed_work: HashSet<WorkId>,
}

#[derive(Default)]
struct Session {
    /// The items that this host saw. Another one starts from its beginning, also if the file has it:
    /// a host can hear the last work of an agent again.
    seen: HashSet<String>,
    /// Items that the file does not have yet.
    changed: Vec<Item>,
    /// What the agent told since the request for a replay.
    replay: Option<Retold>,
    /// Where the part begins that the interface has. Without it, the interface has everything.
    start: Option<String>,
    works: bool,
    /// The last turn reached its end. A stopped one did not.
    is_over: bool,
    /// Something changed since the last look for work without a line.
    may_have_work: bool,
    /// Where the next look for work begins. Without it, the look begins at `start`.
    next_look: Option<Next>,
}

impl Session {
    fn has_script(&self, id: &str, script: &Script) -> bool {
        match script {
            Script::Call { call } => self.seen.contains(&key_of_call(call)),
            Script::Code { session, .. } => session == id,
        }
    }
}

struct Retold {
    replay: Replay,
    /// The live updates of items that this host did not see before. They happened while no host was there.
    events: Replay,
}

impl Retold {
    /// `folder` is for the files of a long conversation.
    fn new(folder: &Path) -> Self {
        Self { replay: Replay::new(folder.to_owned()), events: Replay::new(folder.to_owned()) }
    }

    /// An agent tells an item that is not over by its live updates only, and its replay leaves the item out.
    fn is_only_in_events(&self, key: &str) -> bool {
        self.events.has(key) && !self.replay.has(key)
    }

    /// The agent went back while it told the conversation. A cursor from before these updates is older than all of them.
    fn rewind(&mut self, cursor: &str) {
        self.replay.rewind(cursor);
        if !self.events.rewind(cursor) {
            self.events.clear();
        }
    }

    /// The events know what is not over yet, and a dated replay knows the times.
    fn finish(self, is_dated: bool) -> Result<Told> {
        let (mut told, events) = (self.replay.finish(), self.events.finish());
        if is_dated {
            return told.merge(&events);
        }
        // Here both use the same IDs and no item is in both. The same text in two items is no reason to join them.
        told.append(&events)?;
        Ok(told)
    }
}

impl Recorder {
    pub fn new(agent: &str, store: Arc<Store>, log: AgentLog, has_dated_replays: bool) -> Self {
        Self {
            agent: agent.to_owned(),
            store,
            log,
            has_dated_replays,
            state: Mutex::default(),
            sent: Mutex::default(),
            work_changed: Notify::new(),
        }
    }

    /// Notices a message to the agent that asks for a replay or that Core wrote.
    pub fn sent(&self, message: &Value) {
        let params = &message["params"];
        let Some(session) = params["sessionId"].as_str() else {
            return;
        };
        let mut sent = self.sent.lock().expect("no code panics while it holds the messages");
        if params["_meta"][FROM_CORE] == true {
            let blocks = params["prompt"].as_array().into_iter().flatten();
            let text = blocks.filter_map(|block| block["text"].as_str()).collect();
            sent.push(Sent::FromCore { session: session.to_owned(), text });
        }
        if message["method"] == "session/fork" {
            let cursor = params["cursorId"].as_str().map(str::to_owned);
            sent.push(Sent::ForkRequest { id: message["id"].to_string(), source: session.to_owned(), cursor });
        }
        if !params["replayFrom"].is_null() {
            sent.push(Sent::ReplayRequest { id: message["id"].to_string(), session: session.to_owned() });
        }
    }

    /// Takes a message of the agent. Returns the messages that the interface gets in its place, if it does not
    /// get the message itself.
    pub fn take(self: &Arc<Self>, message: &Value) -> Option<Vec<Value>> {
        if message["method"].is_null() {
            let id = message["id"].to_string();
            let mut state = self.state();
            if let (Some(last), Some(fork)) = (state.forks.remove(&id), message["result"]["sessionId"].as_str()) {
                self.note_failure(self.store.link(self.of(fork), &last));
            }
            let session = state.requests.remove(&id)?;
            drop(state);
            let mut messages = self.end_replay(&session)?;
            messages.push(message.clone());
            return Some(messages);
        }
        if message["method"] == ENTRIES {
            self.keep_entries(&message["params"]);
            return None;
        }
        if message["method"] != "session/update" {
            return None;
        }
        let update = &message["params"]["update"];
        let session = message["params"]["sessionId"].as_str()?;
        if update["sessionUpdate"] == "replay_complete" {
            return self.end_replay(session);
        }

        if update["sessionUpdate"] == "state_update" {
            self.take_state(session, update);
            return None;
        }

        if let Some(cursor) = rewound_to(update) {
            self.rewind(session, cursor);
            return None;
        }

        // A list next to the conversation, not a part of it. The core remembers it.
        if !update["_meta"][BACKGROUND].is_null() {
            return None;
        }

        let key = key_of(update)?;
        let mut state = self.state();
        let State { sessions, saves_soon, .. } = &mut *state;
        let known = sessions.entry(session.to_owned()).or_default();
        let is_live = self.has_dated_replays && update["_meta"][TIME].is_null();
        if let Some(retold) = &mut known.replay {
            let continues = !self.has_dated_replays && retold.is_only_in_events(&key);
            if !is_live && !continues {
                self.note_failure(retold.replay.take(key, update));
                return Some(Vec::new());
            }
            if !known.seen.contains(&key) {
                // It continues what happened while no host was there.
                self.note_failure(retold.events.take(key, update));
                return Some(Vec::new());
            }
        }
        // The end of the replay tells the interface everything at once.
        let is_told_later = known.replay.is_some();
        self.keep(session, known, saves_soon, key, update);
        is_told_later.then(Vec::new)
    }

    /// Takes a call that a script of the agent made. Returns the ID of the call that runs the script, and the message
    /// for the interface. Returns nothing while the agent did not tell that call, or tells the conversation again: the
    /// interface must know the outer call first.
    pub fn take_inner(self: &Arc<Self>, script: &Script, update: &Value) -> Option<(String, Value)> {
        let key = key_of(update)?;
        let mut state = self.state();
        let State { sessions, saves_soon, .. } = &mut *state;
        let (session, known) = sessions.iter_mut().find(|(id, known)| known.has_script(id, script))?;
        if known.replay.is_some() {
            return None;
        }
        let parent = match script {
            Script::Call { call } => call.clone(),
            Script::Code { code, .. } => {
                self.save_session(session, known);
                let page = self.store.page(self.of(session), None);
                let page = page.unwrap_or_else(|error| self.failed(&error).unwrap_or_default());
                call_with(code, &page.updates, script_of(update))?
            }
        };
        let mut update = update.clone();
        add_meta(&mut update, PARENT_CALL, &parent.as_str().into());
        self.keep(session, known, saves_soon, key, &update);
        Some((parent, tell(session, &update)))
    }

    /// The session whose agent ran the script. Nothing if its process is gone, or if nobody opened the chat since the
    /// start of the host.
    pub fn open_session(&self, script: &Script) -> Option<String> {
        let state = self.state();
        let (id, session) = state.sessions.iter().find(|(id, session)| session.has_script(id, script))?;
        let is_open = session.replay.is_none() && !session.seen.is_empty();
        is_open.then(|| id.clone())
    }

    fn keep(self: &Arc<Self>, id: &str, session: &mut Session, saves_soon: &mut bool, key: String, update: &Value) {
        let is_new = !session.seen.contains(&key);
        self.record(id, session, key, update);
        if is_new {
            self.look_for_work(session);
        }
        if !mem::replace(saves_soon, true) {
            tokio::spawn(self.clone().save_soon());
        }
    }

    /// Takes an update that the agent made before this host found it. The interface gets it only as a part of the
    /// replay that it asked for.
    pub fn take_past(&self, message: &Value) {
        let params = &message["params"];
        let update = &params["update"];
        if let (Some(session), Some(cursor)) = (params["sessionId"].as_str(), rewound_to(update)) {
            return self.rewind(session, cursor);
        }
        let (Some(session), Some(key)) = (params["sessionId"].as_str(), key_of(update)) else {
            return;
        };
        let mut state = self.state();
        let known = state.sessions.entry(session.to_owned()).or_default();
        match &mut known.replay {
            Some(retold) => self.note_failure(retold.events.take(key, update)),
            None => self.record(session, known, key, update),
        }
    }

    /// The part of the conversation before the item with this key, or the last part.
    pub fn page(&self, session: &str, before: Option<&str>) -> Result<Page> {
        self.save();
        let page = self.store.page(self.of(session), before)?;
        if let Some(known) = self.state().sessions.get_mut(session) {
            known.start.clone_from(&page.before);
            self.look_for_all_work(known);
        }
        Ok(page)
    }

    /// The end of the conversation, for the host itself: no interface has it because of this.
    pub fn newest(&self, session: &str) -> Result<Vec<Value>> {
        self.save();
        Ok(self.store.page(self.of(session), None)?.updates)
    }

    /// The next process of the session tells its last work again from the beginning, also if this host heard a
    /// part of it.
    pub fn session_ended(&self, id: &str) {
        // The request for a replay can get its error after this, and what it heard must not count as seen then.
        self.end_replay(id);
        if let Some(session) = self.state().sessions.get_mut(id) {
            self.save_session(id, session);
            session.seen.clear();
        }
    }

    /// Writes everything that waits.
    pub fn save(&self) {
        let mut state = self.state();
        state.saves_soon = false;
        for (id, session) in &mut state.sessions {
            self.save_session(id, session);
        }
    }

    /// Returns when there can be work for [`Self::next_work`].
    pub async fn work_changed(&self) {
        self.work_changed.notified().await;
    }

    pub fn wake(&self) {
        self.work_changed.notify_one();
    }

    /// The newest finished work that the interface has and that has no line yet. A block with more calls than
    /// `part_size` has parts.
    pub fn next_work(&self, part_size: NonZeroUsize) -> Option<Work> {
        loop {
            let (id, start, next, is_over, failed) = {
                let mut state = self.state();
                let State { sessions, failed_work, .. } = &mut *state;
                let mut changed = sessions.iter_mut().filter(|(_, session)| session.replay.is_none());
                let (id, session) = changed.find(|(_, session)| session.may_have_work)?;
                // It can change again while its items are read.
                session.may_have_work = false;
                // Under the same lock as `is_over`: else the turn can end between them, and its last steps are missing.
                self.save_session(id, session);
                (id.clone(), session.start.clone(), session.next_look.clone(), session.is_over, failed_work.clone())
            };
            let rules = Rules { is_over, part_size, skipped: &failed };
            let look = self.look(&id, start.as_deref(), next.as_ref(), &rules);
            if let Some(session) = self.state().sessions.get_mut(&id) {
                // Else something changed meanwhile, perhaps also where to begin.
                if !session.may_have_work {
                    session.next_look = look.next;
                }
                session.may_have_work |= look.work.is_some();
            }
            if look.work.is_some() {
                return look.work;
            }
        }
    }

    /// Reads only what can still need a line: a working agent adds a step every few seconds, and its conversation can
    /// have many megabytes.
    fn look(&self, id: &str, start: Option<&str>, next: Option<&Next>, rules: &Rules) -> Look {
        let of = self.of(id);
        let since = |key| self.store.since(of, key).unwrap_or_else(|error| self.failed(&error).unwrap_or_default());
        if let Some(next) = next {
            let request = next.request.as_deref().and_then(|key| {
                let request = self.store.find(of, key);
                request.unwrap_or_else(|error| self.failed(&error))
            });
            if let Some(part) = next.part.as_deref().filter(|_| !rules.is_over)
                && let Some(look) = work::look_at_part(id, since(Some(part)), next, request.clone(), rules)
            {
                return look;
            }
            let items = since(Some(&next.block));
            if !items.is_empty() {
                return work::look(id, items, Some(next), request, rules);
            }
        }
        work::look(id, since(start), None, None, rules)
    }

    /// Keeps the line of a block or a part. Returns the message that tells it to the interface.
    pub fn keep_line(&self, work: &Work, line: &str) -> Result<Option<Value>> {
        let of = self.of(&work.session);
        // Nobody else may change the step meanwhile.
        let mut state = self.state();
        if let Some(session) = state.sessions.get_mut(&work.session) {
            self.save_session(&work.session, session);
        }
        let Some(mut step) = self.store.find(of, work.key())? else {
            return Ok(None);
        };
        let update = match work.extent {
            Extent::Block => step.set_line(line),
            Extent::Part => step.set_part_line(line, work.steps[work.steps.len() - 1].id()),
        };
        self.store.save_known(of, &step)?;
        Ok(Some(tell(&work.session, &update)))
    }

    /// The work stays without a line until the settings change.
    pub fn skip_work(&self, work: &Work) {
        self.state().failed_work.insert(work.id());
    }

    pub fn try_failed_work_again(&self) {
        let mut state = self.state();
        state.failed_work.clear();
        // The settings also tell how long a part is.
        for session in state.sessions.values_mut() {
            self.look_for_all_work(session);
        }
    }

    fn look_for_work(&self, session: &mut Session) {
        session.may_have_work = true;
        self.work_changed.notify_one();
    }

    /// Other items than the newest ones changed.
    fn look_for_all_work(&self, session: &mut Session) {
        session.next_look = None;
        self.look_for_work(session);
    }

    /// Forgets what the agent does not know any more.
    fn rewind(&self, id: &str, cursor: &str) {
        let mut state = self.state();
        let session = state.sessions.entry(id.to_owned()).or_default();
        self.save_session(id, session);
        if let Some(retold) = &mut session.replay {
            retold.rewind(cursor);
        }
        let removed =
            self.store.rewind(self.of(id), cursor).unwrap_or_else(|error| self.failed(&error).unwrap_or_default());
        session.seen.retain(|key| !removed.contains(key));
        session.next_look = None;
        if session.start.as_ref().is_some_and(|start| removed.contains(start)) {
            session.start = None;
        }
    }

    fn keep_entries(&self, params: &Value) {
        let session = params["sessionId"].as_str().unwrap_or_default();
        let entries = params["entries"].as_array().map_or(&[][..], Vec::as_slice);
        if let Err(error) = self.store.keep_entries(self.of(session), entries) {
            self.failed::<()>(&error);
        }
    }

    fn take_state(&self, id: &str, update: &Value) {
        let is_over = update["state"] == "idle" && update["stopReason"] != "cancelled";
        let mut state = self.state();
        let session = state.sessions.entry(id.to_owned()).or_default();
        session.works = update["state"] != "idle";
        session.is_over = is_over;
        if is_over {
            self.look_for_work(session);
        }
    }

    fn record(&self, id: &str, session: &mut Session, key: String, update: &Value) {
        let now = format!("{:.3}", Timestamp::now());
        if let Some(item) = session.changed.iter_mut().rfind(|item| item.key == key) {
            return item.apply(update, Some(&now));
        }

        let is_seen = session.seen.contains(&key);
        let stored = self.store.find(self.of(id), &key).unwrap_or_else(|error| self.failed(&error));
        let item = match stored {
            Some(mut item) if is_seen => {
                item.apply(update, Some(&now));
                item
            }
            stored => {
                let mut item = Item::new(key.clone(), update, Some(&now));
                if let Some(stored) = stored {
                    item.keep_known(&stored);
                }
                item
            }
        };
        session.seen.insert(key);
        session.changed.push(item);
    }

    /// Returns the last part of the stored conversation, as the agent would tell it.
    fn end_replay(&self, id: &str) -> Option<Vec<Value>> {
        let mut state = self.state();
        let session = state.sessions.get_mut(id)?;
        let retold = session.replay.take()?;
        self.save_session(id, session);
        let of = self.of(id);
        let now = self.has_dated_replays.then(|| format!("{:.3}", Timestamp::now()));
        let told = retold.finish(self.has_dated_replays);
        let page = told.and_then(|told| {
            session.seen.extend(told.outlines().iter().map(|item| item.key.clone()));
            let page = self.store.merge(of, &told, now.as_deref()).and_then(|()| self.store.page(of, None));
            page.or_else(|error| {
                self.failed::<()>(&error);
                // Without the history, the interface gets everything that the agent told.
                let updates = told.iter().map(|item| Ok(item?.update)).collect::<Result<_>>()?;
                Ok(Page { updates, ..Page::default() })
            })
        });
        let Page { updates, before, .. } = page.unwrap_or_else(|error| self.failed(&error).unwrap_or_default());
        session.start.clone_from(&before);
        self.look_for_all_work(session);

        let complete = json!({
            "sessionUpdate": "replay_complete",
            "_meta": { HISTORY: { "before": before } },
        });
        let updates = updates.iter().chain([&complete]);
        Some(updates.map(|update| tell(id, update)).collect())
    }

    async fn save_soon(self: Arc<Self>) {
        sleep(SAVE_DELAY).await;
        waiting(move || self.save()).await;
    }

    fn save_session(&self, id: &str, session: &mut Session) {
        if session.changed.is_empty() {
            return;
        }
        match self.store.save(self.of(id), &session.changed) {
            Ok(()) => session.changed.clear(),
            // They wait for the next time.
            Err(error) => {
                self.failed::<()>(&error);
            }
        }
    }

    /// The conversation goes on without its history.
    fn failed<T>(&self, error: &anyhow::Error) -> Option<T> {
        self.log.note(format!("The history failed: {error:#}"));
        None
    }

    fn note_failure(&self, result: Result<()>) {
        if let Err(error) = result {
            self.failed::<()>(&error);
        }
    }

    fn of<'a>(&'a self, session: &'a str) -> Conversation<'a> {
        Conversation { agent: &self.agent, session }
    }

    /// The state with everything that was sent until now. So it knows each request before the agent answers it.
    fn state(&self) -> MutexGuard<'_, State> {
        let mut state = self.state.lock().expect("no code panics while it holds the history");
        let sent = mem::take(&mut *self.sent.lock().expect("no code panics while it holds the messages"));
        for sent in sent {
            match sent {
                Sent::ReplayRequest { id, session } => {
                    state.requests.insert(id, session.clone());
                    // Two windows can ask one after the other. The past comes only once.
                    let replay = &mut state.sessions.entry(session).or_default().replay;
                    replay.get_or_insert_with(|| Retold::new(self.store.folder()));
                }
                // The source can go on before the agent answers, and the fork does not know that part.
                Sent::ForkRequest { id, source, cursor } => {
                    let works = state.sessions.get_mut(&source).is_some_and(|session| {
                        self.save_session(&source, session);
                        session.works
                    });
                    let last = self.store.last_shared(self.of(&source), cursor.as_deref(), works);
                    if let Some(last) = last.unwrap_or_else(|error| self.failed(&error)) {
                        state.forks.insert(id, last);
                    }
                }
                Sent::FromCore { session, text } => {
                    if let Err(error) = self.store.keep_core_message(self.of(&session), &text) {
                        self.failed::<()>(&error);
                    }
                }
            }
        }
        state
    }
}
