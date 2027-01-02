//! Pi as an ACP v2 agent. Pi speaks its own RPC protocol, and one Pi process holds one session.

mod archive;
mod backlog;
mod config;
mod content;
mod dialogs;
mod events;
mod history;
mod limits;
pub mod observer;
mod process;
mod queue;
mod rpc;
mod session;
mod stored;
pub(crate) mod tools;
mod voice;

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use futures_util::future;
use serde_json::{Value, json};
use tokio::{
    sync::{mpsc, watch},
    time::timeout,
};
use uuid::Uuid;

pub use self::voice::Recordings;
use self::{
    events::AFTER_ENTRY,
    limits::Limits,
    process::{StartedPi, open_pi},
    queue::{Delivery, Prompt, prompt_command},
    session::Session,
};
use crate::{
    agents::AgentSpec,
    clowns::{self, Opening},
    convert::{
        DELIVERY, LETTER, WITHDRAW, folder_of,
        opening::OpeningLocks,
        sink::{Failure, METHOD_NOT_FOUND, Outcome, Sink, Told},
    },
    extensions::{SEND, Switches, projects::Around},
    journal::AgentLog,
    json_line,
    list::Chat,
    process::Output,
    summaries::SettingsFile,
    waiting::waiting,
};

/// How long an answer waits for the limits. A provider has 10 seconds.
const LIMITS_PATIENCE: Duration = Duration::from_secs(15);
const NO_FORK: &str = "Pi did not make the fork. This place is not in the session any more, or an extension stopped it";

/// Takes ACP v2 messages of the interface and sends the ones of Pi to the sink.
pub struct PiAgent {
    shared: Arc<Shared>,
    alive: AtomicBool,
}

struct Shared {
    agent: AgentSpec,
    log: AgentLog,
    sink: Sink,
    switches: Switches,
    limits: Arc<Limits>,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    opening: OpeningLocks,
}

impl PiAgent {
    pub fn new(
        agent: &AgentSpec,
        log: AgentLog,
        sender: mpsc::UnboundedSender<Told>,
        settings: Arc<SettingsFile>,
    ) -> Self {
        let sink = Sink::new(sender);
        let shared = Arc::new(Shared {
            agent: agent.clone(),
            log,
            limits: Arc::new(Limits::new(sink.clone())),
            sink,
            switches: Switches::new(agent.extensions.clone(), settings),
            sessions: Mutex::default(),
            opening: OpeningLocks::default(),
        });
        tokio::spawn(follow_switches(Arc::downgrade(&shared)));
        Self { shared, alive: AtomicBool::new(true) }
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// `cause` is the journal line of the message.
    pub fn receive(&self, message: Value, cause: Option<usize>) {
        self.shared.receive(message, cause);
    }

    /// What fills the context of an open session. `None` if its Pi does not tell it.
    pub async fn context(&self, session: &str) -> Result<Option<Value>, Failure> {
        let session = self.shared.session(&json!({ "sessionId": session }))?;
        session.context().await
    }

    /// Nothing if the session has no process.
    pub fn has_record_hook(&self, session: &str) -> Option<bool> {
        let sessions = self.shared.sessions();
        Some(sessions.get(session).filter(|session| session.is_alive())?.has_record_hook())
    }

    pub async fn stop(&self) {
        let sessions = self.end();
        future::join_all(sessions.iter().map(|session| session.close(None))).await;
    }

    /// Stops only the sessions that cannot work without the host.
    pub async fn leave(&self) {
        let mut sessions = self.end();
        sessions.retain(|session| !session.is_kept());
        future::join_all(sessions.iter().map(|session| session.close(None))).await;
    }

    fn end(&self) -> Vec<Arc<Session>> {
        self.alive.store(false, Ordering::Release);
        let mut sessions = self.shared.sessions();
        sessions.drain().map(|(_, open)| open).collect()
    }
}

/// Works until the agent is gone.
async fn follow_switches(agent: Weak<Shared>) {
    let Some((mut settings, mut extensions)) = agent.upgrade().map(|agent| agent.switches.follow()) else {
        return;
    };
    let of_projects = agent.upgrade().and_then(|agent| agent.agent.instructions.clone());
    let mut instructions = of_projects.as_ref().map(|instructions| instructions.follow());
    drop(of_projects);
    loop {
        let changed = tokio::select! {
            changed = settings.changed() => changed,
            changed = extensions.changed() => changed,
            () = changed_in(instructions.as_mut()) => Ok(()),
        };
        if changed.is_err() {
            return;
        }
        let Some(agent) = agent.upgrade() else { return };
        if !agent.switches.wants_limits() {
            agent.limits.clear();
        }
        let sessions: Vec<_> = agent.sessions().values().cloned().collect();
        waiting(move || sessions.iter().for_each(|session| session.tell_switches())).await;
    }
}

/// Never, if nothing can change.
async fn changed_in(receiver: Option<&mut watch::Receiver<()>>) {
    if let Some(receiver) = receiver
        && receiver.changed().await.is_ok()
    {
        return;
    }
    future::pending().await
}

impl Shared {
    fn receive(self: &Arc<Self>, message: Value, cause: Option<usize>) {
        let Some(method) = message["method"].as_str() else {
            let sessions: Vec<_> = self.sessions().values().cloned().collect();
            // An answer to a question that Pi closed in the meantime has no session.
            sessions.iter().any(|session| session.answer_dialog(&message, cause));
            return;
        };
        let params = &message["params"];

        // A prompt and a cancellation keep their order, so nothing runs in between.
        match method {
            "session/prompt" => {
                if let Err(failure) = self.submit(&message, cause) {
                    self.sink.answer(&message["id"], Err(failure));
                }
            }
            "session/cancel" => {
                if let Ok(session) = self.session(params) {
                    session.cancel(cause);
                }
            }
            "$/cancel_request" => {
                let sessions: Vec<_> = self.sessions().values().cloned().collect();
                sessions.iter().any(|session| session.cancel_request(&params["requestId"], cause));
            }
            _ if message.get("id").is_none() => {}
            _ => {
                let agent = self.clone();
                tokio::spawn(async move {
                    let params = &message["params"];
                    let replayed = agent.session(params).ok().filter(|_| !params["replayFrom"].is_null());
                    let asked = replayed.map(|session| (session.open_questions(), session));
                    let outcome = agent.answer(&message, cause).await;
                    agent.sink.answer(&message["id"], outcome);
                    if let Some((questions, session)) = asked {
                        session.ask_again(&questions);
                    }
                });
            }
        }
    }

