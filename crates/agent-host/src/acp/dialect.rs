//! The version of ACP that a process speaks. The rest of the module sees only v2.

use std::{collections::HashSet, sync::Arc};

use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::facts::Facts;
use crate::{
    acp_v1::{Converter, KnownLogin, Wire},
    agent_process::AgentProcess,
    convert::sink::{Converted, Sink, Told},
    journal::AgentLog,
    keeper::{Past, Pipe},
};

pub enum Dialect {
    /// Every message goes through as it is.
    V2 {
        process: Arc<AgentProcess>,
        ongoing: Ongoing,
        facts: Box<Facts>,
    },
    V1 {
        converter: Box<Converter>,
        converted: mpsc::UnboundedReceiver<Told>,
    },
}

/// What an agent works on, by its own updates.
#[derive(Default)]
pub struct Ongoing {
    sessions: HashSet<String>,
    /// Tool calls with their sessions.
    calls: HashSet<(String, String)>,
}

impl Dialect {
    pub fn v2(process: Arc<AgentProcess>, session: Option<&str>) -> Self {
        Self::V2 { process, ongoing: Ongoing::default(), facts: Box::new(Facts::of(session)) }
    }

    pub fn v1(process: Arc<AgentProcess>, log: AgentLog, login: Option<KnownLogin>) -> Self {
        let (sender, converted) = mpsc::unbounded_channel();
        let converter = Converter::new(Wire::new(process, log), Sink::new(sender), login);
        Self::V1 { converter: Box::new(converter), converted }
    }

    /// Whether the messages of the agent are the ones of the interface. A converter writes its own to the journal.
    pub fn is_direct(&self) -> bool {
        matches!(self, Self::V2 { .. })
    }

    /// Passes a message to the agent. Returns what the interface gets at once.
    pub fn send(&mut self, message: &Value, cause: Option<usize>) -> Vec<Converted> {
        match self {
            Self::V2 { process, .. } => {
                // An error means that the process is stopping. Its end answers everything that is open.
                let _ = process.write_line(&message.to_string());
                Vec::new()
            }
            Self::V1 { converter, converted } => {
                converter.receive_from_interface(message, cause);
                take_all(converted)
            }
        }
    }

    /// Opens the session for the interface while the agent waits for an answer of the user. Codex would end its turn
    /// when it gets the request. Returns nothing if the agent has to get it.
    pub fn open_with_question(&self, request: &Value) -> Option<Vec<Converted>> {
        match self {
            Self::V2 { facts, .. } => Some(facts.open(request).into_iter().map(direct).collect()),
            Self::V1 { .. } => None,
        }
    }

    pub fn receive(&mut self, message: Value) -> Vec<Converted> {
        match self {
            Self::V2 { ongoing, facts, .. } => {
                ongoing.follow(&message);
                facts.follow(&message);
                vec![direct(message)]
            }
            Self::V1 { converter, converted } => {
                converter.receive_from_agent(message);
                take_all(converted)
            }
        }
    }

    /// The process is gone. Returns the last messages about it.
    pub fn end(&mut self) -> Vec<Converted> {
        match self {
            Self::V2 { .. } => Vec::new(),
            Self::V1 { converter, converted } => {
                converter.end();
                take_all(converted)
            }
        }
    }

    /// Takes over an agent of a former host. Returns the updates that its replay does not have.
    pub fn continue_from(&mut self, past: &Past) -> Vec<Value> {
        match self {
            Self::V2 { ongoing, facts, .. } => {
                let known = past.state.clone().map(serde_json::from_value);
                if let Some(Ok(known)) = known {
                    **facts = known;
                }
                let printed = past.messages().filter(|(pipe, _)| *pipe == Pipe::Output);
                printed
                    .map(|(_, message)| message)
                    .inspect(|message| {
                        ongoing.follow(message);
                        facts.follow(message);
                    })
                    .filter(|message| message["method"] == "session/update")
                    .collect()
            }
            Self::V1 { converter, .. } => {
                converter.continue_from(past);
                // A replay in v1 has also the part of a message that the agent still writes.
                Vec::new()
            }
        }
    }

    /// What the next host has to know in place of everything until now. Empty while the agent works.
    pub fn resting(&self) -> Option<Value> {
        match self {
            Self::V2 { ongoing, facts, .. } => ongoing.is_empty().then(|| json!(facts)),
            Self::V1 { converter, .. } => converter.resting(),
        }
    }
}

impl Ongoing {
    fn is_empty(&self) -> bool {
        self.sessions.is_empty() && self.calls.is_empty()
    }

    fn follow(&mut self, message: &Value) {
        let (params, update) = (&message["params"], &message["params"]["update"]);
        let Some(session) = params["sessionId"].as_str().map(str::to_owned) else {
            return;
        };
        match update["sessionUpdate"].as_str().unwrap_or_default() {
            "state_update" if update["state"] == "idle" => {
                self.sessions.remove(&session);
            }
            "state_update" => {
                self.sessions.insert(session);
            }
            "tool_call_update" => {
                let call = update["toolCallId"].as_str().unwrap_or_default();
                let call = (session, call.to_owned());
                match update["status"].as_str() {
                    Some("pending" | "in_progress") => {
                        self.calls.insert(call);
                    }
                    Some(_) => {
                        self.calls.remove(&call);
                    }
                    None => {}
                }
            }
            _ => {}
        }
    }
}

fn direct(message: Value) -> Converted {
    Converted { message, cause: None, is_past: false }
}

fn take_all(converted: &mut mpsc::UnboundedReceiver<Told>) -> Vec<Converted> {
    let told = std::iter::from_fn(|| converted.try_recv().ok());
    told.filter_map(|told| match told {
        Told::Message(converted) => Some(converted),
        // The member tells these itself. Whoever waits for `Reached` goes on, because it is gone now.
        Told::SessionEnded(_)
        | Told::Waiting { .. }
        | Told::Typed { .. }
        | Told::Inner { .. }
        | Told::Notice { .. }
        | Told::Room(_)
        | Told::Reached(_) => None,
    })
    .collect()
}
