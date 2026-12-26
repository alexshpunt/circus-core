//! What the agent told about its session, so that the host can open the session again without the agent.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// The parts of a setup that an update replaces, by the kind of the update.
const SETUP_UPDATES: [(&str, &str); 2] = [
    ("config_option_update", "configOptions"),
    ("available_commands_update", "availableCommands"),
];

#[derive(Default, Serialize, Deserialize)]
pub struct Facts {
    /// The process can also have sessions of subagents.
    session: Option<String>,
    /// The answer to a request that opens the session.
    setup: Map<String, Value>,
    /// The last updates about the title and the state.
    title: Option<Value>,
    state: Option<Value>,
}

impl Facts {
    pub fn of(session: Option<&str>) -> Self {
        Self {
            session: session.map(str::to_owned),
            ..Self::default()
        }
    }

    pub fn follow(&mut self, message: &Value) {
        if let Some(result) = message["result"].as_object() {
            self.take_result(result);
        }
        let (session, update) = (
            &message["params"]["sessionId"],
            &message["params"]["update"],
        );
        if session.as_str().is_none() || session.as_str() != self.session.as_deref() {
            return;
        }
        let kind = update["sessionUpdate"].as_str().unwrap_or_default();
        if kind == "state_update" {
            self.state = Some(update.clone());
        } else if kind == "session_info_update" && !update["title"].is_null() {
            self.title = Some(update.clone());
        } else if let Some((_, part)) = SETUP_UPDATES.iter().find(|(name, _)| *name == kind) {
            self.setup.insert((*part).to_owned(), update[*part].clone());
        }
    }

    fn take_result(&mut self, result: &Map<String, Value>) {
        if !result.contains_key("configOptions") {
            return;
        }
        for (part, value) in result {
            if part == "sessionId" {
                self.session = value.as_str().map(str::to_owned);
            } else {
                self.setup.insert(part.clone(), value.clone());
            }
        }
    }

    /// Answers a request to open the session, as the agent would.
    pub fn open(&self, request: &Value) -> Vec<Value> {
        let updates = [&self.title, &self.state].into_iter().flatten();
        let updates = updates.map(|update| {
            let params = json!({ "sessionId": self.session, "update": update });
            json!({ "jsonrpc": "2.0", "method": "session/update", "params": params })
        });
        let answer = json!({ "jsonrpc": "2.0", "id": request["id"], "result": self.setup });
        updates.chain([answer]).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_opens_with_its_last_setup() {
        let mut facts = Facts::of(Some("key"));
        let update = |session: &str, update: Value| json!({ "params": { "sessionId": session, "update": update } });
        for message in [
            json!({ "result": { "sessionId": "s", "configOptions": [1], "availableCommands": ["a"] } }),
            json!({ "result": { "messageId": "m" } }),
            update(
                "s",
                json!({ "sessionUpdate": "config_option_update", "configOptions": [2] }),
            ),
            update(
                "child",
                json!({ "sessionUpdate": "config_option_update", "configOptions": [3] }),
            ),
            update(
                "s",
                json!({ "sessionUpdate": "state_update", "state": "requires_action" }),
            ),
            update(
                "child",
                json!({ "sessionUpdate": "state_update", "state": "idle" }),
            ),
            update(
                "s",
                json!({ "sessionUpdate": "session_info_update", "title": "Name" }),
            ),
            update(
                "s",
                json!({ "sessionUpdate": "session_info_update", "_meta": {} }),
            ),
        ] {
            facts.follow(&message);
        }

        let kept = serde_json::to_value(&facts).unwrap();
        let facts: Facts = serde_json::from_value(kept).unwrap();
        let told = facts.open(&json!({ "id": 7 }));
        let updates: Vec<_> = told
            .iter()
            .map(|message| &message["params"]["update"])
            .collect();
        assert_eq!(updates[0]["title"], "Name");
        assert_eq!(updates[1]["state"], "requires_action");
        assert_eq!(told[0]["params"]["sessionId"], "s");
        let setup = json!({ "configOptions": [2], "availableCommands": ["a"] });
        assert_eq!((&told[2]["id"], &told[2]["result"]), (&json!(7), &setup));
    }
}
