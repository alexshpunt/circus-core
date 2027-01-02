//! One process of the agent, with the requests in both directions that wait for an answer.

use std::{
    collections::HashMap,
    mem,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use serde_json::{Value, json};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::timeout,
};
use uuid::Uuid;

use super::{dialect::Dialect, members::Members};
use crate::{
    agent_process::{AgentProcess, Started},
    agents::{AgentSpec, Protocol},
    codemode::Toolset,
    convert::sink::{Converted, Failure, Sink},
    journal::{AgentLog, Direction, Entry},
    json_line,
    keeper::{Past, Pipe, Typed},
    process::Output,
};

const EXITED: &str = "The agent exited";
/// The process ends after this time also without the answer to `session/close`.
const CLOSE_LIMIT: Duration = Duration::from_secs(5);

pub struct Member {
    process: Arc<AgentProcess>,
    toolset: Toolset,
    log: AgentLog,
    sink: Sink,
    members: Arc<Members>,
    /// One lock for both directions keeps the messages in their order.
    state: Mutex<State>,
    /// Everything about the end of the process is said.
    ended: watch::Sender<bool>,
}

struct State {
    dialect: Dialect,
    /// The session, or the key of the process until the agent names the session. Empty for the process without one.
    name: Option<String>,
    is_initialized: bool,
    /// The process started here and can add to the instructions of its agent.
    takes_instructions: bool,
    /// It can work in more folders than its own.
    takes_folders: bool,
    /// The session was open here at least once.
    is_open: bool,
    has_ended: bool,
    /// The next host takes the process over.
    is_left: bool,
    /// By the text of their ID.
    requests: HashMap<String, Request>,
    /// By the ID that the interface knows.
    questions: HashMap<String, Question>,
    /// The questions to the former host. The interface gets them after the replay.
    unanswered: Vec<Value>,
    /// What the user typed in the terminal before the session was open here. Empty after that.
    typed: Option<Vec<Typed>>,
    /// An update of the host itself, for the moment when the session is open.
    notice: Option<Value>,
    /// How many lines the process printed since the host found or started it.
    printed: usize,
    /// How many of them the last checkpoint stands for.
    covered: usize,
}

struct Request {
    id: Value,
    purpose: Purpose,
}

/// Who waits for the answer to a request.
pub enum Purpose {
    Interface,
    /// The interface too. The answer opens the session, and the one to a new session names it.
    Open,
    /// The interface too. The request is a message from the terminal, with this ID in the keeper.
    Letter(String),
    Host(oneshot::Sender<Value>),
}

/// A request of the agent.
struct Question {
    /// The ID that the agent knows. It is unique only in its own process.
    id: Value,
    /// The request as the interface got it.
    request: Value,
    is_cancelled: bool,
}

impl Member {
    pub fn new(
        agent: &AgentSpec,
        name: Option<&str>,
        started: Started,
        log: AgentLog,
        sink: Sink,
        members: Arc<Members>,
    ) -> Arc<Self> {
        let Started { process, output, past, toolset } = started;
        let process = Arc::new(process);
        let mut dialect = match agent.protocol {
            Protocol::AcpV1 => Dialect::v1(process.clone(), log.clone(), agent.known_login()),
            Protocol::AcpV2 | Protocol::PiRpc => Dialect::v2(process.clone(), name),
        };
        if let Some(past) = &past {
            for update in dialect.continue_from(past) {
                let seq = log.add(&native(&log, Direction::FromAgent, update.clone()));
                sink.send_past(update, seq);
            }
        }

        let is_initialized = past.as_ref().is_some_and(was_initialized);
        let state = State {
            dialect,
            name: name.map(str::to_owned),
            is_initialized,
            takes_instructions: false,
            takes_folders: false,
            is_open: is_initialized,
            has_ended: false,
            is_left: false,
            requests: HashMap::new(),
            questions: HashMap::new(),
            unanswered: past.as_ref().map_or_else(Vec::new, unanswered),
            typed: Some(Vec::new()),
            notice: None,
            printed: past.as_ref().map_or(0, Past::output_lines),
            covered: 0,
        };
        let (state, ended) = (Mutex::new(state), watch::Sender::new(false));
        let member = Arc::new(Self { process, toolset, log, sink, members, state, ended });
        member.members.add(&member);
        tokio::spawn(member.clone().read(output));
        member
    }

    pub fn is_alive(&self) -> bool {
        self.process.is_alive()
    }

    /// Whether a session was opened here.
    pub fn is_open(&self) -> bool {
        self.state().is_open
    }

