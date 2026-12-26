//! Joins what an agent tells again with what we have. The agent wins where both know an item,
//! and an item that the agent forgot stays.

use std::collections::{HashMap, HashSet, VecDeque};

use jiff::SignedDuration;
use serde_json::Value;

use super::item::{Item, Likeness};
use crate::convert::meta::TIME;

/// A stored entry gets its time after the event about it, some moments at most.
const SAME_TIME: SignedDuration = SignedDuration::from_mins(2);

/// The items of a replay, in the order in which they begin.
#[derive(Default)]
pub struct Replay {
    items: Vec<Item>,
    places: HashMap<String, usize>,
}

impl Replay {
    pub fn take(&mut self, key: String, update: &Value) {
        if let Some(place) = self.places.get(&key) {
            return self.items[*place].apply(update, None);
        }
        self.places.insert(key.clone(), self.items.len());
        self.items.push(Item::new(key, update, None));
    }

    pub fn has(&self, key: &str) -> bool {
        self.places.contains_key(key)
    }

    pub fn into_items(self) -> Vec<Item> {
        self.items
    }
}

#[derive(Debug, PartialEq)]
pub struct Merged {
    pub item: Item,
    /// The item is new or not the same as the stored one.
    pub is_changed: bool,
}

/// Returns the whole conversation in its order.
pub fn merge(stored: Vec<Item>, told: Vec<Item>) -> Vec<Merged> {
    let named: HashSet<_> = told.iter().map(|item| item.key.clone()).collect();
    let mut twins = Twins::new(&stored, &named);
    let places: HashMap<_, _> = (0..)
        .zip(&stored)
        .map(|(place, item)| (item.key.clone(), place))
        .collect();
    let mut stored: Vec<_> = stored.into_iter().map(Slot::new).collect();
    let mut last_known = None;
    let mut unplaced = Vec::new();

    for item in told {
        if let Some(&place) = places.get(&item.key) {
            stored[place].tell_again(item);
            last_known = Some(place);
        } else if let Some(place) = twins.take(&item, last_known) {
            // The stored item stays as it is: it has the same content, and its ID is in use.
            last_known = Some(place);
        } else if let Some(known) = last_known {
            let place = known + count_forgotten(&stored[known + 1..], &item, &named);
            stored[place].after.push(item);
            last_known = Some(place);
            continue;
        } else {
            unplaced.push(item);
            continue;
        }
        // New items at the start of a replay stand before the first one that we know.
        if let Some(place) = last_known {
            stored[place].before.append(&mut unplaced);
        }
    }

    let new = |item| Merged {
        item,
        is_changed: true,
    };
    let mut merged = Vec::new();
    for Slot {
        before,
        item,
        after,
    } in stored
    {
        merged.extend(before.into_iter().map(new));
        merged.push(item);
        merged.extend(after.into_iter().map(new));
    }
    merged.extend(unplaced.into_iter().map(new));
    merged
}

/// An item without a time happened after the one before it. Nobody knows more about it.
pub fn date_new(merged: &mut [Merged], now: &str) {
    let mut last = Value::from(now);
    for Merged { item, is_changed } in merged {
        if item.time().is_some() {
            last = item.update["_meta"][TIME].clone();
        } else if *is_changed {
            item.begin_at(&last);
        }
    }
}

/// How many of the next stored items the agent does not name, although they are older than the new one.
fn count_forgotten(next: &[Slot], new: &Item, named: &HashSet<String>) -> usize {
    let is_older = |old: &Item| {
        old.time()
            .zip(new.time())
            .is_some_and(|(old, new)| old <= new)
    };
    next.iter()
        .map(|slot| &slot.item.item)
        .take_while(|old| !named.contains(&old.key) && is_older(old))
        .count()
}

/// A stored item with the new ones around it.
struct Slot {
    before: Vec<Item>,
    item: Merged,
    after: Vec<Item>,
}

impl Slot {
    fn new(item: Item) -> Self {
        Self {
            before: Vec::new(),
            item: Merged {
                item,
                is_changed: false,
            },
            after: Vec::new(),
        }
    }

    fn tell_again(&mut self, mut item: Item) {
        item.keep_meta(&self.item.item);
        if item != self.item.item {
            self.item = Merged {
                item,
                is_changed: true,
            };
        }
    }
}

/// Stored items that the agent does not name, by their content. The agent can tell one of them with another ID.
struct Twins {
    places: HashMap<Likeness, VecDeque<usize>>,
    times: Vec<Option<jiff::Timestamp>>,
}

impl Twins {
    fn new(stored: &[Item], named: &HashSet<String>) -> Self {
        let mut places: HashMap<_, VecDeque<_>> = HashMap::new();
        for (place, item) in stored.iter().enumerate() {
            if !named.contains(&item.key)
                && let Some(likeness) = item.likeness()
            {
                places.entry(likeness).or_default().push_back(place);
            }
        }
        Self {
            places,
            times: stored.iter().map(Item::time).collect(),
        }
    }

