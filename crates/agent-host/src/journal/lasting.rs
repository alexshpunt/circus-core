//! The lines that still count after their file is gone. An agent tells the conversation again when an interface asks for
//! it, but it does not tell again who waits for an answer or what the session uses. These lines stay in memory, and only
//! the last one of each kind.

use std::collections::HashMap;

use serde_json::Value;

use super::{Direction, Entry, lines::Line};

/// Updates about the session. All others belong to the conversation, or the agent tells them after each replay.
const SESSION_UPDATES: [&str; 4] =
    ["available_commands_update", "config_option_update", "session_info_update", "usage_update"];
const SESSION_NOTES: [&str; 4] =
    ["_app.circus/outbox", "_app.circus/queue", "_app.circus/status", "_app.circus/widget"];
/// What the agent tells about itself and not about a session.
const AGENT_NOTES: [&str; 2] = ["auth/status_update", "quota/status_update"];
/// How the notes about the end of a session begin.
const ENDS: [&str; 2] = ["Exited", "Lost the connection"];

/// What a line changes for the lines before it.
#[derive(Debug, PartialEq)]
pub(super) enum Change {
    /// The line stays until the next one with the same topic.
    Stays { topic: String, session: Option<String> },
    /// The line answers or cancels the request with this topic.
    Settles(String),
    /// The process of the session is gone, and with it everything that it told.
    Ends(String),
    /// The session works, so its last end does not count any more.
    Lives(String),
}

impl Change {
    pub fn of(entry: &Entry) -> Option<Self> {
        if let (Direction::Host, Some(text)) = (entry.direction, &entry.text) {
            let is_end = ENDS.iter().any(|end| text.starts_with(end));
            let (_, session) = text.strip_suffix(')')?.rsplit_once("(session ")?;
            return is_end.then(|| Self::Ends(session.to_owned()));
        }
        let message = entry.message.as_ref()?;
        let params = &message["params"];
        let session = params["sessionId"].as_str().map(str::to_owned);
        let (sender, receiver) = match entry.direction {
            Direction::ToAgent => ("host", "agent"),
            Direction::FromAgent => ("agent", "host"),
            Direction::Stderr | Direction::Host => return None,
        };

        let Some(method) = message["method"].as_str() else {
            // The interface learns from this answer what the agent can do.
            if message["result"]["capabilities"].is_object() {
                return Some(Self::Stays { topic: "capabilities".to_owned(), session: None });
            }
            return Some(Self::Settles(request(receiver, &message["id"])));
        };
        if !message["id"].is_null() {
            // Without the first lines of its replay, an interface would take the rest for the whole conversation. And the
            // answer to `initialize` stays without its request.
            if !params["replayFrom"].is_null() || method == "initialize" {
                return None;
            }
            return Some(Self::Stays { topic: request(sender, &message["id"]), session });
        }
        if method == "$/cancel_request" && matches!(entry.direction, Direction::FromAgent) {
            return Some(Self::Settles(request(sender, &params["requestId"])));
        }

        if matches!(entry.direction, Direction::FromAgent) && AGENT_NOTES.contains(&method) {
            return Some(Self::Stays { topic: method.to_owned(), session: None });
        }

        let session = session?;
        let topic = match params["update"]["sessionUpdate"].as_str() {
            // One update has the title and another one the folder.
            Some(kind) if SESSION_UPDATES.contains(&kind) => {
                let update = &params["update"];
                format!("{kind}/{}/{}", names(update), names(&update["_meta"]))
            }
            None if SESSION_NOTES.contains(&method) => format!("{method}/{}", params["key"]),
            _ => return matches!(entry.direction, Direction::FromAgent).then_some(Self::Lives(session)),
        };
        Some(Self::Stays { topic: format!("{session}/{topic}"), session: Some(session) })
    }
}

fn request(sender: &str, id: &Value) -> String {
    format!("request of the {sender}/{id}")
}

fn end_of(session: &str) -> String {
    format!("{session}/end")
}

fn names(object: &Value) -> String {
    let mut names: Vec<_> = object.as_object().into_iter().flatten().map(|(name, _)| name.as_str()).collect();
    names.sort_unstable();
    names.join(",")
}

struct Lasting {
    session: Option<String>,
    line: Line,
}

/// By the agent, then by the topic.
#[derive(Default)]
pub(super) struct LastingLines(HashMap<String, HashMap<String, Lasting>>);

impl LastingLines {
    pub fn take(&mut self, agent: &str, change: Change, line: &Line) {
        let lines = self.0.entry(agent.to_owned()).or_default();
        match change {
            Change::Stays { topic, session } => {
                lines.insert(topic, Lasting { session, line: line.clone() });
            }
            Change::Settles(topic) => {
                lines.remove(&topic);
            }
            Change::Ends(session) => {
                lines.retain(|_, lasting| lasting.session.as_ref() != Some(&session));
                lines.insert(end_of(&session), Lasting { session: Some(session), line: line.clone() });
            }
            Change::Lives(session) => {
                lines.remove(&end_of(&session));
            }
        }
    }