    async fn answer(&self, message: &Value, cause: Option<usize>) -> Result<Outcome, Failure> {
        let params = &message["params"];
        let done = |result| Ok(Outcome { result, cause });
        match message["method"].as_str().unwrap_or_default() {
            "initialize" => done(initialized()),
            "session/new" => self.open_new(params, cause).await,
            "session/resume" => self.resume(params, cause).await,
            "session/fork" => self.fork(params, cause).await,
            "session/rewind" => {
                let cursor = params["cursorId"].as_str().ok_or_else(|| Failure::invalid("The cursor is missing"))?;
                self.session(params)?.rewind(cursor, cause).await
            }
            "session/list" => done(json!({ "sessions": self.list(params).await? })),
            "session/close" => {
                let id = params["sessionId"].as_str().unwrap_or_default();
                self.agent.hand_over(params).await?;
                let open = self.sessions().remove(id);
                // A session without a process is closed already.
                if let Some(session) = open {
                    session.close(cause).await;
                } else if let Some(keepers) = &self.agent.keepers {
                    keepers.close(id).await?;
                }
                done(json!({}))
            }
            "quota/status" => {
                self.look_at_limits().await;
                done(json!({ "pools": self.limits.pools() }))
            }
            "session/set_config_option" => self.session(params)?.set_option(params, cause).await,
            "session/set_title" => {
                let session = self.session(params)?;
                session.set_title(&params["title"], cause).await
            }
            "terminal/cancel" => {
                self.session(params)?.end_command(&params["terminalId"]).await?;
                done(json!({}))
            }
            SEND => {
                let session = self.session(params)?;
                session.send_to_extension(params, cause).await
            }
            "_app.circus/session/tree" => self.session(params)?.tree(cause).await,
            "_app.circus/session/shell" => {
                let session = self.session(params)?;
                session.run_shell(message["id"].clone(), params, cause).await
            }
            method => Err(Failure::new(METHOD_NOT_FOUND, format!("The converter for Pi does not know {method}"))),
        }
    }

    /// One Pi for each provider looks again.
    async fn look_at_limits(&self) {
        if !self.switches.wants_limits() {
            return;
        }
        let mut sessions: Vec<_> = self.sessions().values().filter(|session| session.is_alive()).cloned().collect();
        let mut seen = HashSet::new();
        // One that told no provider yet can have any.
        sessions.retain(|session| session.limits_provider().is_some_and(|told| told.is_none_or(|id| seen.insert(id))));
        let looks = future::join_all(sessions.iter().map(|session| session.look_at_limits()));
        let _ = timeout(LIMITS_PATIENCE, looks).await;
    }

    /// The stored sessions of the folder. Without a folder only the open ones, because Pi reads every stored
    /// conversation for its list.
    async fn list(&self, params: &Value) -> Result<Value, Failure> {
        if params["cwd"].is_null() {
            return Ok(self.sessions().values().map(|open| open.info()).collect());
        }
        let program = self.agent.command.first().map_or("", String::as_str);
        stored::sessions(program, &folder_of(params)?).await.map_err(|error| Failure::internal(format!("{error:#}")))
    }

