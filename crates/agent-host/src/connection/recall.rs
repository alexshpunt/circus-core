//! The records of the memory that help with a message. The message never waits for them: it takes them along if they are
//! ready in time, for example while it waits behind the work. Else they follow with the result of the next tool, when the
//! hook of the agent asks for them, see [crate::later]. What comes after the last tool of the turn is dropped. A process
//! without the hook gets only what is ready in time, and nothing searches for a message that it has already.

use std::{
    collections::{HashMap, HashSet},
    fmt::Debug,
    mem,
    sync::{Mutex, MutexGuard},
};

use futures_util::future::{BoxFuture, join_all};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::task::AbortHandle;

use super::Connection;
use crate::{
    asides::{self, prompt_of},
    convert::meta::FROM_CORE,
    history::{Item, Role},
    list::Chat,
    waiting::waiting,
};

/// The beginning of a message tells the agent which one the later records belong to.
const MAX_QUOTE_CHARS: usize = 80;

pub trait Recall: Debug + Send + Sync {
    /// Whether a search can find something now. Without this, nothing searches.
    fn is_on(&self) -> bool;

    /// Nothing if no record helps. It has a time limit of its own.
    fn recall(&self, asked: Asked) -> BoxFuture<'_, Option<Recalled>>;

    /// Shows in the chat what became of a search.
    fn note(&self, chat: Chat, entry: Value) -> BoxFuture<'_, ()>;
}

pub struct Asked {
    pub chat: Chat,
    pub message: String,
    /// The last answer of the agent. A short message often means something in it.
    pub reply: String,
}

/// What a search brought: records, or the reason why it failed.
#[derive(Debug, Serialize, Deserialize)]
pub struct Recalled {
    /// What the agent has to know. Nothing if the search failed.
    pub text: Option<String>,
    /// For the chat.
    pub entry: Value,
}

#[derive(Default)]
pub struct Searches {
    /// By the ID of the session.
    turns: Mutex<HashMap<String, Turn>>,
    /// The sessions whose hook asked already. A process can get the hook after its start, such as with a reload of Pi.
    asked: Mutex<HashSet<String>>,
}

#[derive(Default)]
struct Turn {
    is_working: bool,
    /// In the order of their messages.
    searches: Vec<Search>,
}

struct Search {
    request: Value,
    words: String,
    /// The agent has the message.
    is_given: bool,
    /// The turn of the message is over.
    is_late: bool,
    found: Option<Recalled>,
    task: AbortHandle,
}

impl Searches {
    fn all(&self) -> MutexGuard<'_, HashMap<String, Turn>> {
        self.turns.lock().expect("no code panics while it holds the searches")
    }

    fn asked(&self) -> MutexGuard<'_, HashSet<String>> {
        self.asked.lock().expect("no code panics while it holds the sessions")
    }

    /// The process of the session is gone.
    pub(super) fn forget(&self, session: &str) {
        self.asked().remove(session);
        if let Some(mut turn) = self.all().remove(session) {
            turn.stop(|_| true);
        }
    }
}

impl Turn {
    /// Ends these searches. Nobody hears of them again.
    fn stop(&mut self, is_over: impl Fn(&Search) -> bool) {
        self.searches.retain(|search| {
            let stays = !is_over(search);
            if !stays {
                search.task.abort();
            }
            stays
        });
    }

    fn take(&mut self, is_wanted: impl Fn(&Search) -> bool) -> Option<Search> {
        let index = self.searches.iter().position(is_wanted)?;
        Some(self.searches.remove(index))
    }

    /// The agent rests. Returns what it did not get in time.
    fn end(&mut self) -> Vec<Value> {
        self.is_working = false;
        for search in &mut self.searches {
            search.is_late |= search.is_given;
        }
        let searches = mem::take(&mut self.searches).into_iter();
        let (late, rest): (Vec<_>, _) = searches.partition(|search| search.is_late && search.found.is_some());
        self.searches = rest;
        late.into_iter().filter_map(|search| search.found).map(late_entry).collect()
    }
}

fn late_entry(Recalled { mut entry, .. }: Recalled) -> Value {
    entry["isLate"] = json!(true);
    entry
}