    /// The lines after `first` until `last`, in order.
    pub fn between(&self, first: usize, last: usize) -> Vec<Line> {
        let all = self.0.values().flat_map(HashMap::values).map(|lasting| &lasting.line);
        let mut lines: Vec<_> = all.filter(|line| line.seq > first && line.seq <= last).cloned().collect();
        lines.sort_unstable_by_key(|line| line.seq);
        lines
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const NOTHING: [usize; 0] = [];

    fn left_of(entries: Vec<Entry>) -> Vec<usize> {
        let mut lines = LastingLines::default();
        let count = entries.len();
        for (seq, entry) in (1..).zip(entries) {
            if let Some(change) = Change::of(&entry) {
                lines.take(&entry.agent, change, &Line { seq, json: "".into() });
            }
        }
        lines.between(0, count).iter().map(|line| line.seq).collect()
    }

    fn message(direction: Direction, message: Value) -> Entry {
        Entry { message: Some(message), ..Entry::new("fake", direction) }
    }

    fn told(update: &Value) -> Entry {
        let params = json!({ "sessionId": "s", "update": update });
        message(Direction::FromAgent, json!({ "method": "session/update", "params": params }))
    }

    fn note(text: &str) -> Entry {
        Entry { text: Some(text.to_owned()), ..Entry::new("fake", Direction::Host) }
    }

    fn question() -> Entry {
        let params = json!({ "sessionId": "s" });
        message(Direction::FromAgent, json!({ "id": 1, "method": "elicitation/create", "params": params }))
    }

    #[test]
    fn requests_stay_until_their_answer() {
        let prompt = |id: u64| {
            let params = json!({ "sessionId": "s" });
            message(Direction::ToAgent, json!({ "id": id, "method": "session/prompt", "params": params }))
        };
        // The question of the agent and the first prompt have the same ID.
        let entries = vec![
            prompt(1),
            prompt(2),
            question(),
            message(Direction::FromAgent, json!({ "id": 1, "result": { "messageId": "m" } })),
        ];
        assert_eq!(left_of(entries), [2, 3]);

        assert_eq!(left_of(vec![question(), message(Direction::ToAgent, json!({ "id": 1, "result": {} }))]), NOTHING);
        let cancel = json!({ "method": "$/cancel_request", "params": { "requestId": 1 } });
        assert_eq!(left_of(vec![question(), message(Direction::FromAgent, cancel)]), NOTHING);
    }

    #[test]
    fn half_a_replay_is_no_replay() {
        let params = json!({ "sessionId": "s", "replayFrom": { "type": "start" } });
        let resume = json!({ "id": 1, "method": "session/resume", "params": params });
        assert_eq!(left_of(vec![message(Direction::ToAgent, resume)]), NOTHING);
    }

    #[test]
    fn last_line_of_each_kind_stays_without_the_conversation() {
        let entries = vec![
            message(Direction::ToAgent, json!({ "id": 0, "method": "initialize", "params": {} })),
            message(Direction::FromAgent, json!({ "id": 0, "result": { "capabilities": {} } })),
            told(&json!({ "sessionUpdate": "usage_update", "used": 1 })),
            told(&json!({ "sessionUpdate": "session_info_update", "title": "Name" })),
            told(&json!({ "sessionUpdate": "session_info_update", "_meta": { "folder": "/" } })),
            told(&json!({ "sessionUpdate": "agent_message_chunk", "messageId": "m" })),
            told(&json!({ "sessionUpdate": "usage_update", "used": 2 })),
        ];
        assert_eq!(left_of(entries), [2, 4, 5, 7]);
    }

    #[test]
    fn last_limits_and_login_of_the_agent_stay_after_its_sessions() {
        let told = |method: &str| message(Direction::FromAgent, json!({ "method": method, "params": {} }));
        let entries = vec![
            told("quota/status_update"),
            told("auth/status_update"),
            told("quota/status_update"),
            told("other/update"),
            note("Exited: 0 (session s)"),
        ];
        assert_eq!(left_of(entries), [2, 3, 5]);
    }

    #[test]
    fn last_list_of_waiting_messages_stays() {
        let waiting = |prompts: Value| {
            let params = json!({ "sessionId": "s", "prompts": prompts });
            message(Direction::FromAgent, json!({ "method": "_app.circus/outbox", "params": params }))
        };
        assert_eq!(left_of(vec![waiting(json!([{ "requestId": 1 }])), waiting(json!([]))]), [2]);
        assert_eq!(left_of(vec![note("Exited: 0 (session s)"), waiting(json!([]))]), [1, 2]);
    }

    #[test]
    fn end_of_a_session_stays_until_it_works_again() {
        let work = || told(&json!({ "sessionUpdate": "state_update", "state": "running" }));
        let end = "Exited: 0 (session s)";
        assert_eq!(left_of(vec![question(), note(end)]), [2]);
        assert_eq!(left_of(vec![note(end), work()]), NOTHING);
        assert_eq!(left_of(vec![question(), note("Exited: 0 (session other)"), note("s")]), [1, 2]);
    }
}