    fn submit(&self, message: &Value, cause: Option<usize>) -> Result<(), Failure> {
        let params = &message["params"];
        let session = self.session(params)?;
        let blocks = params["prompt"].as_array().map_or(&[][..], Vec::as_slice);
        let recordings = self.agent.recordings.as_ref().filter(|_| session.takes_audio());
        let (text, images) = content::from_prompt(blocks, recordings).map_err(Failure::invalid)?;
        let delivery = match params["_meta"][DELIVERY].as_str() {
            Some("steer") => Delivery::Steer,
            Some("follow_up") | None => Delivery::FollowUp,
            Some(other) => return Err(Failure::invalid(format!("Unknown delivery {other}"))),
        };
        let id = message["id"].as_str().unwrap_or_default();
        let letter = id.strip_prefix(LETTER);
        if letter.is_none() {
            session.user_writes();
        }
        // The user can have moved the chat to another project.
        session.tell_switches();
        session.submit(Prompt {
            request: message["id"].clone(),
            command: prompt_command(&text, &images, delivery),
            delivery,
            cause,
        });
        if let Some(letter) = letter {
            session.took(letter);
        }
        Ok(())
    }

    async fn open_new(&self, params: &Value, cause: Option<usize>) -> Result<Outcome, Failure> {
        // Our own ID lets the first events of Pi name their session before the answer to `session/new`.
        let id = Uuid::now_v7().to_string();
        self.create(id, params, cause).await
    }

    async fn resume(&self, params: &Value, cause: Option<usize>) -> Result<Outcome, Failure> {
        let id = params["sessionId"].as_str().unwrap_or_default();
        let session = {
            let _opening = self.opening.lock(id).await;
            self.agent.resumes_after_others(id, params).await?;
            let open = self.session(params).ok();
            match open {
                Some(session) => session,
                None => self.start(id.to_owned(), &["--session", id], params).await?,
            }
        };
        let replays = match params["replayFrom"]["type"].as_str() {
            Some("start") => true,
            None => false,
            Some(other) => {
                return Err(Failure::invalid(format!("Pi cannot replay from {other}")));
            }
        };

        let opened = async {
            let setup = session.load_setup(initial_options(params), cause).await?;
            session.load_history(replays, cause).await?;
            session.pass_typed();
            Ok(setup)
        };
        self.forget_on_failure(id, opened.await)
    }

    /// Pi forks inside of a process and changes to the new session there. A process of its own does this,
    /// so that the original session stays open.
    async fn fork(&self, params: &Value, cause: Option<usize>) -> Result<Outcome, Failure> {
        let source = params["sessionId"].as_str().unwrap_or_default();
        let cursor = params["cursorId"].as_str();
        // The new session can be in another folder. Pi copies a whole session there at its start, but it asks a question
        // in the terminal before it opens the session of another folder.
        let how = if cursor.is_some() { "--session" } else { "--fork" };
        let StartedPi { rpc, mut output, .. } =
            open_pi(None, &self.agent.program(&[how, source], &folder_of(params)?), source, self.log.clone()).await?;
        let rpc = Arc::new(rpc);
        let reader = rpc.clone();
        tokio::spawn(async move {
            while let Some(output) = output.recv().await {
                let line = match output {
                    Output::Line(line) => line,
                    Output::ErrorLine(line) => {
                        reader.receive_error_line(line);
                        continue;
                    }
                    Output::Exited(note) => {
                        // The interface takes a note that starts with the exit for the end of the session.
                        reader.log().note(format!("The process that makes a fork ended. {note}"));
                        reader.exited(note);
                        continue;
                    }
                    // Only a process with a keeper has the others.
                    _ => continue,
                };
                let Ok(record) = json_line::parse(&line) else {
                    continue;
                };
                if record["type"] == "response" {
                    reader.receive_answer(record, None);
                    continue;
                }
                let question = (record["type"] == "extension_ui_request")
                    .then(|| json!({ "type": "extension_ui_response", "id": record["id"], "cancelled": true }));
                reader.log_event(record, Some("This process only makes the fork"), false);
                if let Some(refusal) = question {
                    reader.tell(refusal, None);
                }
            }
            reader.fail_calls();
        });

        let forked = async {
            let opened = rpc.call(json!({ "type": "get_state" }), cause).await?;
            let Some(cursor) = cursor else { return Ok(opened) };
            let command = match cursor.strip_prefix(AFTER_ENTRY) {
                // Pi RPC forks only before a message of the user.
                Some(entry) => session::extensions::fork_after(entry),
                None => json!({ "type": "fork", "entryId": cursor }),
            };
            let outcome = rpc.call(command, cause).await?;
            if outcome.result["cancelled"] == true {
                return Err(Failure::internal(NO_FORK));
            }
            let after = rpc.call(json!({ "type": "get_state" }), cause).await?;
            // A command of an extension does not tell its failure in the answer.
            if after.result["sessionId"] == opened.result["sessionId"] {
                return Err(Failure::internal(NO_FORK));
            }
            Ok(after)
        }
        .await;
        rpc.process().stop().await;

        let state = forked?;
        let id = state.result["sessionId"].as_str().unwrap_or_default();
        self.create(id.to_owned(), params, cause).await
    }

