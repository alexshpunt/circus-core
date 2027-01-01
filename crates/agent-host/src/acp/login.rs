//! The login commands of an agent.
//!
//! Claude Code logs in with a command of its own, not with a request. The interface does not have to know that: it
//! gets the method like every other one, and the host runs the command.

use std::{
    collections::HashMap,
    process::Stdio,
    sync::{Mutex, MutexGuard},
};

use anyhow::Context;
use serde_json::{Value, json};

use crate::{
    convert::{
        meta::add_meta,
        sink::{AUTH_REQUIRED, Failure, Outcome},
    },
    platform,
    process::agent_environment,
    providers,
};

/// The capability of the login: the journal gets no key of the user.
const SECRET_LOGIN: &str = "app.circus/secretLogin";

#[derive(Default)]
pub struct Logins {
    /// By the ID of the method.
    commands: Mutex<HashMap<String, LoginCommand>>,
    /// A second login takes the place of the first one: the user looks only at the last page.
    running: Mutex<Option<Running>>,
}

#[derive(Clone)]
struct LoginCommand {
    arguments: Vec<String>,
    environment: Vec<(String, String)>,
}

struct Running {
    request: Value,
    process: u32,
}

impl Logins {
    /// Changes the answer to `initialize`: a method with a command becomes one that needs only a request.
    pub fn offer(&self, message: &mut Value) {
        if let Some(auth) = message.pointer_mut("/result/capabilities/auth").filter(|auth| auth.is_object()) {
            add_meta(auth, SECRET_LOGIN, &json!({}));
        }
        let methods = message.pointer_mut("/result/authMethods").and_then(Value::as_array_mut);
        for method in methods.into_iter().flatten().filter(|method| method["type"] == "terminal") {
            let Some(id) = method["methodId"].as_str().map(str::to_owned) else {
                continue;
            };
            let command = LoginCommand {
                arguments: serde_json::from_value(method["args"].take()).unwrap_or_default(),
                environment: environment(&method["env"]),
            };
            self.commands().insert(id, command);
            method["type"] = "agent".into();
            if let Some(method) = method.as_object_mut() {
                method.remove("args");
                method.remove("env");
            }
        }
    }

    /// Runs the login of the request, if it is one with a command. `agent` is the command of the agent.
    pub async fn run(&self, agent: &[String], request: &Value) -> Option<Result<Outcome, Failure>> {
        let method = request["params"]["methodId"].as_str()?;
        let login = self.commands().get(method).cloned()?;
        Some(self.log_in(agent, &login, &request["id"]).await)
    }

    async fn log_in(&self, agent: &[String], login: &LoginCommand, request: &Value) -> Result<Outcome, Failure> {
        let (program, arguments) = agent.split_first().context("an agent has a command")?;
        let mut command = platform::command(program);
        command
            .args(arguments)
            .args(&login.arguments)
            .env_clear()
            .envs(agent_environment())
            .envs(login.environment.iter().cloned())
            .stdin(Stdio::piped())
            // It prints the address of the login, which is a secret.
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = platform::separate(&mut command).spawn().with_context(|| format!("run {program}"))?;
        // The command can also read a code from its input. The end of the input could end the login.
        let input = child.stdin.take();
        let process = child.id().context("the login ended at once")?;
        self.begin(Running { request: request.clone(), process });

        let status = child.wait().await;
        drop(input);
        if !self.end(request) {
            return Err(Failure::cancelled());
        }
        let status = status.context("wait for the login")?;
        if !status.success() {
            return Err(Failure::new(AUTH_REQUIRED, format!("The login ended without an account ({status})")));
        }
        Ok(Outcome { result: json!({}), cause: None })
    }

    fn begin(&self, login: Running) {
        if let Some(former) = self.running().replace(login) {
            platform::end_group(former.process);
        }
    }

    /// Forgets the login of this request. Returns `false` if somebody stopped it.
    fn end(&self, request: &Value) -> bool {
        self.running().take_if(|running| running.request == *request).is_some()
    }

    /// Returns `false` if this request is no login with a command.
    pub fn cancel(&self, request: &Value) -> bool {
        let running = self.running().take_if(|running| running.request == *request);
        running.inspect(|running| platform::end_group(running.process)).is_some()
    }

    pub fn stop(&self) {
        if let Some(running) = self.running().take() {
            platform::end_group(running.process);
        }
    }

    fn commands(&self) -> MutexGuard<'_, HashMap<String, LoginCommand>> {
        self.commands.lock().expect("no code panics while it holds the commands")
    }

    fn running(&self) -> MutexGuard<'_, Option<Running>> {
        self.running.lock().expect("no code panics while it holds the login")
    }
}

/// ACP has the variables as a list of names and values.
fn environment(variables: &Value) -> Vec<(String, String)> {
    let variables = variables.as_array().into_iter().flatten();
    variables.filter_map(|one| Some((one["name"].as_str()?.to_owned(), one["value"].as_str()?.to_owned()))).collect()
}

/// The message as the journal may have it. A login can carry a key of the user.
pub fn without_secrets(message: &Value) -> Value {
    let mut message = message.clone();
    providers::hide_answer(&mut message);
    if message["method"] == "auth/login" {
        message["params"] = json!({ "methodId": message["params"]["methodId"] });
    }
    message
}
