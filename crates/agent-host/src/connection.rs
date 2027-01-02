//! One running agent as the interface sees it: the ACP v2 handshake and the messages in both directions.

mod compactions;
mod listeners;
mod prompts;
mod recall;
mod sizes;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, Weak},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::{
    runtime::Handle,
    sync::{mpsc, oneshot},
    time::{sleep, timeout},
};
use uuid::Uuid;

use crate::{
    acp::{self, AcpAgent},
    agents::{AgentSpec, Protocol},
    asides,
    convert::{
        DELIVERY, LETTER, WITHDRAW,
        meta::{FROM_CORE, add_meta},
        sink::{Converted, InnerCall, Told},
        text_block,
    },
    history::{Conversation, Page, Recorder, Script, Store},
    journal::{AgentLog, Direction, Entry, Journal},
    keeper::{Letter, Typed},
    outbox::{KEEP_WAITING, OUTBOX, Outbox, Step},
    pi::PiAgent,
    platform::machine_start,
    providers::{self, Providers},
    schema::{Handler, Part, Schema},
    summaries::{self, SettingsFile},
    waiting::waiting,
};
use compactions::Compactions;
pub use listeners::Listeners;
use listeners::Rests;
use prompts::Prompts;
use recall::Searches;
pub use recall::{Asked, Recall, Recalled};
use sizes::Sizes;

const PROTOCOL_VERSION: u64 = 2;
/// Starts the IDs of the requests that the host makes for itself.
pub const OWN_REQUEST: &str = "circus-host/";
const HANDSHAKE_LIMIT: Duration = Duration::from_secs(30);
/// A model that does not work must not start a process for each block of a long conversation.
const MAX_FAILED_LINES: usize = 3;
/// An agent that got a message says within this time that it works.
const WORK_BEGINS: Duration = Duration::from_secs(1);

pub struct Connection {
    agent: AgentSpec,
    log: AgentLog,
    schema: Arc<Schema>,
    peer: Peer,
    /// Only for an agent with many providers.
    providers: Option<Arc<Providers>>,
    recorder: Arc<Recorder>,
    settings: Arc<SettingsFile>,
    store: Arc<Store>,
    /// The lock keeps the messages to the agent in their order.
    outbox: Mutex<Outbox>,
    /// Leads to the thread that may wait for the disk. The agent holds the way open.
    told: mpsc::WeakUnboundedSender<Told>,
    runtime: Handle,
    itself: Weak<Self>,
    open_requests: Mutex<OpenRequests>,
    /// The requests of the host itself without an answer, by their ID.
    own_requests: Mutex<HashMap<String, oneshot::Sender<Value>>>,
    /// The sessions that open right now, by the ID of the request.
    resumes: Mutex<HashMap<String, String>>,
    prompts: Prompts,
    searches: Searches,
    compactions: Compactions,
    rests: Rests,
    sizes: Sizes,
}

/// What stands on the other side of the connection and speaks ACP v2.
enum Peer {
    Acp(AcpAgent),
    Pi(PiAgent),
}

/// Methods of the requests without an answer, by the text of their ID. An answer does not name its method.
#[derive(Default)]
struct OpenRequests {
    to_agent: HashMap<String, String>,
    from_agent: HashMap<String, String>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        // The task that writes the lines has to notice the end.
        self.recorder.wake();
    }
}

/// Works until the connection is gone.
async fn write_lines(connection: Weak<Connection>, recorder: Arc<Recorder>, settings: Arc<SettingsFile>) {
    let mut chosen = settings.follow();
    loop {
        tokio::select! {
            () = recorder.work_changed() => {}
            _ = chosen.changed() => {
                let recorder = recorder.clone();
                waiting(move || recorder.try_failed_work_again()).await;
            }
        }
        match connection.upgrade() {
            Some(connection) => connection.write_missing_lines().await,
            None => return,
        }
    }
}

