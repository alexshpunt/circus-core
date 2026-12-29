//! What passes between the extensions of Circus and the ones in this Pi. The bridge in Pi takes the commands.

use serde_json::{Value, json};

use super::{Session, State};
use crate::{
    convert::sink::{Failure, Outcome},
    extensions::{ENTRIES, Switch},
};

const SWITCH_COMMAND: &str = "circus-switch";
const SEND_COMMAND: &str = "circus-send";
const FORK_COMMAND: &str = "circus-fork";
const REWIND_COMMAND: &str = "circus-rewind";

/// What this Pi knows of the switches.
#[derive(Default)]
pub struct Bridge {
    /// Pi gives an unknown command to the model as text, so the host uses the commands only if they are there.
    is_there: bool,
    /// A Pi from before the rewind has an older bridge.
    rewinds: bool,
    told: Vec<Switch>,
}

impl Bridge {
    pub fn find_in(&mut self, commands: &[Value]) {
        let has = |name| commands.iter().any(|command| command["name"] == name);
        self.is_there = has(SWITCH_COMMAND);
        self.rewinds = has(REWIND_COMMAND);
    }

    pub fn rewinds(&self) -> bool {
        self.rewinds
    }
}

impl Session {
    /// Tells Pi each switch that it does not know yet.
    pub fn tell_switches(&self) {
        self.tell_switches_with(&mut self.state());
    }

    pub(super) fn tell_switches_with(&self, state: &mut State) {
        let current = self.switches.current();
        if !state.bridge.is_there || state.bridge.told == current {
            return;
        }
        for switch in &current {
            if !state.bridge.told.contains(switch) {
                self.tell_pi(command(SWITCH_COMMAND, &json!(switch)), None);
            }
        }
        state.bridge.told = current;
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

    /// Gives the interface the entries that an extension of Circus reads.
    pub(super) fn tell_entries<'a>(&self, entries: impl Iterator<Item = &'a Value>, cause: Option<usize>) {
        let wanted: Vec<_> = entries.filter(|entry| self.switches.want(entry)).collect();
        if wanted.is_empty() {
            return;
        }
        let params = json!({ "sessionId": self.id, "entries": wanted });
        let message = json!({ "jsonrpc": "2.0", "method": ENTRIES, "params": params });
        self.sink.send(message, cause);
    }
}

/// Whether this prompt is for the bridge. It is no message, and Pi starts no work for it.
pub fn is_for_bridge(prompt: &Value) -> bool {
    let message = prompt["message"].as_str().unwrap_or_default();
    let name = message.split(' ').next().unwrap_or_default();
    matches!(name.strip_prefix('/'), Some(SWITCH_COMMAND | SEND_COMMAND | FORK_COMMAND | REWIND_COMMAND))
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
