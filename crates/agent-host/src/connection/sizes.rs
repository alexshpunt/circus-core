//! How large the context of each open session is, as far as its agent told it. A clown with a new agent gets as much
//! of its past as half of it.

use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard},
};

use serde_json::Value;

use crate::convert::meta::MODEL;

#[derive(Default)]
pub struct Sizes(Mutex<Known>);

#[derive(Default)]
struct Known {
    sessions: HashMap<String, Session>,
    /// The sessions of the requests whose answers have options and no session, by the ID of the request.
    requests: HashMap<String, String>,
}

#[derive(Default)]
struct Session {
    model: Option<String>,
    /// What the agent tells about the chosen model.
    of_model: Option<u64>,
    /// The one of the last `usage_update`.
    used: Option<u64>,
}

/// A size that counts for this model also in other sessions of the agent.
pub type Learned = (String, u64);

impl Sizes {
    fn known(&self) -> MutexGuard<'_, Known> {
        self.0.lock().expect("no code panics while it holds the sizes")
    }

    /// Notices a request to the agent.
    pub fn sent(&self, message: &Value) {
        let method = message["method"].as_str();
        if matches!(method, Some("session/resume" | "session/set_config_option"))
            && let Some(session) = message["params"]["sessionId"].as_str()
        {
            self.known().requests.insert(message["id"].to_string(), session.to_owned());
        }
    }

    /// Hears a message of the agent.
    pub fn hear(&self, message: &Value) -> Option<Learned> {
        let mut known = self.known();
        if message["method"].is_null() {
            let asked = known.requests.remove(&message["id"].to_string());
            let session = message["result"]["sessionId"].as_str().map(str::to_owned).or(asked)?;
            let options = message["result"]["configOptions"].as_array()?;
            return known.sessions.entry(session).or_default().take_options(options);
        }
        let update = &message["params"]["update"];
        let session = known.sessions.entry(message["params"]["sessionId"].as_str()?.to_owned()).or_default();
        match update["sessionUpdate"].as_str()? {
            "config_option_update" => session.take_options(update["configOptions"].as_array()?),
            "usage_update" => {
                session.used = Some(update["size"].as_u64().filter(|size| *size > 0)?);
                Some((session.model.clone()?, session.used?))
            }
            _ => None,
        }
    }

    pub fn model(&self, session: &str) -> Option<String> {
        self.known().sessions.get(session)?.model.clone()
    }

    pub fn forget(&self, session: &str) {
        self.known().sessions.remove(session);
    }

    /// `remembered` knows the size that the agent told for a model before.
    pub fn of(&self, session: &str, remembered: impl FnOnce(&str) -> Option<u64>) -> Option<u64> {
        let known = self.known();
        let session = known.sessions.get(session)?;
        session.used.or(session.of_model).or_else(|| remembered(session.model.as_deref()?))
    }
}

impl Session {
    fn take_options(&mut self, options: &[Value]) -> Option<Learned> {
        let option = options.iter().find(|option| option["category"] == "model" || option["configId"] == "model")?;
        let model = option["currentValue"].as_str()?;
        if self.model.as_deref() != Some(model) {
            // The former size was of another model.
            self.used = None;
            self.model = Some(model.to_owned());
        }
        let listed = option["options"].as_array().into_iter().flatten();
        let mut choices = listed.flat_map(|item| match item["options"].as_array() {
            Some(group) => group.iter().collect(),
            None => vec![item],
        });
        let chosen = choices.find(|choice| choice["value"] == model);
        self.of_model = chosen.and_then(|choice| choice["_meta"][MODEL]["size"].as_u64());
        Some((model.to_owned(), self.used.or(self.of_model)?))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn options(model: &str) -> Value {
        let large = json!({ "value": "pi/large", "_meta": { MODEL: { "size": 1000 } } });
        let choices = json!([{ "groupId": "pi", "options": [large] }, { "value": "opus" }]);
        json!([{ "configId": "model", "category": "model", "currentValue": model, "options": choices }])
    }

    fn update(update: Value) -> Value {
        json!({ "method": "session/update", "params": { "sessionId": "s", "update": update } })
    }

    #[test]
    fn a_session_has_the_size_that_its_agent_told_for_its_model() {
        let sizes = Sizes::default();
        let remembered = |model: &str| (model == "opus").then_some(7);
        assert_eq!(sizes.of("s", remembered), None);
        let opened = json!({ "id": 1, "result": { "sessionId": "s", "configOptions": options("pi/large") } });
        assert_eq!(sizes.hear(&opened), Some(("pi/large".to_owned(), 1000)));
        assert_eq!(sizes.of("s", remembered), Some(1000));
        let usage = update(json!({ "sessionUpdate": "usage_update", "used": 1, "size": 500 }));
        assert_eq!(sizes.hear(&usage), Some(("pi/large".to_owned(), 500)));
        assert_eq!(sizes.of("s", remembered), Some(500));

        sizes.sent(&json!({ "id": 2, "method": "session/set_config_option", "params": { "sessionId": "s" } }));
        assert_eq!(sizes.hear(&json!({ "id": 2, "result": { "configOptions": options("opus") } })), None);
        assert_eq!(sizes.of("s", remembered), Some(7), "the old size was of another model");
    }
}
