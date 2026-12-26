//! Blocks of work: the calls and thoughts between two messages. The screen folds each block under one line.

use std::collections::HashSet;

use jiff::{SignedDuration, Timestamp};

use super::item::{Item, Role};

/// The screen begins a new block after a pause as long as this.
const PAUSE: SignedDuration = SignedDuration::from_mins(2);

/// One finished block without a line.
#[derive(Debug, PartialEq)]
pub struct Work {
    pub session: String,
    /// The last message of the user before the block.
    pub request: Option<Item>,
    /// Never empty. The first one keeps the line.
    pub steps: Vec<Item>,
}

impl Work {
    pub fn key(&self) -> &str {
        &self.steps[0].key
    }
}

/// Finds the newest finished block without a line. `is_over` tells whether the last block of the conversation is
/// finished too: no message comes after it.
pub fn newest_without_line(
    session: &str,
    items: Vec<Item>,
    is_over: bool,
    skipped: &HashSet<String>,
) -> Option<Work> {
    let mut finished = Vec::new();
    let mut request = None;
    let mut steps: Vec<Item> = Vec::new();
    let mut last_activity: Option<Timestamp> = None;
    let mut finish = |steps: &mut Vec<Item>, request: &Option<Item>| {
        let steps = std::mem::take(steps);
        let needs_line = steps
            .first()
            .is_some_and(|first| first.line().is_none() && !skipped.contains(&first.key));
        if needs_line {
            finished.push((request.clone(), steps));
        }
    };

    for item in items {
        let role = item.role();
        if role == Role::Detail {
            continue;
        }
        let is_after_pause = item
            .time()
            .zip(last_activity)
            .is_some_and(|(start, last)| start.duration_since(last) >= PAUSE);
        if role != Role::Step || is_after_pause {
            finish(&mut steps, &request);
        }
        last_activity = last_activity.max(item.end());
        match role {
            Role::Step => steps.push(item),
            Role::Request => request = Some(item),
            Role::Reply | Role::Detail => {}
        }
    }
    if is_over {
        finish(&mut steps, &request);
    }

    let (request, steps) = finished.pop()?;
    Some(Work {
        session: session.to_owned(),
        request,
        steps,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{convert::meta::TIME, history::item::key_of};

    fn message(kind: &str, id: &str, time: &str) -> Item {
        let update = json!({
            "sessionUpdate": kind,
            "messageId": id,
            "content": [{ "type": "text", "text": id }],
            "_meta": { TIME: format!("2026-01-01T{time}Z") },
        });
        Item::new(key_of(&update).unwrap(), &update, None)
    }

    fn call(id: &str, time: &str) -> Item {
        let update = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": id,
            "status": "completed",
            "_meta": { TIME: format!("2026-01-01T{time}Z") },
        });
        Item::new(key_of(&update).unwrap(), &update, None)
    }

    fn newest(items: &[Item], is_over: bool, skipped: &[&str]) -> Option<Vec<String>> {
        let skipped = skipped.iter().map(|key| (*key).to_owned()).collect();
        let work = newest_without_line("s", items.to_vec(), is_over, &skipped)?;
        Some(work.steps.into_iter().map(|item| item.key).collect())
    }

    #[test]
    fn block_ends_at_a_message_and_the_last_one_at_the_end_of_the_turn() {
        let items = [
            message("user_message", "u1", "10:00:00"),
            message("agent_thought", "t1", "10:00:01"),
            call("c1", "10:00:02"),
            message("agent_message", "a1", "10:00:03"),
            call("c2", "10:00:04"),
        ];
        let first = Some(vec!["messageId/t1".to_owned(), "toolCallId/c1".to_owned()]);
        assert_eq!(newest(&items, false, &[]), first);
        assert_eq!(
            newest(&items, true, &[]),
            Some(vec!["toolCallId/c2".to_owned()])
        );
        assert_eq!(newest(&items, true, &["toolCallId/c2"]), first);
    }

    #[test]
    fn block_with_a_line_needs_no_other() {
        let mut step = call("c1", "10:00:00");
        step.set_line("Done");
        let items = [step, message("agent_message", "a1", "10:00:03")];
        assert_eq!(newest(&items, true, &[]), None);
    }

    #[test]
    fn long_pause_ends_a_block() {
        let items = [call("c1", "10:00:00"), call("c2", "10:02:00")];
        assert_eq!(
            newest(&items, false, &[]),
            Some(vec!["toolCallId/c1".to_owned()])
        );
    }
}
