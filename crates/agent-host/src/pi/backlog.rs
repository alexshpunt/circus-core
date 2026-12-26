//! How a session continues when Pi worked on without its host. The stored entries of Pi are the conversation up to
//! the last checkpoint. The events after it wait in the backlog until the session showed these entries.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::keeper::{Past, Pipe, Record};

/// What the forgotten events said, for the next host.
#[derive(Debug, Serialize, Deserialize)]
pub struct Covered {
    /// The last stored entry that the forgotten events led to.
    pub last_entry: Option<String>,
    pub leaf: Value,
    pub standing: Standing,
}

/// The records that still count although their moment is over: open questions, the queue, the status lines and
/// widgets of extensions. Pi sends them only once.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Standing(BTreeMap<String, Value>);

impl Standing {
    pub fn keep(&mut self, record: &Value) {
        let text = |name: &str| record[name].as_str().unwrap_or_default();
        let key = match (text("type"), text("method")) {
            ("queue_update", _) => "queue".to_owned(),
            (_, "setStatus") => format!("status/{}", text("statusKey")),
            (_, "setWidget") => format!("widget/{}", text("widgetKey")),
            (_, "select" | "confirm" | "input" | "editor") => question(&record["id"]),
            _ => return,
        };
        self.0.insert(key, record.clone());
    }

    /// `id` is the ID that Pi gave to the question.
    pub fn drop_question(&mut self, id: &Value) {
        self.0.remove(&question(id));
    }
}

fn question(id: &Value) -> String {
    format!("question/{}", id.as_str().unwrap_or_default())
}

pub struct Backlog {
    /// Empty if the former host was gone before its first checkpoint.
    covered: Option<Covered>,
    pub records: Vec<Value>,
}

impl Backlog {
    pub fn new(past: Past) -> Self {
        let covered: Option<Covered> = past
            .state
            .and_then(|state| serde_json::from_value(state).ok());
        let standing = covered
            .iter()
            .flat_map(|covered| covered.standing.0.values());
        let mut records: Vec<Value> = standing.cloned().collect();

        for Record { pipe, line } in past.records {
            let Ok(record) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            match (pipe, record["type"].as_str().unwrap_or_default()) {
                // The answers belong to the former host, and the session asks for the current options itself.
                (Pipe::Output, "response" | "thinking_level_changed") => {}
                (Pipe::Output, _) => records.push(record),
                (Pipe::Input, "extension_ui_response") => {
                    records.retain(|asked| !is_question(asked) || asked["id"] != record["id"]);
                }
                _ => {}
            }
        }
        if covered.is_none() {
            // Nobody knows which of these events are in the stored entries. A session that never opened has no
            // events that matter, except for what an extension asks at the start.
            records.retain(is_question);
        }
        Self { covered, records }
    }

    /// The stored entries that the backlog does not repeat, and their leaf.
    pub fn covered<'a>(
        &'a self,
        entries: &'a [Value],
        leaf: &'a Value,
    ) -> (&'a [Value], &'a Value) {
        let Some(covered) = &self.covered else {
            return (entries, leaf);
        };
        let Some(last) = &covered.last_entry else {
            return (&[], &covered.leaf);
        };
        match entries.iter().position(|entry| entry["id"] == *last) {
            Some(last) => (&entries[..=last], &covered.leaf),
            None => (entries, leaf),
        }
    }
}

fn is_question(record: &Value) -> bool {
    record["type"] == "extension_ui_request"
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn past(state: Option<Value>, lines: &[(Pipe, Value)]) -> Past {
        let records = lines.iter().map(|(pipe, line)| Record {
            pipe: *pipe,
            line: line.to_string(),
        });
        Past {
            state,
            records: records.collect(),
        }
    }

    #[test]
    fn answered_questions_do_not_come_back() {
        let ask =
            |id: &str| json!({ "type": "extension_ui_request", "id": id, "method": "confirm" });
        let answer = |id: &str| json!({ "type": "extension_ui_response", "id": id });
        let mut standing = Standing::default();
        standing.keep(&ask("old"));
        standing.keep(&ask("older"));
        let covered = Covered {
            last_entry: None,
            leaf: Value::Null,
            standing,
        };

        let backlog = Backlog::new(past(
            Some(serde_json::to_value(covered).unwrap()),
            &[
                (Pipe::Input, answer("old")),
                (Pipe::Output, ask("new")),
                (Pipe::Output, json!({ "type": "response", "id": "x" })),
                (Pipe::Output, json!({ "type": "agent_start" })),
                (Pipe::Output, ask("newest")),
                (Pipe::Input, answer("newest")),
            ],
        ));
        let agent_start = json!({ "type": "agent_start" });
        assert_eq!(backlog.records, [ask("older"), ask("new"), agent_start]);
    }

    #[test]
    fn entries_after_the_checkpoint_come_from_the_events() {
        let entries = [json!({ "id": "a" }), json!({ "id": "b" })];
        let leaf = json!("b");
        let with = |last_entry: Option<&str>| {
            let state = json!({ "last_entry": last_entry, "leaf": "a", "standing": {} });
            Backlog::new(past(Some(state), &[]))
        };
        assert_eq!(
            with(Some("a")).covered(&entries, &leaf),
            (&entries[..1], &json!("a"))
        );
        assert_eq!(with(None).covered(&entries, &leaf).0, &entries[..0]);
        assert_eq!(
            Backlog::new(past(None, &[])).covered(&entries, &leaf).0,
            entries
        );
    }
}