    /// Prefers a twin behind the last item, because both sides tell the conversation in its order.
    fn take(&mut self, item: &Item, last_known: Option<usize>) -> Option<usize> {
        let time = item.time();
        let places = self.places.get_mut(&item.likeness()?)?;
        let fits = |place: &usize| match (time, self.times[*place]) {
            (Some(time), Some(stored)) => time.duration_since(stored).abs() <= SAME_TIME,
            // Not every agent tells the times of its replay.
            _ => true,
        };
        let is_next = |place: &usize| last_known.is_none_or(|last| *place > last);
        let index = places
            .iter()
            .position(|place| is_next(place) && fits(place))
            .or_else(|| places.iter().position(fits))?;
        places.remove(index)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::history::item::key_of;

    fn message(id: &str, text: &str, time: &str) -> Value {
        json!({
            "sessionUpdate": "agent_message",
            "messageId": id,
            "content": [{ "type": "text", "text": text }],
            "_meta": { TIME: format!("2026-01-01T{time}Z") },
        })
    }

    fn items(updates: &[Value]) -> Vec<Item> {
        let mut replay = Replay::default();
        for update in updates {
            replay.take(key_of(update).unwrap(), update);
        }
        replay.into_items()
    }

    fn texts(merged: &[Merged]) -> Vec<(&str, &str, bool)> {
        merged
            .iter()
            .map(|Merged { item, is_changed }| {
                let text = item.update["content"][0]["text"].as_str().unwrap();
                let id = item.update["messageId"].as_str().unwrap();
                (id, text, *is_changed)
            })
            .collect()
    }

    #[test]
    fn forgotten_items_stay_and_new_ones_come_after_their_neighbor() {
        let stored = items(&[
            message("a1", "one", "10:00:00"),
            message("a2", "two", "10:01:00"),
            message("a3", "three", "10:02:00"),
        ]);
        let told = items(&[
            message("a1", "one", "10:00:00"),
            message("a3", "THREE", "10:02:00"),
            message("a4", "four", "10:03:00"),
        ]);
        assert_eq!(
            texts(&merge(stored, told)),
            [
                ("a1", "one", false),
                ("a2", "two", false),
                ("a3", "THREE", true),
                ("a4", "four", true)
            ]
        );
    }

    #[test]
    fn new_items_come_after_the_forgotten_ones_from_before_them() {
        let stored = items(&[
            message("a1", "one", "10:00:00"),
            message("a2", "two", "10:01:00"),
            message("a5", "five", "10:04:00"),
        ]);
        let told = items(&[
            message("a1", "one", "10:00:00"),
            message("a3", "three", "10:02:00"),
            message("a4", "four", "10:03:00"),
        ]);
        let merged = merge(stored, told);
        let ids: Vec<_> = texts(&merged).iter().map(|(id, ..)| *id).collect();
        assert_eq!(ids, ["a1", "a2", "a3", "a4", "a5"]);
    }

    #[test]
    fn older_items_come_before_the_first_known_one() {
        let stored = items(&[message("a3", "three", "10:02:00")]);
        let told = items(&[
            message("a1", "one", "10:00:00"),
            message("a2", "two", "10:01:00"),
            message("a3", "three", "10:02:00"),
        ]);
        let merged = merge(stored, told);
        let ids: Vec<_> = texts(&merged).iter().map(|(id, ..)| *id).collect();
        assert_eq!(ids, ["a1", "a2", "a3"]);
    }

    #[test]
    fn item_with_another_id_is_the_same_if_the_content_and_the_time_fit() {
        let stored = items(&[
            message("x1", "continue", "10:00:00"),
            message("x2", "continue", "11:00:00"),
        ]);
        let told = items(&[
            message("x-e2", "continue", "11:00:05"),
            message("x-e3", "continue", "12:00:00"),
        ]);
        assert_eq!(
            texts(&merge(stored, told)),
            [
                ("x1", "continue", false),
                ("x2", "continue", false),
                ("x-e3", "continue", true)
            ]
        );
    }

    #[test]
    fn item_without_a_time_is_a_known_one_or_gets_the_time_before_it() {
        let undated = |id: &str, text: &str| {
            let mut update = message(id, text, "10:00:00");
            update["_meta"] = json!({});
            update
        };
        let stored = items(&[
            message("a1", "one", "10:00:00"),
            message("a2", "two", "10:01:00"),
        ]);
        let told = items(&[
            message("a1", "one", "10:00:00"),
            undated("x2", "two"),
            undated("a3", "three"),
        ]);
        let mut merged = merge(stored, told);
        date_new(&mut merged, "2026-01-01T12:00:00Z");
        let last = &merged[2].item;
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[1].item.key, "messageId/a2");
        assert_eq!(last.update["_meta"][TIME], "2026-01-01T10:01:00Z");
    }

    #[test]
    fn first_opening_takes_everything() {
        let told = items(&[
            message("a1", "one", "10:00:00"),
            message("a2", "two", "10:01:00"),
        ]);
        assert_eq!(
            texts(&merge(Vec::new(), told)),
            [("a1", "one", true), ("a2", "two", true)]
        );
    }
}