impl Connection {
    /// Starts the agent and agrees on ACP v2 with it.
    pub async fn start(
        agent: AgentSpec,
        journal: Arc<Journal>,
        schema: Arc<Schema>,
        store: Arc<Store>,
        settings: Arc<SettingsFile>,
    ) -> Result<Arc<Self>> {
        let name = agent.name.clone();
        let agent = agent.with_adapter().await.with_context(|| format!("start {name}"))?;
        let log = AgentLog::new(&agent.id, journal);
        let has_dated_replays = agent.protocol == Protocol::PiRpc;
        let recorder = Arc::new(Recorder::new(&agent.id, store.clone(), log.clone(), has_dated_replays));
        let (sender, told) = mpsc::unbounded_channel();
        let weak_sender = sender.downgrade();
        let saved = {
            let (store, id) = (store.clone(), agent.id.clone());
            waiting(move || store.waiting(&id)).await.context("read the messages that wait")?
        };
        let peer = match agent.protocol {
            Protocol::AcpV2 | Protocol::AcpV1 => {
                let started = AcpAgent::start(&agent, log.clone(), sender, settings.clone());
                Peer::Acp(started.with_context(|| format!("start {}", agent.name))?)
            }
            Protocol::PiRpc => {
                let settings = settings.clone();
                Peer::Pi(PiAgent::new(&agent, log.clone(), sender, settings))
            }
        };
        let providers = Providers::of(&agent, weak_sender.clone(), settings.clone());
        let outbox = Outbox::new(saved);
        // The former host got these requests, and this one answers them.
        let kept = outbox.requests().map(|id| (id.to_string(), "session/prompt".to_owned()));
        let open_requests = OpenRequests { to_agent: kept.collect(), ..OpenRequests::default() };
        let connection = Arc::new_cyclic(|itself| Self {
            agent,
            log,
            schema,
            peer,
            providers,
            recorder,
            settings,
            store,
            outbox: Mutex::new(outbox),
            told: weak_sender,
            runtime: Handle::current(),
            itself: itself.clone(),
            open_requests: Mutex::new(open_requests),
            own_requests: Mutex::default(),
            resumes: Mutex::default(),
            prompts: Prompts::default(),
            searches: Searches::default(),
            compactions: Compactions::default(),
            rests: Rests::default(),
            sizes: Sizes::default(),
        });
        let (reader, runtime) = (connection.clone(), Handle::current());
        // A thread of its own, because the history waits for the disk after each message.
        thread::Builder::new().name(format!("told by {}", connection.agent.id)).spawn(move || {
            let _runtime = runtime.enter();
            reader.read_told(told);
        })?;

        if let Err(error) = connection.shake_hands().await {
            connection.stop().await;
            return Err(error);
        }
        if !connection.agent.ask_once.is_empty() {
            tokio::spawn(write_lines(
                Arc::downgrade(&connection),
                connection.recorder.clone(),
                connection.settings.clone(),
            ));
        }
        Ok(connection)
    }

    pub fn is_alive(&self) -> bool {
        match &self.peer {
            Peer::Acp(agent) => agent.is_alive(),
            Peer::Pi(pi) => pi.is_alive(),
        }
    }

    /// Whether the process of the session asks for records after its tools. Nothing if it has no process.
    fn has_record_hook(&self, session: &str) -> Option<bool> {
        match &self.peer {
            Peer::Acp(agent) => agent.has_record_hook(session),
            Peer::Pi(pi) => pi.has_record_hook(session),
        }
    }

    /// Sends one JSON-RPC message from the interface to the agent.
    pub fn send(&self, message: Value) -> Result<()> {
        if !self.is_alive() {
            bail!("{} does not run", self.agent.name);
        }
        let entry = Entry {
            problems: self.check_outgoing(&message),
            message: Some(acp::without_secrets(&message)),
            ..self.log.entry(Direction::ToAgent)
        };
        let seq = self.log.add(&entry);

        self.recorder.sent(&message);
        self.sizes.sent(&message);
        if let Some(forks) = &self.agent.forks {
            forks.asked(&self.agent.id, &message);
        }
        if message["method"] == "session/resume"
            && let Some(session) = message["params"]["sessionId"].as_str()
        {
            self.resumes().insert(message["id"].to_string(), session.to_owned());
            // The next message can come before the answer to this one.
            self.look_for_compaction(session);
        }

        self.prepare_records(&message);
        let mut outbox = self.outbox();
        let steps = outbox.send(&message, seq).unwrap_or_else(|| vec![Step::Give { message, cause: seq }]);
        self.perform(outbox.in_turn(steps));
        Ok(())
    }

