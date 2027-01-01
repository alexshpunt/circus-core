//! The providers of an agent that has many, and the logins of the user to them: Pi and OpenCode. The agent keeps
//! the credentials. A helper in Node.js asks it, because neither has a command for this in its own protocol.
//!
//! `_app.circus/providers/login` works as long as the login does. Its questions come as notifications
//! `_app.circus/providers/question`, and the answers go to `_app.circus/providers/answer`. One login runs at a time:
//! a new one ends the one before.
//!
//! OpenCode tells no limits, so `quota/status` also ends here for it: a script asks its providers with its logins, as
//! the bridge of Pi does.

use std::{
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::{mpsc, oneshot},
    time::timeout,
};

use crate::{
    agents::{AgentSpec, Protocol},
    convert::sink::{Failure, Outcome, Sink, Told},
    platform,
    process::agent_environment,
    summaries::SettingsFile,
};

/// In the capabilities of an agent: it has providers.
pub const CAPABILITY: &str = "app.circus/providers";
const LIST: &str = "_app.circus/providers/list";
const LOGIN: &str = "_app.circus/providers/login";
const ANSWER: &str = "_app.circus/providers/answer";
const LOGOUT: &str = "_app.circus/providers/logout";
const QUESTION: &str = "_app.circus/providers/question";

const HELPER: &str = include_str!("helper.mjs");
const PI: &str = concat!(include_str!("../pi/find-pi.mjs"), include_str!("pi.mjs"));
const OPENCODE: &str = include_str!("opencode.mjs");
const OPENCODE_LIMITS: &str = concat!(
    include_str!("../extensions/circus-limits.js"),
    include_str!("opencode-limits.mjs"),
    "const { homedir } = await import('node:os');\n\
     const data = process.env.XDG_DATA_HOME || join(homedir(), '.local/share');\n\
     const database = join(data, 'opencode', 'opencode.db');\n\
     console.log(JSON.stringify(await openCodeLimits({ createLimits, folder: process.argv[1], database })));\n"
);
/// A list or a logout that takes longer hangs. A login takes as long as the user does.
const HELPER_LIMIT: Duration = Duration::from_secs(60);
/// A cancelled helper has this long to end the login at the agent.
const CLEANUP_LIMIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
enum Kind {
    Pi,
    OpenCode,
}

/// The login that runs now.
struct Running {
    request: Value,
    answers: mpsc::UnboundedSender<String>,
    cancel: oneshot::Sender<()>,
}

pub struct Providers {
    kind: Kind,
    program: String,
    /// Weak, because the connection ends when the agent lets go of it.
    told: mpsc::WeakUnboundedSender<Told>,
    running: Mutex<Option<Running>>,
    /// See [`AgentSpec::limits`].
    limits: Option<PathBuf>,
    settings: Arc<SettingsFile>,
}

impl Providers {
    /// `None` for an agent with one login of its own.
    pub fn of(
        agent: &AgentSpec,
        told: mpsc::WeakUnboundedSender<Told>,
        settings: Arc<SettingsFile>,
    ) -> Option<Arc<Self>> {
        let kind = match (agent.protocol, agent.id.as_str()) {
            (Protocol::PiRpc, _) => Kind::Pi,
            (_, "opencode") => Kind::OpenCode,
            _ => return None,
        };
        let program = agent.command.first()?.clone();
        let limits = agent.limits.clone();
        Some(Arc::new(Self { kind, program, told, running: Mutex::default(), limits, settings }))
    }

    /// Takes a message of the interface that is for the providers, and answers it later. `cause` is the journal line
    /// of the message.
    pub fn receive(self: &Arc<Self>, message: &Value, cause: Option<usize>) -> bool {
        let params = &message["params"];
        let id = message["id"].clone();
        match message["method"].as_str().unwrap_or_default() {
            LIST => self.spawn(id, cause, vec!["list".to_owned()]),
            LOGIN => self.log_in(id, params, cause),
            LOGOUT => match params["provider"].as_str() {
                Some(provider) => self.spawn(id, cause, vec!["logout".to_owned(), provider.to_owned()]),
                None => self.refuse(&id, "The provider is missing"),
            },
            ANSWER => self.answer(id, params, cause),
            "quota/status" if self.limits.is_some() => self.tell_limits(id, cause),
            "$/cancel_request" => {
                let running = self.running().take_if(|running| running.request == params["requestId"]);
                return running.is_some_and(|running| running.cancel.send(()).is_ok());
            }
            _ => return false,
        }
        true
    }