/// The words of a message of the user. An agent searches the memory itself for the rest: Circus writes only notices, and a
/// parent writes to its helper without the mark of Core, but with a tag.
pub(super) fn words_of(message: &Value) -> Option<String> {
    if message["params"]["_meta"][FROM_CORE] == true {
        return None;
    }
    let texts: Vec<_> = prompt_of(message)?.iter().filter_map(|block| block["text"].as_str()).collect();
    Some(texts.join("\n")).filter(|text| !text.trim().is_empty() && !text.trim_start().starts_with("<circus from=\""))
}

/// The agent has the message already, so the records say which one it was.
fn with_quote(words: &str, records: &str) -> String {
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
    let start: String = words.chars().take(MAX_QUOTE_CHARS).collect();
    let more = if start.len() < words.len() { "…" } else { "" };
    format!("The message: “{start}{more}”\n\n{records}")
}

impl Connection {
    /// Before the outbox gets this message of the interface: the message can wait there, and the search has this time.
    pub(super) fn prepare_records(&self, message: &Value) {
        let session = message["params"]["sessionId"].as_str().unwrap_or_default();
        match message["method"].as_str() {
            // A message for an agent at work can wait, so its records can still be in time.
            Some("session/prompt") if self.gets_later_records(session) || self.is_working(session) => {
                self.search(message, false);
            }
            // The outbox drops the messages that wait. Those that the agent has are a matter of [Self::give].
            Some("session/cancel") if message["params"]["_meta"][super::KEEP_WAITING] != true => {
                if let Some(turn) = self.searches.all().get_mut(session) {
                    turn.stop(|search| !search.is_given);
                }
            }
            Some("$/cancel_request") => {
                let request = &message["params"]["requestId"];
                self.searches.all().values_mut().for_each(|turn| turn.stop(|search| search.request == *request));
            }
            _ => {}
        }
    }

    /// Whoever calls this holds the lock of the outbox.
    pub(super) fn give(&self, mut message: Value, cause: Option<usize>) {
        self.rests.given(&message);
        let session = message["params"]["sessionId"].as_str().unwrap_or_default().to_owned();
        match message["method"].as_str() {
            // The turn is over, and its records must not come with the next one.
            Some("session/cancel" | "session/close") => {
                if let Some(turn) = self.searches.all().get_mut(&session) {
                    turn.stop(|search| search.is_given);
                }
            }
            Some("session/prompt") => self.add_records(&session, &mut message),
            _ => {}
        }
        self.pass(message, cause);
    }

    fn add_records(&self, session: &str, message: &mut Value) {
        let words = words_of(message);
        let gets_later = self.gets_later_records(session);
        let mut turns = self.searches.all();
        if let Some(turn) = turns.get_mut(session) {
            let request = &message["id"];
            // The user can change a message while it waits.
            turn.stop(|search| search.request == *request && Some(&search.words) != words.as_ref());
            if let Some(found) = turn.take(|search| search.request == *request && search.found.is_some()) {
                drop(turns);
                return self.add_found(session, message, found);
            }
            if !gets_later {
                turn.stop(|search| search.request == *request);
            }
            if let Some(search) = turn.searches.iter_mut().find(|search| search.request == *request) {
                search.is_given = true;
                return;
            }
        }
        drop(turns);
        if !gets_later {
            return;
        }
        // The message waited in a former host, or the user changed it.
        self.search(message, true);
    }

    /// A session without a process gets one for this message, and a new process has the hook.
    fn gets_later_records(&self, session: &str) -> bool {
        self.has_record_hook(session) != Some(false) || self.searches.asked().contains(session)
    }

    fn is_working(&self, session: &str) -> bool {
        self.searches.all().get(session).is_some_and(|turn| turn.is_working)
    }

    fn add_found(&self, session: &str, message: &mut Value, search: Search) {
        let Some(Recalled { text: Some(text), entry }) = search.found else { return };
        asides::MEMORY.add(message, &text);
        self.show(session, entry);
    }

    /// Before the agent ends. The next host does not know these searches.
    pub(super) async fn end_searches(&self) {
        let turns = mem::take(&mut *self.searches.all());
        let mut lost = Vec::new();
        for (session, mut turn) in turns {
            let count = turn.searches.iter().filter(|search| search.is_given && !search.is_late).count();
            turn.stop(|_| true);
            lost.extend((0..count).map(|_| session.clone()));
        }
        let Some(recall) = &self.agent.recall else { return };
        let entry = json!({ "failed": "the agent ended before it could get the records" });
        join_all(lost.into_iter().map(|session| recall.note(self.chat(session), entry.clone()))).await;
    }

