//! Updates of an ACP v1 session as the ones of v2. No input or output: the same
//! updates always give the same result, except for the ID of a message that the agent gives none.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Value, json};
use uuid::Uuid;

use super::{setup, tools};
use crate::convert::notice;

const CHILD: &str = "opencode/child-session";
const RETRY: &str = "opencode/retry";
const COMPACTION: &str = "opencode/compaction";

#[derive(Debug, PartialEq)]
pub enum Translation {
    /// The updates and the sessions that they belong to: v2 gives a subagent a session of its own.
    Updates(Vec<(String, Value)>),
    /// The update adds nothing. The text says why.
    Skipped(&'static str),
    /// The agent has an update that the converter was not written for.
    Unknown,
}

pub struct Translator {
    session: String,
    /// The kind and the ID of the message that the agent writes without an ID of its own.
    unnamed: Option<(String, String)>,
    /// The sessions of the calls without an end, by the IDs of the calls.
    open_calls: BTreeMap<String, String>,
    /// An update of a call does not repeat the name of the tool.
    call_names: HashMap<String, Value>,
    /// The parents of the subagents that the interface knows.
    children: BTreeMap<String, String>,
}

impl Translator {
    pub fn new(session: &str) -> Self {
        Self {
            session: session.to_owned(),
            unnamed: None,
            open_calls: BTreeMap::new(),
            call_names: HashMap::new(),
            children: BTreeMap::new(),
        }
    }

    pub fn translate(&mut self, update: &Value) -> Translation {
        let mut updates = Vec::new();
        let child = update["_meta"][CHILD].clone();
        let target = self.target(&child, &mut updates);

        let mut update = update.clone();
        if let Some(meta) = update.get_mut("_meta").and_then(Value::as_object_mut) {
            meta.shift_remove(CHILD);
            if meta.is_empty() {
                setup::remove(&mut update, "_meta");
            }
        }
        match self.convert(&target, &child, update) {
            Ok(update) => {
                updates.push((target, update));
                Translation::Updates(updates)
            }
            Err(other) if updates.is_empty() => other,
            Err(_) => Translation::Updates(updates),
        }
    }

    /// The call of a permission request and the session that asks, after the updates that announce this session.
    pub fn asking_call(&mut self, call: &Value) -> (Vec<(String, Value)>, String, Value) {
        let mut updates = Vec::new();
        let child = call["_meta"][CHILD].clone();
        let target = self.target(&child, &mut updates);
        let mut call = self.convert_call(&target, &child, call.clone());
        // The open request already says that the call waits. v1 does not say when it goes on.
        setup::remove(&mut call, "status");
        setup::remove(&mut call, "_meta");
        (updates, target, call)
    }

    /// The work is over: nothing that is still open gets an end from the agent.
    pub fn finish(&mut self) -> Vec<(String, Value)> {
        self.unnamed = None;
        let calls = std::mem::take(&mut self.open_calls);
        let calls = calls.into_iter().map(|(id, session)| (session, tools::cancelled(&id)));
        // OpenCode reports a subagent only while a prompt runs, so its state is unknown now.
        let children = std::mem::take(&mut self.children);
        let children = children.into_iter().map(|(child, parent)| {
            let update = json!({ "sessionUpdate": "subagent_update", "sessionId": child, "state": null });
            (parent, update)
        });
        calls.chain(children).collect()
    }

    /// The session of the update. The first sign of a subagent announces it to its parent.
    fn target(&mut self, child: &Value, updates: &mut Vec<(String, Value)>) -> String {
        let Some(id) = child["id"].as_str() else {
            return self.session.clone();
        };
        if !self.children.contains_key(id) {
            let parent = child["parentID"].as_str().unwrap_or(&self.session).to_owned();
            let update = json!({
                "sessionUpdate": "subagent_update",
                "sessionId": id,
                "title": child["title"],
                "state": { "state": "running" },
            });
            updates.push((parent.clone(), update));
            self.children.insert(id.to_owned(), parent);
        }
        id.to_owned()
    }

    fn convert(&mut self, target: &str, child: &Value, mut update: Value) -> Result<Value, Translation> {
        use Translation::{Skipped, Unknown};

        let kind = update["sessionUpdate"].as_str().unwrap_or_default();
        if matches!(kind, "tool_call" | "plan") {
            self.unnamed = None;
        }
        match kind {
            "user_message_chunk" | "agent_message_chunk" | "agent_thought_chunk" => {
                if update["content"]["text"] == "" {
                    return Err(Skipped("The text is empty"));
                }
                if update["messageId"].is_null() {
                    update["messageId"] = self.message_of(&update).into();
                } else {
                    self.unnamed = None;
                }
                return Ok(update);
            }
            "tool_call" | "tool_call_update" => {
                update["sessionUpdate"] = "tool_call_update".into();
                return Ok(self.convert_call(target, child, update));
            }
            "available_commands_update" => {
                let commands = setup::available_commands(&update["availableCommands"]);
                update["availableCommands"] = commands.into();
            }
            "config_option_update" => {
                update["configOptions"] = setup::config_options(&update["configOptions"]).into();
            }
            "plan" => {
                let plan = json!({ "type": "items", "planId": "plan", "entries": update["entries"] });
                return Ok(json!({ "sessionUpdate": "plan_update", "plan": plan }));
            }
            "session_info_update" => return session_info(update),
            "usage_update" | "compaction_update" | "compaction_summary_chunk" => {}
            "current_mode_update" => {
                return Err(Skipped("The mode is also one of the config options"));
            }
            _ => return Err(Unknown),
        }
        Ok(update)
    }