    /// Gives the agent a message that waits for nothing any more.
    fn pass(&self, mut message: Value, cause: Option<usize>) {
        if let Some(routines) = &self.agent.routines {
            routines.add_results(&self.agent.id, &mut message);
        }
        self.remind(&mut message);
        if let Some(providers) = &self.providers
            && providers.receive(&message, cause)
        {
            return;
        }
        match &self.peer {
            Peer::Acp(agent) => agent.receive(message, cause),
            Peer::Pi(pi) => pi.receive(message, cause),
        }
    }

    /// Whoever calls this holds the lock of the outbox, so that the steps stay in their order.
    fn perform(&self, steps: Vec<Step>) {
        for step in steps {
            match step {
                Step::Give { message, cause } => self.give(message, cause),
                Step::Tell(message) => self.deliver(message, None),
                Step::Save { session, content } => match self.told.upgrade() {
                    Some(told) => {
                        // The receiver is gone only when the whole connection is.
                        let _ = told.send(Told::Waiting { session, content });
                    }
                    None => self.keep_waiting(&session, content.as_ref()),
                },
                Step::Look(session) => {
                    let connection = self.itself.clone();
                    self.runtime.spawn(async move {
                        sleep(WORK_BEGINS).await;
                        if let Some(connection) = connection.upgrade() {
                            let mut outbox = connection.outbox();
                            let steps = outbox.rested(&session);
                            connection.perform(outbox.in_turn(steps));
                        }
                    });
                }
            }
        }
    }

    fn keep_waiting(&self, session: &str, content: Option<&Value>) {
        let of = Conversation { agent: &self.agent.id, session };
        if let Err(error) = self.store.keep_waiting(of, content, &machine_start()) {
            self.log.note(format!("The next host cannot get the waiting messages of {session}: {error:#}"));
        }
    }

