//! What an agent told of a conversation. The items of a long one have hundreds of megabytes, so only what gives them
//! their places stays in memory, and the items themselves wait in a [`Spool`].

use std::{
    collections::{BTreeMap, HashMap, btree_map::Entry},
    mem,
    ops::Range,
    path::PathBuf,
};

use anyhow::{Context, Result};
use jiff::Timestamp;
use serde_json::Value;

use super::{
    item::{Anchor, Item, Likeness},
    merge::{Place, merge, tell_again},
    rewind::removed,
};
use crate::{
    convert::meta::TIME,
    json_line,
    spool::{MEMORY_BYTES, Spool},
};

/// What gives an item its place in a conversation.
#[derive(Debug)]
pub struct Outline {
    pub key: String,
    pub time: Option<Timestamp>,
    /// Its time as the agent wrote it. Only with `time`.
    pub time_text: Value,
    pub likeness: Option<Likeness>,
    pub anchor: Option<Anchor>,
    pub is_user_message: bool,
    /// A call without a result.
    pub is_open_call: bool,
}

impl Outline {
    pub fn of(item: &Item) -> Self {
        let time = item.time();
        Self {
            key: item.key.clone(),
            time,
            time_text: time.map_or(Value::Null, |_| item.update["_meta"][TIME].clone()),
            likeness: item.likeness(),
            anchor: item.anchor(),
            is_user_message: item.is_user_message(),
            is_open_call: item.is_call() && !item.has_ended(),
        }
    }
}

/// The items of a conversation in their order.
pub struct Told {
    outlines: Vec<Outline>,
    /// Where the spool has each item.
    places: Vec<Range<u64>>,
    spool: Spool,
}

impl Told {
    /// `folder` is for the file of a long conversation.
    pub fn new(folder: PathBuf) -> Self {
        Self { outlines: Vec::new(), places: Vec::new(), spool: Spool::new(folder) }
    }

    pub fn outlines(&self) -> &[Outline] {
        &self.outlines
    }

    pub fn read(&self, index: usize) -> Result<Item> {
        let key = self.outlines[index].key.clone();
        let read = || Ok::<_, anyhow::Error>(serde_json::from_slice(&self.spool.read(self.places[index].clone())?)?);
        let update = read().with_context(|| format!("read {key} again"))?;
        Ok(Item { key, update })
    }

    pub fn iter(&self) -> impl Iterator<Item = Result<Item>> {
        (0..self.outlines.len()).map(|index| self.read(index))
    }

    pub fn push(&mut self, item: &Item) {
        let place = self.write(item);
        self.outlines.push(Outline::of(item));
        self.places.push(place);
    }

    fn replace(&mut self, index: usize, item: &Item) {
        self.places[index] = self.write(item);
        self.outlines[index] = Outline::of(item);
    }

    fn write(&mut self, item: &Item) -> Range<u64> {
        let place = self.spool.add(item.update.to_string().as_bytes());
        self.spool.settle();
        place
    }

    /// Joins the conversation with what happened after the agent stored it.
    pub fn merge(mut self, events: &Self) -> Result<Self> {
        let order = merge(&self.outlines, &events.outlines);
        let mut old: Vec<_> =
            mem::take(&mut self.outlines).into_iter().zip(mem::take(&mut self.places)).map(Some).collect();
        for place in order {
            let index = self.outlines.len();
            if let Some(stored) = place.stored {
                let (outline, bytes) = old[stored].take().expect("each item has one place");
                self.outlines.push(outline);
                self.places.push(bytes);
            }
            match (place.stored, place.told) {
                (None, Some(told)) => self.push(&events.read(told)?),
                (Some(_), Some(told)) => {
                    if let Some(item) = tell_again(events.read(told)?, &self.read(index)?) {
                        self.replace(index, &item);
                    }
                }
                (_, None) => {}
            }
        }
        Ok(self)
    }

    /// Adds the items of another one at the end.
    pub fn append(&mut self, other: &Self) -> Result<()> {
        other.iter().try_for_each(|item| {
            self.push(&item?);
            Ok(())
        })
    }
}

/// The items of a replay that is on its way, in the order in which they begin.
pub struct Replay {
    folder: PathBuf,
    told: Told,
    indexes: HashMap<String, usize>,
    /// The items that changed last, by their index. `told` has them as they were before.
    open: BTreeMap<usize, Item>,
    /// About how many bytes the open items have.
    open_bytes: usize,
}

impl Replay {
    pub fn new(folder: PathBuf) -> Self {
        Self { told: Told::new(folder.clone()), folder, indexes: HashMap::new(), open: BTreeMap::new(), open_bytes: 0 }
    }

