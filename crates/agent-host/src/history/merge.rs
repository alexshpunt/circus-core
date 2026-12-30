//! Joins what an agent tells again with what we have. The agent wins where both know an item,
//! and an item that the agent forgot stays.

use std::collections::{HashMap, HashSet, VecDeque};

use jiff::SignedDuration;

use super::{
    item::{Item, Likeness},
    told::Outline,
};

/// A stored entry gets its time after the event about it, some moments at most.
const SAME_TIME: SignedDuration = SignedDuration::from_mins(2);

/// One item of the joined conversation: its indexes on both sides. At least one of them is there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub stored: Option<usize>,
    /// Without it, the stored item stays as it is.
    pub told: Option<usize>,
    /// The agent told the stored item with another ID.
    pub twin: Option<usize>,
}

/// Returns the whole conversation in its order.
pub fn merge(stored: &[Outline], told: &[Outline]) -> Vec<Place> {
    let named: HashSet<_> = told.iter().map(|item| item.key.as_str()).collect();
    let mut twins = Twins::new(stored, &named);
    let places: HashMap<_, _> = (0..).zip(stored).map(|(place, item)| (item.key.as_str(), place)).collect();
    let mut slots: Vec<_> = stored.iter().map(|_| Slot::default()).collect();
    let mut last_known = None;
    let mut unplaced = Vec::new();

    for (index, item) in told.iter().enumerate() {
        if let Some(&place) = places.get(item.key.as_str()) {
            slots[place].told = Some(index);
            last_known = Some(place);
        } else if let Some(place) = twins.take(item, last_known) {
            // The stored item stays as it is: it has the same content, and its ID is in use.
            slots[place].twin = Some(index);
            last_known = Some(place);
        } else if let Some(known) = last_known {
            let place = known + count_forgotten(&stored[known + 1..], item, &named);
            slots[place].after.push(index);
            last_known = Some(place);
            continue;
        } else {
            unplaced.push(index);
            continue;
        }
        // New items at the start of a replay stand before the first one that we know.
        if let Some(place) = last_known {
            slots[place].before.append(&mut unplaced);
        }
    }

    let new = |index| Place { stored: None, told: Some(index), twin: None };
    let mut merged = Vec::new();
    for (index, Slot { before, told, twin, after }) in slots.into_iter().enumerate() {
        merged.extend(before.into_iter().map(new));
        merged.push(Place { stored: Some(index), told, twin });
        merged.extend(after.into_iter().map(new));
    }
    merged.extend(unplaced.into_iter().map(new));
    merged
}

/// Returns the item as the agent tells it now, with what only we know. Nothing if it is the same as the old one.
pub fn tell_again(mut item: Item, old: &Item) -> Option<Item> {
    item.keep_meta(old);
    (item != *old).then_some(item)
}

/// How many of the next stored items the agent does not name, although they are older than the new one.
fn count_forgotten(next: &[Outline], new: &Outline, named: &HashSet<&str>) -> usize {
    let is_older = |old: &Outline| old.time.zip(new.time).is_some_and(|(old, new)| old <= new);
    next.iter().take_while(|old| !named.contains(old.key.as_str()) && is_older(old)).count()
}

/// What the agent told about a stored item, and the new items around it.
#[derive(Default)]
struct Slot {
    before: Vec<usize>,
    told: Option<usize>,
    twin: Option<usize>,
    after: Vec<usize>,
}

/// Stored items that the agent does not name, by their content. The agent can tell one of them with another ID.
struct Twins<'a> {
    stored: &'a [Outline],
    places: HashMap<&'a Likeness, VecDeque<usize>>,
}

impl<'a> Twins<'a> {
    fn new(stored: &'a [Outline], named: &HashSet<&str>) -> Self {
        let mut places: HashMap<_, VecDeque<_>> = HashMap::new();
        for (place, item) in stored.iter().enumerate() {
            if !named.contains(item.key.as_str())
                && let Some(likeness) = &item.likeness
            {
                places.entry(likeness).or_default().push_back(place);
            }
        }
        Self { stored, places }
    }