    /// Opens the session with this ID. A session without an answer of the model has no file yet, so Pi creates it.
    async fn create(&self, id: String, params: &Value, cause: Option<usize>) -> Result<Outcome, Failure> {
        let session = self.start(id.clone(), &["--session-id", &id], params).await?;
        let opened = async {
            let mut setup = session.load_setup(initial_options(params), cause).await?;
            session.load_history(false, cause).await?;
            session.pass_typed();
            setup.result["sessionId"] = id.as_str().into();
            Ok(setup)
        };
        self.forget_on_failure(&id, opened.await)
    }

    async fn start(&self, id: String, arguments: &[&str], params: &Value) -> Result<Arc<Session>, Failure> {
        let folder = folder_of(params)?;
        let mut program = self.agent.program(arguments, &folder);
        // The bridge has the hook.
        program.toolset.has_record_hook = self.agent.hooks.is_some();
        let started = open_pi(self.agent.keepers.as_ref(), &program, &id, self.log.clone()).await?;
        let clown = self.agent.outfit_of_clown(Some(&id), params).await.map(|outfit| outfit.instructions);
        let mut switches = self.switches.telling(clowns::NAME, clown.clone());
        if let Some(instructions) = self.agent.instructions.clone() {
            let chat = Chat { agent: self.agent.id.clone(), session: id.clone() };
            let (known, opened, params) = (instructions.clone(), chat.clone(), params.clone());
            if let Err(error) = waiting(move || known.opened(&opened.agent, &opened.session, &params)).await {
                self.log.note(format!("The place of {id} is not stored: {error:#}"));
            }
            let log = self.log.clone();
            switches = switches.within(move || {
                let parts = instructions.for_chat(Some(&chat), None);
                let around = parts.and_then(|parts| instructions.around(Some(&chat), None, &parts));
                around.unwrap_or_else(|error| {
                    log.note(format!("{} gets nothing of its project: {error:#}", chat.session));
                    Around::default()
                })
            });
        }
        if let Some(clowns) = self.agent.clowns.clone() {
            // Pi takes new instructions each time.
            let opening = Opening::new(params, clown.as_deref());
            let (agent, session) = (self.agent.id.clone(), id.clone());
            if let Err(error) = waiting(move || clowns.opened(&agent, &session, &opening)).await {
                self.log.note(format!("The instructions and the past of {id} are not stored: {error:#}"));
            }
        }
        let keepers = self.agent.keepers.clone();
        let session =
            Session::new(id.clone(), folder, started, self.sink.clone(), switches, self.limits.clone(), keepers);
        // Known from the start: an extension can ask a question before the session is ready.
        self.sessions().insert(id, session.clone());
        Ok(session)
    }

    fn forget_on_failure(&self, id: &str, opened: Result<Outcome, Failure>) -> Result<Outcome, Failure> {
        if opened.is_err()
            && let Some(session) = self.sessions().remove(id)
        {
            // An agent that worked already must not end because the window failed to show it.
            if !session.was_running() {
                tokio::spawn(async move { session.close(None).await });
            }
        }
        opened
    }

    fn session(&self, params: &Value) -> Result<Arc<Session>, Failure> {
        let id = params["sessionId"].as_str().unwrap_or_default();
        self.sessions().get(id).filter(|session| session.is_alive()).cloned().ok_or_else(|| Failure::no_session(id))
    }

    fn sessions(&self) -> MutexGuard<'_, HashMap<String, Arc<Session>>> {
        self.sessions.lock().expect("no code panics while it holds the sessions")
    }
}

fn initialized() -> Value {
    json!({
        "protocolVersion": 2,
        "info": { "name": "circus-pi", "title": "Pi", "version": env!("CARGO_PKG_VERSION") },
        "capabilities": {
            "session": { "prompt": { "image": {} }, "fork": {}, "title": {} },
            "quota": {},
            "_meta": {
                DELIVERY: ["steer", "follow_up"],
                "app.circus/queue": {},
                WITHDRAW: {},
                "app.circus/session-tree": {},
                "app.circus/shell": {},
                "app.circus/status": {},
                "app.circus/widget": {},
                "app.circus/draft": {},
            },
        },
    })
}

fn initial_options(params: &Value) -> &[Value] {
    params["configOptions"].as_array().map_or(&[], Vec::as_slice)
}
