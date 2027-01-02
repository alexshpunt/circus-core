//! The state of one open session: its work, its waiting prompts and what the agent told about its settings.

use std::collections::VecDeque;

use serde_json::{Value, json};

use super::{setup, updates::Translator};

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
    /// The IDs of the options that the agent has in the form from before the config options. It has other requests for
    /// them, and its answers do not tell them again.
    former: Vec<&'static str>,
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
            former: Vec::new(),
            commands: Vec::new(),
            last_stop: json!({}),
        }
    }

    /// Takes the options from the answer that opens the session.
    pub fn learn_options(&mut self, opened: &Value) {
        self.options = setup::config_options(&opened["configOptions"]);
        self.former.clear();
        for (id, option) in setup::former_options(opened) {
            // An agent can tell both forms of the same setting.
            if !self.options.iter().any(|known| known["category"] == id || known["configId"] == id) {
                self.former.push(id);
                self.options.push(option);
            }
        }
    }

    /// The request to the agent for this change.
    pub fn change_request(&self, id: &str, change: &Value) -> (&'static str, Value) {
        let value = &change["value"];
        match change["configId"].as_str().filter(|option| self.former.contains(option)) {
            Some("mode") => ("session/set_mode", json!({ "sessionId": id, "modeId": value })),
            Some(_) => ("session/set_model", json!({ "sessionId": id, "modelId": value })),
            None => ("session/set_config_option", set_option(id, change)),
        }
    }

    /// The agent agreed to the change.
    pub fn changed(&mut self, change: &Value, answer: &Value) {
        let is_former = self.former.iter().any(|id| change["configId"] == *id);
        self.options = if is_former {
            self.with_value(&change["configId"], &change["value"])
        } else {
            self.with_former(setup::config_options(&answer["configOptions"]))
        };
    }

    /// An update of the settings with all of them, if the agent tells only the ones in one form.
    pub fn with_all_options(&self, update: &Value) -> Option<Value> {
        let options = match update["sessionUpdate"].as_str()? {
            "config_option_update" if !self.former.is_empty() => {
                self.with_former(setup::config_options(&update["configOptions"]))
            }
            "current_mode_update" if self.former.contains(&"mode") => {
                self.with_value(&"mode".into(), &update["currentModeId"])
            }
            _ => return None,
        };
        Some(json!({ "sessionUpdate": "config_option_update", "configOptions": options }))
    }

    fn with_former(&self, mut options: Vec<Value>) -> Vec<Value> {
        let is_former = |option: &&Value| self.former.iter().any(|id| option["configId"] == *id);
        options.extend(self.options.iter().filter(is_former).cloned());
        options
    }

    fn with_value(&self, id: &Value, value: &Value) -> Vec<Value> {
        let mut options = self.options.clone();
        for option in options.iter_mut().filter(|option| option["configId"] == *id) {
            option["currentValue"] = value.clone();
        }
        options
    }

    /// Whether the replay will tell this update again.
    pub fn is_before_replay(&mut self, update: &Value) -> bool {
        match update["sessionUpdate"].as_str().unwrap_or_default() {
            // The agent tells a message of the user only in a replay.
            "user_message_chunk" => {
                self.awaits_replay = false;
                false
            }
            "agent_message_chunk" | "agent_thought_chunk" | "tool_call" | "tool_call_update" => self.awaits_replay,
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
                self.opens.then_some("The answer that opens the session gives the commands")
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
        let index = self.queue.iter().position(|prompt| prompt.request == *request)?;
        self.queue.remove(index)
    }

    /// The parameters of `_app.circus/queue`. The agent does not say when it takes a steering message.
    pub fn queue_content(&self, id: &str) -> Value {
        let waiting: Vec<_> =
            self.queue.iter().map(|prompt| json!({ "text": prompt.text(), "requestId": prompt.request })).collect();
        json!({ "sessionId": id, "steering": [], "followUp": waiting })
    }
}

fn set_option(session: &str, option: &Value) -> Value {
    let mut params = json!({
        "sessionId": session,
        "configId": option["configId"],
        "value": option["value"],
    });
    if option["value"].is_boolean() {
        params["type"] = "boolean".into();
    }
    params
}
