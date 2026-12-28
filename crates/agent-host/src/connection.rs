//! One running agent as the interface sees it: the ACP v2 handshake and the messages in both directions.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, Weak},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::{
    runtime::Handle,
    sync::{mpsc, oneshot},
    time::timeout,
};
use uuid::Uuid;

use crate::{
    acp::AcpAgent,
    agents::{AgentSpec, Protocol},
    convert::{
        DELIVERY, LETTER,
        meta::FROM_CORE,
        sink::{Converted, Told},
        text_block,
    },
    history::{Page, Recorder, Store},
    journal::{AgentLog, Direction, Entry, Journal},
    keeper::{Letter, Typed},
    pi::PiAgent,
    schema::{Handler, Part, Schema},
    summaries::{self, SettingsFile},
    waiting::waiting,
};

const PROTOCOL_VERSION: u64 = 2;
/// Starts the IDs of the requests that the host makes for itself.
pub const OWN_REQUEST: &str = "circus-host/";
const HANDSHAKE_LIMIT: Duration = Duration::from_secs(30);
/// A model that does not work must not start a process for each block of a long conversation.
const MAX_FAILED_LINES: usize = 3;

pub struct Connection {
    agent: AgentSpec,
    log: AgentLog,
    schema: Arc<Schema>,
    peer: Peer,
    recorder: Arc<Recorder>,
    settings: Arc<SettingsFile>,
    open_requests: Mutex<OpenRequests>,
    /// What the agent asked without an answer until now, in order.
    questions: Mutex<Questions>,
    /// The requests of the host itself without an answer, by their ID.
    own_requests: Mutex<HashMap<String, oneshot::Sender<Value>>>,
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

#[derive(Default)]
struct Questions {
    open: Vec<Value>,
    /// The IDs of those that were open when the interface asked for a replay, by the text of the ID of its request.
    before_replays: HashMap<String, Vec<Value>>,
}

impl Questions {
    fn sent(&mut self, message: &Value) {
        let params = &message["params"];
        if message["method"].is_null() {
            self.settle(&message["id"]);
        } else if !params["replayFrom"].is_null() {
            let of_session = self.open.iter().filter(|question| question["params"]["sessionId"] == params["sessionId"]);
            let asked = of_session.map(|question| question["id"].clone()).collect();
            self.before_replays.insert(message["id"].to_string(), asked);
        }
    }

    /// Returns the questions that the interface has to get again after this message. An agent does not repeat them in
    /// its replay, and the interface forgets what it had before the replay.
    fn told(&mut self, message: &Value) -> Vec<Value> {
        let id = &message["id"];
        if message["method"].is_null() {
            let asked = self.before_replays.remove(&id.to_string()).unwrap_or_default();
            return self.open.iter().filter(|question| asked.contains(&question["id"])).cloned().collect();
        }
        if message["method"] == "$/cancel_request" {
            self.settle(&message["params"]["requestId"]);
        } else if !id.is_null() {
            self.open.push(message.clone());
        }
        Vec::new()
    }

    fn settle(&mut self, id: &Value) {
        self.open.retain(|question| question["id"] != *id);
    }

    fn session_ended(&mut self, session: &str) {
        self.open.retain(|question| question["params"]["sessionId"] != session);
    }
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
        let log = AgentLog::new(&agent.id, journal);
        let has_dated_replays = agent.protocol == Protocol::PiRpc;
        let recorder = Arc::new(Recorder::new(&agent.id, store, log.clone(), has_dated_replays));
        let (sender, told) = mpsc::unbounded_channel();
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
        let connection = Arc::new(Self {
            agent,
            log,
            schema,
            peer,
            recorder,
            settings,
            open_requests: Mutex::default(),
            questions: Mutex::default(),
            own_requests: Mutex::default(),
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

    /// Sends one JSON-RPC message from the interface to the agent.
    pub fn send(&self, message: Value) -> Result<()> {
        if !self.is_alive() {
            bail!("{} does not run", self.agent.name);
        }
        let entry = Entry {
            problems: self.check_outgoing(&message),
            message: Some(message.clone()),
            ..self.log.entry(Direction::ToAgent)
        };
        let seq = self.log.add(&entry);

        self.recorder.sent(&message);
        self.questions().sent(&message);

        match &self.peer {
            Peer::Acp(agent) => agent.receive(message, seq),
            Peer::Pi(pi) => pi.receive(message, seq),
        }
        Ok(())
    }

    /// A part of the stored conversation, with everything that the agent told until now.
    pub fn page(&self, session: &str, before: Option<&str>) -> Result<Page> {
        self.recorder.page(session, before)
    }

    /// After this, the history has everything that the agent told until now.
    pub fn save(&self) {
        self.recorder.save();
    }

    /// Returns when the processes of the agent are gone.
    pub async fn stop(&self) {
        self.save_all().await;
        match &self.peer {
            Peer::Acp(agent) => agent.stop().await,
            Peer::Pi(pi) => pi.stop().await,
        }
    }

    /// Ends the connection. What has a keeper works on, everything else stops.
    pub async fn leave(&self) {
        self.save_all().await;
        match &self.peer {
            Peer::Acp(agent) => agent.leave().await,
            Peer::Pi(pi) => pi.leave().await,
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
            "capabilities": { "elicitation": { "form": {}, "url": {} } },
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
                Told::Message(Converted { message, cause, is_past }) => {
                    if is_past {
                        self.recorder.take_past(&message);
                    } else {
                        self.receive(message, cause);
                    }
                }
                Told::Typed { session, typed } => self.pass_typed(&session, typed),
                Told::SessionEnded(session) => {
                    self.recorder.session_ended(&session);
                    self.questions().session_ended(&session);
                }
                Told::Room(room) => self.log.release(room),
            }
        }
        // Wakes everyone who waits for an answer which cannot come any more.
        self.own_requests().clear();
    }

    /// The words of the user in the terminal go the same way as the ones in the window.
    fn pass_typed(&self, session: &str, typed: Typed) {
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
                "params": { "sessionId": session },
            }),
        };
        if let Err(error) = self.send(message) {
            self.log.note(format!("The terminal of {session} waits: {error:#}"));
        }
    }

    fn receive(&self, message: Value, cause: Option<usize>) {
        self.learn_models(&message["result"]["configOptions"]);
        let questions = self.questions().told(&message);
        self.pass(message, cause);
        for question in questions {
            self.deliver(question, cause);
        }
    }

    fn pass(&self, message: Value, cause: Option<usize>) {
        let Some(messages) = self.recorder.take(&message) else {
            return self.deliver(message, cause);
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
        let asked = message["id"].as_str().filter(|_| answers).and_then(|id| self.own_requests().remove(id));
        if let Some(asked) = asked {
            // Whoever asked can have reached the limit meanwhile.
            let _ = asked.send(message);
        }
    }

    fn own_requests(&self) -> MutexGuard<'_, HashMap<String, oneshot::Sender<Value>>> {
        self.own_requests.lock().expect("no code panics while it holds the requests")
    }

    fn questions(&self) -> MutexGuard<'_, Questions> {
        self.questions.lock().expect("no code panics while it holds the questions")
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