    pub fn has_record_hook(&self) -> bool {
        self.toolset.has_record_hook
    }

    /// Whether the next host can find the process and its session.
    pub fn outlives_host(&self) -> bool {
        matches!(*self.process, AgentProcess::Kept(_)) && self.is_open()
    }

    /// Leaves the process to the next host, with everything that it does from now on.
    pub fn leave(&self) {
        self.state().is_left = true;
    }

    /// Whether the process exists for this session. A process can also have sessions of subagents.
    pub fn is_of(&self, session: &str) -> bool {
        self.state().name.as_deref() == Some(session)
    }

    /// Agrees on the protocol, if nobody did it yet.
    pub async fn initialize(self: &Arc<Self>, params: &Value) -> Result<(), Failure> {
        if self.state().is_initialized {
            return Ok(());
        }
        let answer = self.call("initialize", params, None).await;
        let answer = answer.ok_or_else(|| Failure::internal(EXITED))?;
        if let Some(error) = answer.get("error") {
            return Err(Failure::from_error(error));
        }
        let abilities = &answer["result"]["capabilities"]["session"];
        let mut state = self.state();
        state.takes_instructions = abilities["systemPrompt"].is_object();
        state.takes_folders = abilities["additionalDirectories"].is_object();
        Ok(())
    }

    pub fn takes_instructions(&self) -> bool {
        self.state().takes_instructions
    }

    pub fn takes_folders(&self) -> bool {
        self.state().takes_folders
    }

    /// Tells the user something in the chat as soon as the session is open.
    pub fn tell_when_open(&self, notice: Value) {
        self.state().notice = Some(notice);
    }

    /// Passes a request that opens a session to the agent, with the tools of this process.
    pub fn open(self: &Arc<Self>, mut request: Value, cause: Option<usize>) {
        self.toolset.add_to(&mut request);
        self.forward(&request, cause, Purpose::Open);
    }

    /// Passes a message of the interface to the agent. The answer goes to the interface.
    pub fn forward(self: &Arc<Self>, message: &Value, cause: Option<usize>, purpose: Purpose) {
        let is_of_user = matches!(purpose, Purpose::Interface) && message["method"] == "session/prompt";
        let mut state = self.state();
        if let Some(id) = message.get("id") {
            if state.has_ended {
                self.sink.answer(id, Err(Failure::internal(EXITED)));
                return;
            }
            let request = Request { id: id.clone(), purpose };
            state.requests.insert(id.to_string(), request);
        }
        if is_of_user && let AgentProcess::Kept(process) = &*self.process {
            process.user_writes();
        }
        state.is_initialized |= message["method"] == "initialize";
        let opens = message["method"] == "session/resume" && state.has_question();
        let opened = if opens { state.dialect.open_with_question(message) } else { None };
        let told = opened.unwrap_or_else(|| state.dialect.send(message, cause));
        self.deliver_all(&mut state, told);
    }

    /// Hands the answer of the user to the agent. Returns `false` if this process did not ask.
    pub fn answer(self: &Arc<Self>, answer: &Value, cause: Option<usize>) -> bool {
        let mut state = self.state();
        let id = answer["id"].as_str().unwrap_or_default();
        let Some(question) = state.questions.remove(id) else {
            return false;
        };
        let mut answer = answer.clone();
        answer["id"] = question.id;
        let told = state.dialect.send(&answer, cause);
        self.deliver_all(&mut state, told);
        true
    }

    /// Passes the cancellation of a request on. Returns `false` if this process does not have the request.
    pub fn cancel_request(self: &Arc<Self>, message: &Value, cause: Option<usize>) -> bool {
        let mut state = self.state();
        let request = message["params"]["requestId"].to_string();
        if !state.requests.contains_key(&request) {
            return false;
        }
        let told = state.dialect.send(message, cause);
        self.deliver_all(&mut state, told);
        true
    }

    /// Closes the session and ends the process.
    pub async fn close(self: &Arc<Self>, session: &str, cause: Option<usize>) {
        let params = json!({ "sessionId": session });
        // The end of the process closes the session in any case.
        let _ = timeout(CLOSE_LIMIT, self.call("session/close", &params, cause)).await;
        self.stop().await;
    }

    /// Ends the process and returns when everything about its end is said.
    pub async fn stop(&self) {
        self.process.stop().await;
        let mut ended = self.ended.subscribe();
        // The sender lives as long as this value.
        let _ = ended.wait_for(|ended| *ended).await;
    }