    /// Prefers a twin behind the last item, because both sides tell the conversation in its order.
    fn take(&mut self, item: &Outline, last_known: Option<usize>) -> Option<usize> {
        let places = self.places.get_mut(item.likeness.as_ref()?)?;
        let fits = |place: &usize| match (item.time, self.stored[*place].time) {
            (Some(time), Some(stored)) => time.duration_since(stored).abs() <= SAME_TIME,
            // Not every agent tells the times of its replay.
            _ => true,
        };
        let is_next = |place: &usize| last_known.is_none_or(|last| *place > last);
        let index =
            places.iter().position(|place| is_next(place) && fits(place)).or_else(|| places.iter().position(fits))?;
        places.remove(index)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::{convert::meta::TIME, history::item::key_of};

    fn message(id: &str, text: &str, time: &str) -> Value {
        json!({
            "sessionUpdate": "agent_message",
            "messageId": id,
            "content": [{ "type": "text", "text": text }],
            "_meta": { TIME: format!("2026-01-01T{time}Z") },
        })
    }

    /// Returns the ID and the text of each item, and whether it is new or not the same as the stored one.
    fn merged(stored: &[Value], told: &[Value]) -> Vec<(String, String, bool)> {
        let items = |updates: &[Value]| -> Vec<_> {
            updates.iter().map(|update| Item::new(key_of(update).unwrap(), update, None)).collect()
        };
        let (stored, told) = (items(stored), items(told));
        let outlines = |items: &[Item]| -> Vec<_> { items.iter().map(Outline::of).collect() };
        let places = merge(&outlines(&stored), &outlines(&told)).into_iter();
        let of = |item: &Item, is_changed| (item.id().to_owned(), item.text(), is_changed);
        places
            .map(|place| {
                match (place.stored.map(|index| &stored[index]), place.told.map(|index| told[index].clone())) {
                    (Some(old), Some(item)) => tell_again(item, old).map_or(of(old, false), |item| of(&item, true)),
                    (old, item) => old.map_or_else(|| of(&item.unwrap(), true), |old| of(old, false)),
                }
            })
            .collect()
    }

    fn expected<const N: usize>(items: [(&str, &str, bool); N]) -> Vec<(String, String, bool)> {
        items.map(|(id, text, is_changed)| (id.to_owned(), text.to_owned(), is_changed)).into()
    }

    #[test]
    fn forgotten_items_stay_and_new_ones_come_after_their_neighbor() {
        let stored =
            [message("a1", "one", "10:00:00"), message("a2", "two", "10:01:00"), message("a3", "three", "10:02:00")];
        let told =
            [message("a1", "one", "10:00:00"), message("a3", "THREE", "10:02:00"), message("a4", "four", "10:03:00")];
        assert_eq!(
            merged(&stored, &told),
            expected([("a1", "one", false), ("a2", "two", false), ("a3", "THREE", true), ("a4", "four", true)])
        );
    }

    #[test]
    fn new_items_come_after_the_forgotten_ones_from_before_them() {
        let stored =
            [message("a1", "one", "10:00:00"), message("a2", "two", "10:01:00"), message("a5", "five", "10:04:00")];
        let told =
            [message("a1", "one", "10:00:00"), message("a3", "three", "10:02:00"), message("a4", "four", "10:03:00")];
        let ids: Vec<_> = merged(&stored, &told).into_iter().map(|(id, ..)| id).collect();
        assert_eq!(ids, ["a1", "a2", "a3", "a4", "a5"]);
    }

    #[test]
    fn older_items_come_before_the_first_known_one() {
        let stored = [message("a3", "three", "10:02:00")];
        let told =
            [message("a1", "one", "10:00:00"), message("a2", "two", "10:01:00"), message("a3", "three", "10:02:00")];
        let ids: Vec<_> = merged(&stored, &told).into_iter().map(|(id, ..)| id).collect();
        assert_eq!(ids, ["a1", "a2", "a3"]);
    }

    #[test]
    fn item_with_another_id_is_the_same_if_the_content_and_the_time_fit() {
        let stored = [message("x1", "continue", "10:00:00"), message("x2", "continue", "11:00:00")];
        let told = [message("x-e2", "continue", "11:00:05"), message("x-e3", "continue", "12:00:00")];
        assert_eq!(
            merged(&stored, &told),
            expected([("x1", "continue", false), ("x2", "continue", false), ("x-e3", "continue", true)])
        );
    }

    #[test]
    fn first_opening_takes_everything() {
        let told = [message("a1", "one", "10:00:00"), message("a2", "two", "10:01:00")];
        assert_eq!(merged(&[], &told), expected([("a1", "one", true), ("a2", "two", true)]));
    }
}
