//! What passes between the extensions of Circus and the ones in this Pi. The bridge in Pi takes the commands.

use std::env;

use serde_json::{Value, json};
use tokio::fs;
use uuid::Uuid;

use super::{Session, State};
use crate::{
    convert::sink::{Failure, Outcome},
    extensions::{ENTRIES, Switch},
};

const SWITCH_COMMAND: &str = "circus-switch";
const SEND_COMMAND: &str = "circus-send";
const FORK_COMMAND: &str = "circus-fork";
const REWIND_COMMAND: &str = "circus-rewind";
const CONTEXT_COMMAND: &str = "circus-context";
const LIMITS_COMMAND: &str = "circus-limits";

/// What this Pi knows of the switches.
#[derive(Default)]
pub struct Bridge {
    /// Pi gives an unknown command to the model as text, so the host uses the commands only if they are there.
    is_there: bool,
    /// A Pi from before the rewind has an older bridge.
    rewinds: bool,
    /// A Pi from before the report about the context has an older bridge.
    tells_context: bool,
    told: Vec<Switch>,
    /// A Pi from before the limits has an older bridge.
    tells_limits: bool,
    /// Whether this Pi asks for the limits, as far as the host told it.
    asks_for_limits: Option<bool>,
}

impl Bridge {
    pub fn find_in(&mut self, commands: &[Value]) {
        let has = |name| commands.iter().any(|command| command["name"] == name);
        self.is_there = has(SWITCH_COMMAND);
        self.rewinds = has(REWIND_COMMAND);
        self.tells_context = has(CONTEXT_COMMAND);
        self.tells_limits = has(LIMITS_COMMAND);
    }

    pub fn rewinds(&self) -> bool {
        self.rewinds
    }
}

impl Session {
    /// Tells Pi each switch that it does not know yet.
    pub fn tell_switches(&self) {
        // First, because they can wait for the disk, and the output of Pi needs the state meanwhile.
        let current = self.switches.current();
        self.tell_switches_with(&mut self.state(), current);
    }

    pub(super) fn tell_switches_with(&self, state: &mut State, current: Vec<Switch>) {
        let wants_limits = self.switches.wants_limits();
        if state.bridge.tells_limits && state.bridge.asks_for_limits != Some(wants_limits) {
            state.bridge.asks_for_limits = Some(wants_limits);
            self.tell_pi(command(LIMITS_COMMAND, &json!({ "on": wants_limits })), None);
        }
        if !state.bridge.is_there || state.bridge.told == current {
            return;
        }
        // The chat can leave the project with an extension, and the user can take the trust away.
        let is_gone = |told: &Switch| told.on && !current.iter().any(|switch| switch.name == told.name);
        let gone = state.bridge.told.iter().filter(|told| is_gone(told));
        let gone: Vec<_> = gone.map(|told| Switch { on: false, instructions: String::new(), ..told.clone() }).collect();
        let changed = current.iter().filter(|switch| !state.bridge.told.contains(switch));
        for switch in gone.iter().chain(changed) {
            self.tell_pi(command(SWITCH_COMMAND, &json!(switch)), None);
        }
        state.bridge.told = current;
    }

    /// The provider whose limits this Pi told last. The outer `None` means that it cannot tell them.
    pub fn limits_provider(&self) -> Option<Option<String>> {
        let state = self.state();
        state.bridge.tells_limits.then(|| state.limits_provider.clone())
    }

    /// Returns when this Pi told the limits of its provider. The Pi of this machine together do not ask too often.
    pub async fn look_at_limits(&self) {
        // It says nothing about the switch, which the user can turn off at the same time. Without an answer the known
        // limits stay.
        let _ = self.call(command(LIMITS_COMMAND, &json!({})), None).await;
    }

    /// Hands data from the window half of an extension to its half in Pi.
    pub async fn send_to_extension(&self, params: &Value, cause: Option<usize>) -> Result<Outcome, Failure> {
        if !self.state().bridge.is_there {
            return Err(Failure::internal(
                "This Pi started before Circus had extensions. Close the chat and open it again",
            ));
        }
        let data = json!({
            "name": params["name"],
            "type": params["type"],
            "data": params["data"],
        });
        let answer = self.call(command(SEND_COMMAND, &data), cause).await?;
        Ok(Outcome { result: json!({}), cause: answer.cause })
    }

    /// What fills the context of the model. `None` if this Pi does not tell it.
    /// The report has the whole conversation, so it comes in a file: the journal keeps each line that Pi prints.
    pub async fn context(&self) -> Result<Option<Value>, Failure> {
        if !self.state().bridge.tells_context {
            return Ok(None);
        }
        let path = env::temp_dir().join(format!("circus-context-{}.json", Uuid::now_v7()));
        self.call(command(CONTEXT_COMMAND, &json!({ "path": path })), None).await?;
        // A command of an extension does not tell its failure in the answer.
        let report = fs::read(&path).await.map_err(|_| Failure::internal("Pi did not tell what fills its context"))?;
        let _ = fs::remove_file(&path).await;
        let report = serde_json::from_slice(&report)
            .map_err(|error| Failure::internal(format!("The report about the context is damaged: {error}")))?;
        Ok(Some(report))
    }

    /// Gives the interface the entries that an extension of Circus reads.
    pub(super) fn tell_entries(&self, entries: Vec<Value>, cause: Option<usize>) {
        if entries.is_empty() {
            return;
        }
        let params = json!({ "sessionId": self.id, "entries": entries });
        let message = json!({ "jsonrpc": "2.0", "method": ENTRIES, "params": params });
        self.sink.send(message, cause);
    }
}

/// Whether this prompt is for the bridge. It is no message, and Pi starts no work for it.
pub fn is_for_bridge(prompt: &Value) -> bool {
    let message = prompt["message"].as_str().unwrap_or_default();
    let name = message.split(' ').next().unwrap_or_default();
    matches!(
        name.strip_prefix('/'),
        Some(SWITCH_COMMAND | SEND_COMMAND | FORK_COMMAND | REWIND_COMMAND | CONTEXT_COMMAND | LIMITS_COMMAND)
    )
}

/// Changes this Pi to a copy of its session that ends with the entry. Only for a Pi that this host started, because an
/// older one does not know the command and would give it to the model.
pub fn fork_after(entry: &str) -> Value {
    command(FORK_COMMAND, &json!({ "entry": entry }))
}

/// Continues the session from the place before the entry, a message of the user.
pub fn rewind_before(entry: &str) -> Value {
    command(REWIND_COMMAND, &json!({ "entry": entry }))
}

fn command(name: &str, data: &Value) -> Value {
    json!({ "type": "prompt", "message": format!("/{name} {data}") })
}