    fn outbox(&self) -> MutexGuard<'_, Outbox> {
        self.outbox.lock().expect("no code panics while it holds the messages")
    }

    /// A part of the stored conversation, with everything that the agent told until now.
    pub fn page(&self, session: &str, before: Option<&str>) -> Result<Page> {
        self.recorder.page(session, before)
    }

    /// Shows a call of a script inside of the call that runs the script, and returns the ID of the latter. `None` if the
    /// agent did not tell it yet.
    pub async fn show_inner(&self, call: Arc<InnerCall>) -> Option<String> {
        let (answer, parent) = oneshot::channel();
        self.told.upgrade()?.send(Told::Inner { call, answer }).ok()?;
        parent.await.ok()?
    }

    /// Gives a notice to the agent whose call ran the script: at once if it works, else it starts to work. Returns false
    /// if no open chat has that call.
    pub async fn give_notice(&self, script: Script, text: String) -> bool {
        let (answer, is_given) = oneshot::channel();
        let Some(told) = self.told.upgrade() else {
            return false;
        };
        told.send(Told::Notice { script, text, answer }).is_ok() && is_given.await.unwrap_or(false)
    }

    /// What fills the context of an open session, see the protocol. `None` if its agent tells only the total.
    pub async fn context(&self, session: &str) -> Result<Option<Value>> {
        match &self.peer {
            Peer::Acp(agent) => agent.context(session).await,
            Peer::Pi(pi) => pi.context(session).await.map_err(|failure| anyhow!("{failure}")),
        }
    }

    /// After this, the history has everything that the agent told until now.
    pub fn save(&self) {
        self.recorder.save();
    }

    /// Returns when the processes of the agent are gone.
    pub async fn stop(&self) {
        self.end_searches().await;
        self.save_all().await;
        self.end_login();
        match &self.peer {
            Peer::Acp(agent) => agent.stop().await,
            Peer::Pi(pi) => pi.stop().await,
        }
    }

    /// Ends the connection. What has a keeper works on, everything else stops.
    pub async fn leave(&self) {
        self.end_searches().await;
        self.save_all().await;
        self.end_login();
        match &self.peer {
            Peer::Acp(agent) => agent.leave().await,
            Peer::Pi(pi) => pi.leave().await,
        }
    }

    fn end_login(&self) {
        if let Some(providers) = &self.providers {
            providers.stop();
        }
    }

    async fn save_all(&self) {
        let recorder = self.recorder.clone();
        waiting(move || recorder.save()).await;
    }

    /// Makes a request of the host itself and returns its result.
    pub async fn ask(&self, method: &str, params: Value, limit: Duration) -> Result<Value> {
        let id = format!("{OWN_REQUEST}{}", Uuid::now_v7());
        let (sender, answer) = oneshot::channel();
        self.own_requests().insert(id.clone(), sender);
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let answer = match self.send(request) {
            Ok(()) => Ok(timeout(limit, answer).await),
            Err(error) => Err(error),
        };
        self.own_requests().remove(&id);

        let name = &self.agent.name;
        let mut answer = answer?
            .with_context(|| format!("{name} did not answer {method} in {} s", limit.as_secs()))?
            .with_context(|| format!("{name} exited before it answered {method}"))?;
        if let Some(error) = answer.get("error") {
            bail!("{name} refused {method}: {error}");
        }
        Ok(answer["result"].take())
    }

    async fn shake_hands(&self) -> Result<()> {
        let params = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "info": { "name": env!("CARGO_PKG_NAME"), "title": "Circus", "version": env!("CARGO_PKG_VERSION") },
            // An agent sends some messages only to a client that announces them. The cursors are the places where the user
            // can fork a conversation or go back to. The prompt suggestions stand above the message field.
            "capabilities": {
                // The host runs the login command of an agent, see `acp::login`.
                "auth": { "terminal": {} },
                "elicitation": { "form": {}, "url": {} },
                "session": { "cursors": {}, "rewind": {}, "promptSuggestions": {} },
            },
        });
        let answer = self.ask("initialize", params, HANDSHAKE_LIMIT).await?;
        let name = &self.agent.name;
        let version = &answer["protocolVersion"];
        if version != PROTOCOL_VERSION {
            bail!("{name} speaks ACP version {version}, not {PROTOCOL_VERSION}");
        }
        Ok(())
    }

    fn read_told(&self, mut told: mpsc::UnboundedReceiver<Told>) {
        while let Some(told) = told.blocking_recv() {
            match told {
                Told::Message(Converted { mut message, cause, is_past }) => {
                    self.offer_outbox(&mut message);
                    asides::hide(&mut message);
                    self.learn_size(&message);
                    if let Some(routines) = &self.agent.routines
                        && let Err(error) = routines.hear(&self.agent.id, &message)
                    {
                        self.log.note(format!("A clown gets the results of its routines again: {error:#}"));
                    }
                    if let Some(clowns) = &self.agent.clowns
                        && let Err(error) = clowns.hear(&self.agent.id, &message)
                    {
                        self.log.note(format!("A clown gets its instructions again: {error:#}"));
                    }
                    if let Some((instructions, _)) = self.agent.instructed()
                        && let Err(error) = instructions.hear(&self.agent.id, &message)
                    {
                        self.log.note(format!("A chat gets its instructions again: {error:#}"));
                    }
                    if let Peer::Acp(agent) = &self.peer {
                        agent.offer_logins(&mut message);
                    }
                    if !is_past
                        && let Some(forks) = &self.agent.forks
                        && let Err(error) = forks.hear(&self.agent.id, &message)
                    {
                        self.log.note(format!("A fork can miss that it is one, or hear it twice: {error:#}"));
                    }
                    if !is_past {
                        self.count_for_task(&message);
                        // Before the outbox gives the next message.
                        self.hear_turn(&message);
                        self.hear_rest(&message);
                    }
                    // The outbox hears the message first: the interface can answer it at once.
                    let is_kept = self.outbox().hear(&message);
                    if is_past {
                        self.recorder.take_past(&message);
                    } else if !is_kept {
                        // It waits for the disk, so nobody holds the outbox meanwhile.
                        self.receive(message, cause);
                    }
                    let mut outbox = self.outbox();
                    self.perform(outbox.interface_knows());
                }
                Told::Typed { session, typed } => {
                    self.pass_typed(&session, typed);
                }
                Told::SessionEnded(session) => {
                    self.recorder.session_ended(&session);
                    self.compactions.forget(&session);
                    self.sizes.forget(&session);
                    if let Some(tasks) = &self.agent.tasks
                        && let Err(error) = tasks.session_ended(&self.agent.id, &session)
                    {
                        self.log.note(format!("The time of a task is not kept: {error:#}"));
                    }
                    self.rests.forget(&session);
                    if let Some(clowns) = &self.agent.clowns {
                        clowns.ended(&self.agent.id, &session);
                    }
                    self.searches.forget(&session);
                    let mut outbox = self.outbox();
                    let steps = outbox.ended(&session);
                    self.perform(outbox.in_turn(steps));
                }
                Told::Waiting { session, content } => self.keep_waiting(&session, content.as_ref()),
                Told::Inner { call, answer } => {
                    let shown = self.recorder.take_inner(&call.script, &call.update);
                    let parent = shown.map(|(parent, message)| {
                        self.deliver(message, None);
                        parent
                    });
                    // Whoever asked can be gone meanwhile.
                    let _ = answer.send(parent);
                }
                Told::Notice { script, text, answer } => {
                    let session = self.recorder.open_session(&script);
                    let is_given = session.is_some_and(|session| {
                        let letter = Letter { id: Uuid::now_v7().to_string(), text, from_core: true };
                        self.pass_typed(&session, Typed::Message(letter))
                    });
                    let _ = answer.send(is_given);
                }
                Told::Room(room) => self.log.release(room),
                Told::Reached(reached) => {
                    // Whoever waited can be gone together with its session.
                    let _ = reached.send(());
                }
            }
        }
        // Wakes everyone who waits for an answer which cannot come any more.
        self.own_requests().clear();
    }

    /// The words of the user in the terminal go the same way as the ones in the window. Returns whether the agent runs.
    fn pass_typed(&self, session: &str, typed: Typed) -> bool {
        let message = match typed {
            Typed::Message(Letter { id, text, from_core }) => json!({
                "jsonrpc": "2.0",
                "id": format!("{LETTER}{id}"),
                "method": "session/prompt",
                "params": {
                    "sessionId": session,
                    "prompt": [text_block(&text)],
                    // The next host sends a message again that the agent did not take yet. It must stay one message.
                    "idempotencyKey": id,
                    "_meta": { DELIVERY: "steer", FROM_CORE: from_core },
                },
            }),
            Typed::Interrupt => json!({
                "jsonrpc": "2.0",
                "method": "session/cancel",
                "params": { "sessionId": session, "_meta": { KEEP_WAITING: true } },
            }),
        };
        let sent = self.send(message);
        if let Err(error) = &sent {
            self.log.note(format!("The terminal of {session} waits: {error:#}"));
        }
        sent.is_ok()
    }

    fn receive(&self, message: Value, cause: Option<usize>) {
        self.learn_models(&message["result"]["configOptions"]);
        let Some(messages) = self.recorder.take(&message) else {
            self.look_at_prompt(&message);
            self.deliver(message.clone(), cause);
            return self.hear_compactions(&message);
        };
        if messages.is_empty() {
            // The interface gets this update later, as a part of its item.
            for problem in self.check_incoming(&message) {
                self.log.note(format!("{problem}: {message}"));
            }
        }
        for message in messages {
            self.deliver(message, cause);
        }
    }

    fn learn_size(&self, message: &Value) {
        let learned = self.sizes.hear(message);
        if let Some((clowns, (model, size))) = self.agent.clowns.as_ref().zip(learned)
            && let Err(error) = clowns.keep_context_size(&self.agent.id, &model, size)
        {
            self.log.note(format!("The size of the context of {model} is not kept: {error:#}"));
        }
    }

    fn count_for_task(&self, message: &Value) {
        if let Some(tasks) = &self.agent.tasks
            && let Err(error) = tasks.hear(&self.agent.id, |session| self.sizes.model(session), message)
        {
            self.log.note(format!("The usage of a task is not kept: {error:#}"));
        }
    }

    /// The interface learns from the answer to `initialize` that messages can wait here.
    fn offer_outbox(&self, message: &mut Value) {
        if self.providers.is_some()
            && let Some(capabilities) = message.pointer_mut("/result/capabilities")
        {
            add_meta(capabilities, providers::CAPABILITY, &json!({}));
        }
        let Some(session) = message.pointer_mut("/result/capabilities/session").filter(|session| session.is_object())
        else {
            return;
        };
        self.outbox().set_gives_back(session["_meta"][WITHDRAW].is_object());
        add_meta(session, OUTBOX, &json!({}));
    }

    fn learn_models(&self, options: &Value) {
        if let Err(error) = self.settings.learn(&self.agent.id, options) {
            self.log.note(format!("The settings failed: {error:#}"));
        }
    }

    /// Gives a line to each finished work, the newest first. The user can switch this off meanwhile.
    async fn write_missing_lines(&self) {
        let mut failed_lines = 0;
        while failed_lines < MAX_FAILED_LINES && self.is_alive() {
            let settings = self.settings.get().summaries;
            let Some(choice) = settings.choice(&self.agent.id) else {
                return;
            };
            let (recorder, part_size) = (self.recorder.clone(), settings.part_size);
            let Some(work) = waiting(move || recorder.next_work(part_size)).await else {
                return;
            };
            let line = summaries::write_line(&self.agent.ask_once, &settings, choice, &work).await;
            let recorder = self.recorder.clone();
            let kept = waiting(move || {
                let kept = line.and_then(|line| recorder.keep_line(&work, &line));
                kept.map_err(|error| {
                    recorder.skip_work(&work);
                    error.context(format!("No line for {}", work.key()))
                })
            });
            match kept.await {
                Ok(told) => {
                    failed_lines = 0;
                    if let Some(message) = told {
                        self.deliver(message, None);
                    }
                }
                Err(error) => {
                    failed_lines += 1;
                    self.log.note(format!("{error:#}"));
                }
            }
        }
    }

    /// Gives the interface a message of the agent.
    fn deliver(&self, message: Value, cause: Option<usize>) {
        let entry = Entry {
            problems: self.check_incoming(&message),
            message: Some(message),
            cause,
            ..self.log.entry(Direction::FromAgent)
        };
        self.log.add(&entry);

        let message = entry.message.expect("the entry was made with a message");
        let answers = message.get("method").is_none();
        if answers && let Some(session) = self.resumes().remove(&message["id"].to_string()) {
            let is_open = message.get("result").is_some();
            if let Some(keepers) = &self.agent.keepers {
                keepers.opened(session, is_open);
            }
        }
        let asked = message["id"].as_str().filter(|_| answers).and_then(|id| self.own_requests().remove(id));
        if let Some(asked) = asked {
            // Whoever asked can have reached the limit meanwhile.
            let _ = asked.send(message);
        }
    }

    fn own_requests(&self) -> MutexGuard<'_, HashMap<String, oneshot::Sender<Value>>> {
        self.own_requests.lock().expect("no code panics while it holds the requests")
    }

    fn resumes(&self) -> MutexGuard<'_, HashMap<String, String>> {
        self.resumes.lock().expect("no code panics while it holds the sessions")
    }

    fn check_outgoing(&self, message: &Value) -> Vec<String> {
        let mut open = self.open_requests.lock().expect("no code panics while it holds the requests");
        let OpenRequests { to_agent, from_agent } = &mut *open;
        self.check(message, Handler::Agent, to_agent, from_agent)
    }

    fn check_incoming(&self, message: &Value) -> Vec<String> {
        let mut open = self.open_requests.lock().expect("no code panics while it holds the requests");
        let OpenRequests { to_agent, from_agent } = &mut *open;
        self.check(message, Handler::Client, from_agent, to_agent)
    }

    /// `sent` holds the open requests of the sender, `answered` the ones that the sender can answer.
    fn check(
        &self,
        message: &Value,
        receiver: Handler,
        sent: &mut HashMap<String, String>,
        answered: &mut HashMap<String, String>,
    ) -> Vec<String> {
        let id = message.get("id").map(Value::to_string);
        let null = Value::Null;

        if let Some(method) = message["method"].as_str() {
            let part = if id.is_some() { Part::Request } else { Part::Notification };
            if let Some(id) = id {
                sent.insert(id, method.to_owned());
            }
            return self.schema.problems(receiver, method, part, message.get("params").unwrap_or(&null));
        }

        let Some(method) = id.and_then(|id| answered.remove(&id)) else {
            return vec!["The answer has no open request".to_owned()];
        };
        match message.get("result") {
            Some(result) => self.schema.problems(receiver.other(), &method, Part::Result, result),
            None => Vec::new(),
        }
    }
}
