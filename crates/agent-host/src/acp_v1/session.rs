//! The state of one open session: its work, its waiting prompts and what the agent told about its settings.

use std::collections::VecDeque;

use serde_json::{Value, json};

use super::updates::Translator;

/// A `session/prompt` of the interface that is not in the conversation yet.
#[derive(Clone)]
pub struct Prompt {
    pub request: Value,
    pub content: Value,
    /// The journal line of the request.
    pub cause: Option<usize>,
}

impl Prompt {
    fn text(&self) -> String {
        let blocks = self.content.as_array().into_iter().flatten();
        let texts: Vec<_> = blocks.filter_map(|block| block["text"].as_str()).collect();
        texts.join("\n")
    }
}

pub struct Session {
    pub translator: Translator,
    /// The agent takes one prompt at a time, so the others wait here.
    pub queue: VecDeque<Prompt>,
    pub works: bool,
    /// The host found the agent at work and asked for a replay that did not begin yet. The replay has everything
    /// that comes before it.
    pub awaits_replay: bool,
    /// The answer that opens the session is not sent yet.
    pub opens: bool,
    /// How many changes of an option run. Their answers give all options.
    pub option_changes: usize,
    pub options: Vec<Value>,
    pub commands: Vec<Value>,
    /// Why the last work stopped. Empty before the first one.
    pub last_stop: Value,
}

impl Session {
    pub fn new(id: &str) -> Self {
        Self {
            translator: Translator::new(id),
            queue: VecDeque::new(),
            works: false,
            awaits_replay: false,
            opens: true,
            option_changes: 0,
            options: Vec::new(),
            commands: Vec::new(),
            last_stop: json!({}),
        }
    }

    /// Whether the replay will tell this update again.
    pub fn is_before_replay(&mut self, update: &Value) -> bool {
        match update["sessionUpdate"].as_str().unwrap_or_default() {
            // The agent tells a message of the user only in a replay.
            "user_message_chunk" => {
                self.awaits_replay = false;
                false
            }
            "agent_message_chunk" | "agent_thought_chunk" | "tool_call" | "tool_call_update" => {
                self.awaits_replay
            }
            _ => false,
        }
    }

    pub fn state(&self) -> Value {
        if self.works {
            return json!({ "sessionUpdate": "state_update", "state": "running" });
        }
        let mut state = json!({ "sessionUpdate": "state_update", "state": "idle" });
        for (name, value) in self.last_stop.as_object().into_iter().flatten() {
            state[name] = value.clone();
        }
        state
    }

    /// Keeps the settings of the agent. Returns a reason if the interface gets or has them in another way.
    pub fn remember(&mut self, update: &Value) -> Option<&'static str> {
        let list = |name: &str| update[name].as_array().cloned().unwrap_or_default();
        match update["sessionUpdate"].as_str()? {
            "available_commands_update" => {
                self.commands = list("availableCommands");
                self.opens
                    .then_some("The answer that opens the session gives the commands")
            }
            "config_option_update" => {
                let options = list("configOptions");
                let known = self.options == options;
                self.options = options;
                if self.opens || self.option_changes > 0 {
                    return Some("The next answer gives all options");
                }
                known.then_some("The interface already has these options")
            }
            _ => None,
        }
    }

    pub fn withdraw(&mut self, request: &Value) -> Option<Prompt> {
        let index = self
            .queue
            .iter()
            .position(|prompt| prompt.request == *request)?;
        self.queue.remove(index)
    }

    /// The parameters of `_app.circus/queue`. The agent does not say when it takes a steering message.
    pub fn queue_content(&self, id: &str) -> Value {
        let waiting: Vec<_> = self
            .queue
            .iter()
            .map(|prompt| json!({ "text": prompt.text(), "requestId": prompt.request }))
            .collect();
        json!({ "sessionId": id, "steering": [], "followUp": waiting })
    }
}
