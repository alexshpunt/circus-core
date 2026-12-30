//! What leaves a conversation when its agent goes back to a cursor.

use std::collections::HashSet;

use serde_json::Value;

use super::{item::key_of, told::Outline};

/// The cursor that the agent went back to. Nothing if the update is about something else.
pub fn rewound_to(update: &Value) -> Option<&str> {
    (update["sessionUpdate"] == "session_rewound").then(|| update["cursorId"].as_str())?
}

pub fn cursor_key(cursor: &str) -> String {
    key_of(&serde_json::json!({ "sessionUpdate": "cursor_update", "cursorId": cursor })).expect("a cursor has a key")
}

/// The keys of the items after the cursor, of the cursor itself and of each cursor next to one of these items.
/// Nothing if the cursor or the item next to it is not here.
pub fn removed(items: &[Outline], cursor: &str) -> Option<HashSet<String>> {
    let cursor = cursor_key(cursor);
    let anchor = items.iter().find(|item| item.key == cursor)?.anchor.as_ref()?;
    let place = items.iter().position(|item| item.key == anchor.key)?;
    let first = if anchor.is_before { place } else { place + 1 };
    // A cursor can come later than the item next to it, also after the next message.
    let mut removed: HashSet<_> =
        items[first..].iter().filter(|item| item.anchor.is_none()).map(|item| item.key.clone()).collect();
    let cursors = items.iter().filter(|item| item.anchor.as_ref().is_some_and(|anchor| removed.contains(&anchor.key)));
    let cursors: Vec<_> = cursors.map(|item| item.key.clone()).collect();
    removed.extend(cursors);
    removed.insert(cursor);
    Some(removed)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::history::item::Item;

    fn items() -> Vec<Outline> {
        let message = |sort: &str, id: &str| json!({ "sessionUpdate": sort, "messageId": id });
        let cursor = |id: &str, sort: &str, message: &str, position: &str| {
            json!({
                "sessionUpdate": "cursor_update",
                "cursorId": id,
                "anchor": { "type": sort, "messageId": message, "position": position },
            })
        };
        let updates = [
            message("user_message", "u1"),
            message("agent_message", "a1"),
            message("user_message", "u2"),
            // These came only after the next message.
            cursor("before u1", "user_message", "u1", "before"),
            cursor("after a1", "agent_message", "a1", "after"),
            message("agent_message", "a2"),
            cursor("before u2", "user_message", "u2", "before"),
            cursor("after a2", "agent_message", "a2", "after"),
        ];
        updates.iter().map(|update| Outline::of(&Item::new(key_of(update).unwrap(), update, None))).collect()
    }

    fn removed_ids(cursor: &str) -> Vec<String> {
        let items = items();
        let removed = removed(&items, cursor).unwrap();
        let keys = items.into_iter().map(|item| item.key).filter(|key| removed.contains(key));
        keys.map(|key| key.split_once('/').unwrap().1.to_owned()).collect()
    }

    #[test]
    fn everything_after_the_cursor_goes_and_late_cursors_of_the_rest_stay() {
        assert_eq!(removed_ids("before u2"), ["u2", "a2", "before u2", "after a2"]);
        assert_eq!(removed_ids("after a1"), ["u2", "after a1", "a2", "before u2", "after a2"]);
        assert_eq!(removed_ids("before u1").len(), items().len());
        assert_eq!(removed(&items(), "gone"), None);
    }
}