    pub fn take(&mut self, key: String, update: &Value) -> Result<()> {
        let index = match self.indexes.get(&key) {
            Some(&index) => {
                let item = match self.open.entry(index) {
                    Entry::Occupied(open) => open.into_mut(),
                    Entry::Vacant(closed) => {
                        let item = self.told.read(index)?;
                        self.open_bytes += json_line::size(&item.update);
                        closed.insert(item)
                    }
                };
                item.apply(update, None);
                index
            }
            None => {
                let index = self.told.outlines.len();
                let item = Item::new(key.clone(), update, None);
                self.told.outlines.push(Outline::of(&item));
                self.told.places.push(0..0);
                self.open.insert(index, item);
                self.indexes.insert(key, index);
                index
            }
        };
        self.open_bytes += json_line::size(update);
        if self.open_bytes >= MEMORY_BYTES {
            // More parts of the last item can follow.
            let last = self.open.remove(&index);
            self.close_items();
            self.open.extend(last.map(|item| (index, item)));
        }
        Ok(())
    }

    fn close_items(&mut self) {
        for (index, item) in mem::take(&mut self.open) {
            self.told.replace(index, &item);
        }
        self.open_bytes = 0;
    }

    pub fn has(&self, key: &str) -> bool {
        self.indexes.contains_key(key)
    }

    /// Returns whether the cursor is here.
    pub fn rewind(&mut self, cursor: &str) -> bool {
        self.close_items();
        let Some(removed) = removed(&self.told.outlines, cursor) else {
            return false;
        };
        let Told { outlines, places, .. } = &mut self.told;
        let left = mem::take(outlines).into_iter().zip(mem::take(places));
        (*outlines, *places) = left.filter(|(outline, _)| !removed.contains(&outline.key)).unzip();
        self.indexes = outlines.iter().enumerate().map(|(index, outline)| (outline.key.clone(), index)).collect();
        true
    }

    pub fn clear(&mut self) {
        *self = Self::new(mem::take(&mut self.folder));
    }

    pub fn finish(mut self) -> Told {
        self.close_items();
        self.told
    }
}

#[cfg(test)]
mod tests {
    use std::env::temp_dir;

    use serde_json::json;

    use super::*;
    use crate::history::item::key_of;

    fn part(id: usize, text: &str) -> Value {
        let content = json!({ "type": "text", "text": text });
        json!({ "sessionUpdate": "agent_message_chunk", "messageId": id.to_string(), "content": content })
    }

    #[test]
    fn long_replay_is_not_in_memory_and_has_each_item_whole() {
        const ITEMS: usize = 40;
        let long = "x".repeat(MEMORY_BYTES / 10);
        let mut replay = Replay::new(temp_dir());
        // The second part of each item comes when the first one is in the file.
        for word in ["one", "two"] {
            for id in 0..ITEMS {
                let update = part(id, &format!("{word} {id} {long}"));
                replay.take(key_of(&update).unwrap(), &update).unwrap();
            }
            assert!(replay.open.len() < ITEMS / 2);
        }
        let told = replay.finish();
        assert!(told.spool.bytes_in_memory() < MEMORY_BYTES);
        assert_eq!(told.outlines().len(), ITEMS);
        for (id, item) in told.iter().enumerate() {
            assert!(item.unwrap().text() == format!("one {id} {long}two {id} {long}"));
        }
    }

    #[test]
    fn rewound_replay_goes_on_after_the_cursor() {
        let mut replay = Replay::new(temp_dir());
        let cursor = |id: usize| {
            let anchor = json!({ "type": "agent_message", "messageId": id.to_string(), "position": "before" });
            json!({ "sessionUpdate": "cursor_update", "cursorId": format!("c{id}"), "anchor": anchor })
        };
        let mut take = |replay: &mut Replay, update: Value| replay.take(key_of(&update).unwrap(), &update).unwrap();
        for id in 1..4 {
            take(&mut replay, part(id, "old"));
            take(&mut replay, cursor(id));
        }
        assert!(!replay.rewind("gone"));
        assert!(replay.rewind("c2"));
        take(&mut replay, part(3, "new"));
        take(&mut replay, part(1, "er"));
        let items: Vec<_> = replay.finish().iter().map(Result::unwrap).collect();
        let told: Vec<_> = items.iter().map(|item| (item.key.as_str(), item.text())).collect();
        let expected = [("messageId/1", "older"), ("cursorId/c1", ""), ("messageId/3", "new")];
        assert_eq!(told, expected.map(|(key, text)| (key, text.to_owned())));
    }
}