    /// Makes a request of the host itself. Returns nothing if the process ends before it answers.
    async fn call(self: &Arc<Self>, method: &str, params: &Value, cause: Option<usize>) -> Option<Value> {
        let id = Uuid::now_v7().to_string();
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.log_own(&self.state(), Direction::ToAgent, &message);
        let (sender, answer) = oneshot::channel();
        self.forward(&message, cause, Purpose::Host(sender));
        answer.await.ok()
    }

    async fn read(self: Arc<Self>, mut output: mpsc::UnboundedReceiver<Output>) {
        while let Some(output) = output.recv().await {
            match output {
                // Only Pi has such answers.
                Output::Line(line) | Output::LongAnswer { line, .. } => self.receive(line),
                Output::Typed(typed) => self.take_typed(typed),
                Output::Room(room) => self.sink.release(room),
                Output::ErrorLine(line) => self.log.text(Direction::Stderr, line),
                Output::Exited(note) => {
                    // The interface looks for the end of a session by the start of the note.
                    self.log.note(match &self.state().name {
                        Some(name) => format!("{note} (session {name})"),
                        None => format!("The process without a session ended. {note}"),
                    });
                }
            }
        }
        self.end();
        self.ended.send_replace(true);
    }

    fn take_typed(&self, typed: Typed) {
        let mut state = self.state();
        let State { typed: waiting, name, .. } = &mut *state;
        if let Some(waiting) = waiting {
            waiting.push(typed);
        } else if let Some(name) = name {
            self.sink.typed(name, typed);
        }
    }

    fn receive(self: &Arc<Self>, line: String) {
        let mut state = self.state();
        state.printed += 1;
        match json_line::parse(&line) {
            Ok(message) => {
                let told = state.dialect.receive(message);
                self.deliver_all(&mut state, told);
                self.checkpoint(&mut state);
            }
            Err(_) => {
                self.log.add(&Entry {
                    text: Some(line),
                    problems: vec!["The line is not JSON".to_owned()],
                    ..self.log.entry(Direction::FromAgent)
                });
            }
        }
    }

    /// The process is gone. Answers everything that waits for it.
    fn end(self: &Arc<Self>) {
        let mut state = self.state();
        state.has_ended = true;
        let told = state.dialect.end();
        self.deliver_all(&mut state, told);
        for (_, Request { id, purpose }) in state.requests.drain() {
            if !matches!(purpose, Purpose::Host(_)) {
                self.sink.answer(&id, Err(Failure::internal(EXITED)));
            }
        }
        for (id, question) in state.questions.drain() {
            if !question.is_cancelled {
                let params = json!({ "requestId": id });
                let cancel = json!({ "jsonrpc": "2.0", "method": "$/cancel_request", "params": params });
                self.sink.send(cancel, None);
            }
        }
        if let Some(name) = &state.name {
            self.sink.session_ended(name);
        }
        drop(state);
        self.members.remove(self);
    }

    fn deliver_all(self: &Arc<Self>, state: &mut State, told: Vec<Converted>) {
        for Converted { message, cause, .. } in told {
            if message["method"].is_null() {
                self.deliver_answer(state, message, cause);
            } else {
                self.deliver(state, message, cause);
            }
        }
    }

    fn deliver(self: &Arc<Self>, state: &mut State, mut message: Value, cause: Option<usize>) {
        if message["method"] == "$/cancel_request" {
            let id = &mut message["params"]["requestId"];
            let mut questions = state.questions.iter_mut();
            if let Some((known, question)) = questions.find(|(_, question)| question.id == *id) {
                question.is_cancelled = true;
                *id = known.as_str().into();
            }
        } else if let Some(id) = message.get_mut("id") {
            let raw = id.as_str().map_or_else(|| id.to_string(), str::to_owned);
            let process = state.name.as_deref().unwrap_or("agent");
            let known = format!("{process}/{raw}");
            let id = mem::replace(id, known.as_str().into());
            let question = Question { id, request: message.clone(), is_cancelled: false };
            state.questions.insert(known, question);
        }
        if let Some(session) = message["params"]["sessionId"].as_str() {
            self.members.learn_session(session, self);
        }
        self.sink.send(message, cause);
    }