    /// The records for the message that the agent works on. Its hook asks after each tool, and only one of them gets them.
    pub fn later_records(&self, session: &str) -> Option<String> {
        self.searches.asked().insert(session.to_owned());
        let search = self.searches.all().get_mut(session)?.take(|search| search.is_given && search.found.is_some())?;
        let Recalled { text, entry } = search.found?;
        self.show(session, entry);
        text.map(|text| asides::LATER.block(&with_quote(&search.words, &text)))
    }

    /// Hears when the agent works and when it rests.
    pub(super) fn hear_turn(&self, message: &Value) {
        let update = &message["params"]["update"];
        let Some(state) = update["state"].as_str().filter(|_| update["sessionUpdate"] == "state_update") else {
            return;
        };
        let session = message["params"]["sessionId"].as_str().unwrap_or_default();
        let mut turns = self.searches.all();
        if state != "idle" {
            turns.entry(session.to_owned()).or_default().is_working = true;
            return;
        }
        // An agent can say again that it rests, after it got the next message.
        let Some(turn) = turns.get_mut(session).filter(|turn| turn.is_working) else { return };
        let late = turn.end();
        if turn.searches.is_empty() {
            turns.remove(session);
        }
        drop(turns);
        late.into_iter().for_each(|entry| self.show(session, entry));
    }

    fn search(&self, message: &Value, is_given: bool) {
        let home = self.agent.home.clone();
        let Some(recall) = self.agent.recall.clone() else { return };
        let (Some(words), Some(session)) = (words_of(message), message["params"]["sessionId"].as_str()) else { return };
        let Some(connection) = self.itself.upgrade() else { return };
        let (chat, request) = (self.chat(session.to_owned()), message["id"].clone());
        let home = home.filter(|home| self.is_elsewhere(home, &chat));
        if home.is_none() && !recall.is_on() {
            return;
        }
        let asked = words.clone();
        let mut turns = self.searches.all();
        let search = {
            let request = request.clone();
            self.runtime.spawn(async move {
                let session = chat.session.clone();
                let reply = connection.last_reply(&session).await;
                let asked = Asked { chat, message: asked, reply };
                let found = match &home {
                    Some(home) => home.recall(&asked).await,
                    None => Ok(recall.recall(asked).await),
                };
                let found = found.unwrap_or_else(|error| {
                    Some(Recalled { text: None, entry: json!({ "failed": format!("{error:#}") }) })
                });
                connection.found(&session, &request, found);
            })
        };
        let task = search.abort_handle();
        let search = Search { request, words, is_given, is_late: false, found: None, task };
        turns.entry(session.to_owned()).or_default().searches.push(search);
    }

    async fn last_reply(&self, session: &str) -> String {
        let (recorder, session) = (self.recorder.clone(), session.to_owned());
        let page = waiting(move || recorder.page(&session, None)).await;
        let updates = page.map(|page| page.updates).unwrap_or_else(|error| {
            self.log.note(format!("The memory does not know the last answer: {error:#}"));
            Vec::new()
        });
        let mut items = updates.into_iter().rev().map(|update| Item { key: String::new(), update });
        items.find(|item| item.role() == Role::Reply).map(|item| item.text()).unwrap_or_default()
    }

    fn found(&self, session: &str, request: &Value, found: Option<Recalled>) {
        let mut turns = self.searches.all();
        // A stop can be faster.
        let Some(turn) = turns.get_mut(session) else { return };
        let Some(search) = turn.searches.iter_mut().find(|search| search.request == *request) else { return };
        let is_late = search.is_late;
        match found {
            Some(found) if found.text.is_some() && !is_late => search.found = Some(found),
            _ => {
                turn.take(|search| search.request == *request);
                drop(turns);
                match found {
                    Some(found) if found.text.is_some() => self.show(session, late_entry(found)),
                    Some(failed) => self.show(session, failed.entry),
                    None => {}
                }
            }
        }
    }

    fn chat(&self, session: String) -> Chat {
        Chat { agent: self.agent.id.clone(), session }
    }

    fn show(&self, session: &str, entry: Value) {
        let Some(recall) = self.agent.recall.clone() else { return };
        let chat = self.chat(session.to_owned());
        self.runtime.spawn(async move { recall.note(chat, entry).await });
    }
}