    /// v1 lets an agent leave out the ID. Then a message goes on until the agent writes another kind, calls a tool or
    /// ends its work.
    fn message_of(&mut self, chunk: &Value) -> String {
        let kind = chunk["sessionUpdate"].as_str().unwrap_or_default();
        if let Some((current, id)) = &self.unnamed
            && current == kind
        {
            return id.clone();
        }
        // Never one of a former process. The history knows a message of a replay by its text.
        let id = format!("{kind}-{}", Uuid::now_v7());
        self.unnamed = Some((kind.to_owned(), id.clone()));
        id
    }

    fn convert_call(&mut self, target: &str, child: &Value, mut call: Value) -> Value {
        let id = call["toolCallId"].as_str().unwrap_or_default().to_owned();
        if call["name"].is_null() {
            if let Some(name) = self.call_names.get(&id) {
                call["name"] = name.clone();
            }
        } else {
            self.call_names.insert(id.clone(), call["name"].clone());
        }
        // The session of the subagent already has this title.
        if let (Some(prefix), Some(title)) = (child["title"].as_str(), call["title"].as_str())
            && let Some(title) = title.strip_prefix(prefix).and_then(|title| title.strip_prefix(": "))
        {
            call["title"] = title.to_owned().into();
        }

        let call = tools::convert(&call);
        if tools::has_ended(&call) {
            self.open_calls.remove(&id);
        } else {
            self.open_calls.insert(id, target.to_owned());
        }
        call
    }
}

/// OpenCode tells here also about retries, and about the compaction of a subagent.
fn session_info(update: Value) -> Result<Value, Translation> {
    let meta = &update["_meta"];
    if let Some(retry) = meta.get(RETRY) {
        if retry.is_null() {
            return Err(Translation::Skipped("The next answer shows the retry"));
        }
        let title = format!("Trying again, attempt {}", retry["attempt"]);
        return Ok(notice("warning", &title, retry["error"]["message"].as_str()));
    }
    if let Some(compaction) = meta.get(COMPACTION) {
        let status = match compaction["status"].as_str().unwrap_or_default() {
            "started" => "in_progress",
            status => status,
        };
        let mut update = json!({
            "sessionUpdate": "compaction_update",
            "compactionId": compaction["messageId"],
            "status": status,
        });
        if let Some(error) = compaction["error"]["message"].as_str() {
            update["error"] = error.into();
        }
        return Ok(update);
    }
    Ok(update)
}

/// The counts of a prompt. v1 counts the cache apart from the input and the thoughts apart from the output.
pub fn token_usage(usage: &Value) -> Option<Value> {
    let count = |name: &str| usage[name].as_u64().unwrap_or_default();
    let cached = [count("cachedReadTokens"), count("cachedWriteTokens")];
    let input = count("inputTokens") + cached[0] + cached[1];
    let output = count("outputTokens") + count("thoughtTokens");
    (input + output > 0).then(|| {
        json!({
            "sessionUpdate": "token_usage",
            "usage": {
                "totalTokens": input + output,
                "inputTokens": input,
                "outputTokens": output,
                "thoughtTokens": count("thoughtTokens"),
                "cachedReadTokens": cached[0],
                "cachedWriteTokens": cached[1],
            },
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn updates(translation: Translation) -> Vec<(String, Value)> {
        match translation {
            Translation::Updates(updates) => updates,
            other => panic!("no updates: {other:?}"),
        }
    }

    #[test]
    fn subagent_gets_its_own_session() {
        let mut translator = Translator::new("s1");
        let child = json!({ "id": "c1", "parentID": "s1", "depth": 1, "title": "Look" });
        let call = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "c1:t1",
            "name": "read",
            "title": "Look: read",
            "status": "pending",
            "_meta": { CHILD: child },
        });

        let first = updates(translator.translate(&call));
        assert_eq!(first.len(), 2);
        assert_eq!((first[0].0.as_str(), &first[0].1["sessionId"]), ("s1", &json!("c1")));
        assert_eq!((first[1].0.as_str(), &first[1].1["title"]), ("c1", &json!("read")));
        assert_eq!(updates(translator.translate(&call)).len(), 1, "announced once");

        let end = translator.finish();
        assert_eq!((end[0].0.as_str(), &end[0].1["status"]), ("c1", &json!("cancelled")));
        assert_eq!((end[1].0.as_str(), &end[1].1["state"]), ("s1", &Value::Null));
    }

    #[test]
    fn retry_is_a_notice() {
        let retry = json!({ "attempt": 2, "error": { "message": "Rate limit exceeded" } });
        let update = json!({ "sessionUpdate": "session_info_update", "_meta": { RETRY: retry } });
        let updates = updates(Translator::new("s1").translate(&update));
        assert_eq!(updates[0].1["title"], "Trying again, attempt 2");
        assert_eq!(updates[0].1["description"], "Rate limit exceeded");
    }

    #[test]
    fn total_is_the_sum_of_input_and_output() {
        let usage = json!({
            "inputTokens": 12, "outputTokens": 117, "totalTokens": 38747,
            "thoughtTokens": 22, "cachedReadTokens": 38335, "cachedWriteTokens": 261,
        });
        let update = token_usage(&usage).unwrap();
        assert_eq!(update["usage"]["totalTokens"], 38747);
        assert_eq!(update["usage"]["outputTokens"], 139);
    }
}