    /// Ends the login that runs, as the connection ends.
    pub fn stop(&self) {
        if let Some(running) = self.running().take() {
            let _ = running.cancel.send(());
        }
    }

    /// Asks the providers of OpenCode, if the user wants it, and tells all chats what they answered.
    fn tell_limits(self: &Arc<Self>, request: Value, cause: Option<usize>) {
        let providers = self.clone();
        tokio::spawn(async move {
            let told = match providers.ask_limits().await {
                Ok(told) => told,
                Err(error) => return providers.reply(&request, Err(Failure::internal(format!("{error:#}")))),
            };
            let news = json!({ "jsonrpc": "2.0", "method": "quota/status_update", "params": told });
            providers.reply(&request, Ok(Outcome { result: told, cause }));
            providers.send(news, cause);
        });
    }

    async fn ask_limits(&self) -> Result<Value> {
        let Some(folder) = self.limits.as_ref().filter(|_| self.settings.get().provider_limits) else {
            return Ok(json!({ "pools": [] }));
        };
        let mut command = platform::command("node");
        command.env_clear().envs(agent_environment()).env("NODE_USE_ENV_PROXY", "1");
        command.args(["--input-type=module", "--eval", OPENCODE_LIMITS, "--"]).arg(folder).kill_on_drop(true);
        let output = timeout(HELPER_LIMIT, command.output()).await.context("the providers did not answer in time")?;
        let output = output.context("run Node.js, which the limits need")?;
        // The error output can name a login, so nobody gets it.
        ensure!(output.status.success(), "the question for the limits failed");
        serde_json::from_slice(&output.stdout).context("read the limits")
    }

    fn spawn(self: &Arc<Self>, request: Value, cause: Option<usize>, arguments: Vec<String>) {
        let providers = self.clone();
        tokio::spawn(async move {
            // Nobody answers a question, and nobody cancels.
            let (_answers, answers) = mpsc::unbounded_channel();
            let (_cancel, cancelled) = oneshot::channel();
            let helper = providers.run(&request, &arguments, answers, cancelled);
            let outcome = match timeout(HELPER_LIMIT, helper).await {
                Ok(outcome) => outcome,
                Err(_) => Err(Failure::internal("The agent did not answer in time")),
            };
            providers.reply(&request, outcome.map(|result| Outcome { result, cause }));
        });
    }

    fn log_in(self: &Arc<Self>, request: Value, params: &Value, cause: Option<usize>) {
        let (Some(provider), Some(way @ ("browser" | "key"))) = (params["provider"].as_str(), params["way"].as_str())
        else {
            return self.refuse(&request, "The provider or the way to log in is missing");
        };
        let arguments = vec!["login".to_owned(), provider.to_owned(), way.to_owned()];
        let (answers, answered) = mpsc::unbounded_channel();
        let (cancel, cancelled) = oneshot::channel();
        let running = Running { request: request.clone(), answers, cancel };
        if let Some(former) = self.running().replace(running) {
            let _ = former.cancel.send(());
        }
        let providers = self.clone();
        tokio::spawn(async move {
            let outcome = providers.run(&request, &arguments, answered, cancelled).await;
            providers.running().take_if(|running| running.request == request);
            let is_done = outcome.is_ok();
            providers.reply(&request, outcome.map(|result| Outcome { result, cause }));
            if is_done {
                // Every chat that waits for a login tries again.
                let params = json!({ "state": "authenticated" });
                providers.send(json!({ "jsonrpc": "2.0", "method": "auth/status_update", "params": params }), cause);
            }
        });
    }

    fn answer(&self, id: Value, params: &Value, cause: Option<usize>) {
        let running = self.running();
        let login = running.as_ref().filter(|running| running.request == params["requestId"]);
        let sent = login.zip(params["value"].as_str());
        let sent = sent.is_some_and(|(login, value)| login.answers.send(value.to_owned()).is_ok());
        drop(running);
        if sent {
            self.reply(&id, Ok(Outcome { result: json!({}), cause }));
        } else {
            self.refuse(&id, "This login does not wait for an answer");
        }
    }

    fn refuse(&self, request: &Value, reason: &str) {
        self.reply(request, Err(Failure::invalid(reason)));
    }

    fn reply(&self, request: &Value, outcome: Result<Outcome, Failure>) {
        if let Some(told) = self.told.upgrade() {
            Sink::new(told).answer(request, outcome);
        }
    }

    fn send(&self, message: Value, cause: Option<usize>) {
        if let Some(told) = self.told.upgrade() {
            Sink::new(told).send(message, cause);
        }
    }