    fn deliver_answer(self: &Arc<Self>, state: &mut State, message: Value, cause: Option<usize>) {
        let Some(request) = state.requests.remove(&message["id"].to_string()) else {
            self.log.add(&Entry {
                skipped: Some("No request of this host waits for the answer".to_owned()),
                ..native(&self.log, Direction::FromAgent, message)
            });
            return;
        };
        match request.purpose {
            Purpose::Host(waiter) => {
                self.log_own(state, Direction::FromAgent, &message);
                // The host does not wait any more after its limit.
                let _ = waiter.send(message);
            }
            Purpose::Interface => self.sink.send(message, cause),
            Purpose::Letter(letter) => {
                // Also a refused one: the interface shows the reason, and the next try would fail too. After the end of
                // the process, the answer only says that the message never reached the agent.
                if !state.has_ended
                    && let AgentProcess::Kept(process) = &*self.process
                {
                    process.taken(&letter);
                }
                self.sink.send(message, cause);
            }
            Purpose::Open if message.get("error").is_some() => {
                self.sink.send(message, cause);
                // An agent that worked already must not end because the window failed to show it.
                if !state.is_open {
                    let member = self.clone();
                    tokio::spawn(async move { member.stop().await });
                }
            }
            Purpose::Open => {
                state.is_open = true;
                if let Some(session) = message["result"]["sessionId"].as_str() {
                    self.take_name(state, session);
                }
                self.sink.send(message, cause);
                if let (Some(notice), Some(name)) = (state.notice.take(), &state.name) {
                    self.sink.update(name, notice, None);
                }
                // A replay removes the open questions from every window that shows the session.
                for question in state.questions.values().filter(|asked| !asked.is_cancelled) {
                    self.sink.send(question.request.clone(), None);
                }
                for question in mem::take(&mut state.unanswered) {
                    let told = state.dialect.receive(question);
                    self.deliver_all(state, told);
                }
                self.pass_typed(state);
            }
        }
    }

    /// The session is open: what the user types in the terminal reaches it from now on.
    fn pass_typed(&self, state: &mut State) {
        let Some(name) = &state.name else { return };
        for typed in state.typed.take().into_iter().flatten() {
            self.sink.typed(name, typed);
        }
    }

    fn take_name(self: &Arc<Self>, state: &mut State, session: &str) {
        if state.name.as_deref() == Some(session) {
            return;
        }
        state.name = Some(session.to_owned());
        if let AgentProcess::Kept(process) = &*self.process {
            process.rename(session);
        }
        self.members.learn_session(session, self);
    }

    /// Lets the keeper forget the lines up to now, if the agent rests and the next replay has everything.
    fn checkpoint(&self, state: &mut State) {
        let AgentProcess::Kept(process) = &*self.process else {
            return;
        };
        let waits = !state.requests.is_empty() || state.has_question();
        if waits || state.is_left || !state.is_open || state.covered == state.printed {
            return;
        }
        if let Some(resting) = state.dialect.resting() {
            process.checkpoint(state.printed, resting);
            state.covered = state.printed;
        }
    }

    /// Writes a message to the journal that the interface does not see.
    fn log_own(&self, state: &State, direction: Direction, message: &Value) {
        if state.dialect.is_direct() {
            self.log.add(&native(&self.log, direction, message.clone()));
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("no code panics while it holds the state")
    }
}

impl State {
    fn has_question(&self) -> bool {
        let asks = |question: &Question| !question.is_cancelled;
        !self.unanswered.is_empty() || self.questions.values().any(asks)
    }
}

fn native(log: &AgentLog, direction: Direction, message: Value) -> Entry {
    Entry {
        session: message["params"]["sessionId"].as_str().map(str::to_owned),
        native: Some(message),
        ..log.entry(direction)
    }
}

/// Whether a former host agreed on the protocol. A checkpoint comes only after that.
fn was_initialized(past: &Past) -> bool {
    let mut asked = None;
    past.state.is_some()
        || past.messages().any(|(pipe, message)| match pipe {
            Pipe::Input if message["method"] == "initialize" => {
                asked = message.get("id").cloned();
                false
            }
            Pipe::Output => asked.is_some() && message.get("id") == asked.as_ref() && message.get("result").is_some(),
            _ => false,
        })
}

/// The requests of the agent that nobody answered.
fn unanswered(past: &Past) -> Vec<Value> {
    let mut open: Vec<Value> = Vec::new();
    for (pipe, message) in past.messages() {
        let is_request = message["method"].is_string();
        if pipe == Pipe::Input && !is_request {
            open.retain(|question| question["id"] != message["id"]);
        } else if pipe == Pipe::Output && message["method"] == "$/cancel_request" {
            open.retain(|question| question["id"] != message["params"]["requestId"]);
        } else if pipe == Pipe::Output && is_request && message.get("id").is_some() {
            open.push(message);
        }
    }
    open
}