    /// Runs a helper until it tells its result, and passes on its questions.
    async fn run(
        &self,
        request: &Value,
        arguments: &[String],
        mut answers: mpsc::UnboundedReceiver<String>,
        mut cancelled: oneshot::Receiver<()>,
    ) -> Result<Value, Failure> {
        let mut command = self.command().await?;
        let mut helper = command
            .args(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("run Node.js, which the logins need")?;
        let mut input = helper.stdin.take().context("the helper has no input")?;
        let output = helper.stdout.take().context("the helper has no output")?;
        let mut errors = helper.stderr.take().context("the helper has no error output")?;
        let errors = tokio::spawn(async move {
            let mut text = Vec::new();
            let _ = errors.read_to_end(&mut text).await;
            String::from_utf8_lossy(&text).trim().to_owned()
        });
        let mut lines = BufReader::new(output).lines();
        // A message of a failure must not repeat what the user typed.
        let mut typed: Vec<String> = Vec::new();
        loop {
            tokio::select! {
                line = lines.next_line() => {
                    let Some(line) = line.context("read the helper")? else { break };
                    let Ok(mut told) = serde_json::from_str::<Value>(&line) else { continue };
                    if let Some(error) = told["error"].as_str() {
                        return Err(Failure::internal(without(error, &typed)));
                    }
                    if !told["result"].is_null() {
                        return Ok(told["result"].take());
                    }
                    let params = json!({ "requestId": request, "question": told["question"] });
                    let question = json!({ "jsonrpc": "2.0", "method": QUESTION, "params": params });
                    self.send(question, None);
                }
                Some(value) = answers.recv() => {
                    let line = format!("{}\n", json!({ "value": value }));
                    typed.push(value);
                    // A helper that is gone tells so at its output.
                    let _ = input.write_all(line.as_bytes()).await;
                }
                Ok(()) = &mut cancelled => {
                    // The end of its input tells it to end the login.
                    drop(input);
                    let _ = timeout(CLEANUP_LIMIT, helper.wait()).await;
                    return Err(Failure::cancelled());
                }
            }
        }
        let errors = errors.await.unwrap_or_default();
        Err(Failure::internal(format!("The login helper stopped: {}", without(&errors, &typed))))
    }

    /// The helper of this agent, without its arguments.
    async fn command(&self) -> Result<Command> {
        let mut command = platform::command("node");
        command.env_clear().envs(agent_environment()).env("NODE_USE_ENV_PROXY", "1");
        command.args(["--input-type=module", "--eval"]);
        match self.kind {
            Kind::Pi => {
                command.arg([HELPER, PI].concat()).arg("--").arg(&self.program);
            }
            Kind::OpenCode => {
                // It starts the service only if none runs.
                let started = self.tell(&["service", "start"]).await?;
                let url = started.lines().map(str::trim).rfind(|line| line.starts_with("http"));
                let url = url.context("OpenCode did not tell the address of its service")?;
                let password = self.tell(&["service", "get", "password"]).await?;
                command.env("CIRCUS_OPENCODE_URL", url).env("CIRCUS_OPENCODE_PASSWORD", password.trim());
                command.arg([HELPER, OPENCODE].concat()).arg("--");
            }
        }
        Ok(command)
    }

    /// What a command of the program of the agent prints.
    async fn tell(&self, arguments: &[&str]) -> Result<String> {
        let output = platform::command(&self.program)
            .args(arguments)
            .env_clear()
            .envs(agent_environment())
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output();
        let output = timeout(HELPER_LIMIT, output).await.context("it took too long")??;
        let said = String::from_utf8_lossy(&output.stdout).into_owned();
        let failure = String::from_utf8_lossy(&output.stderr);
        ensure!(output.status.success(), "{} {} failed: {}", self.program, arguments[0], failure.trim());
        if said.trim().is_empty() {
            bail!("{} {} told nothing", self.program, arguments.join(" "));
        }
        Ok(said)
    }

    fn running(&self) -> MutexGuard<'_, Option<Running>> {
        self.running.lock().expect("no code panics while it holds the login")
    }
}

fn without(text: &str, secrets: &[String]) -> String {
    let secrets = secrets.iter().filter(|secret| secret.len() > 3);
    secrets.fold(text.to_owned(), |text, secret| text.replace(secret, "…"))
}

/// The message of the interface as the journal may have it. An answer can be a key of the user.
pub fn hide_answer(message: &mut Value) {
    if message["method"] == ANSWER {
        message["params"] = json!({ "requestId": message["params"]["requestId"] });
    }
}
