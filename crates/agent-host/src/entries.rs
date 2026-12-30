//! The stored entries of a Pi session. Pi tells all of them in one answer, and a long chat has hundreds of megabytes.
//! So the host never has more than one of them as a value, except in a short answer.

use std::{borrow::Cow, io, ops::Range};

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::Value;

use crate::{json_line, spool::Spool};

pub enum Entries {
    /// From an answer that is short.
    Here(Vec<Value>),
    Spooled(Spooled),
}

/// The JSON texts of the entries, and where each one is.
pub struct Spooled {
    spool: Spool,
    places: Vec<Range<u64>>,
    last_id: Option<String>,
}

/// What shows the place of an entry in the session, without its content.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outline {
    pub id: Option<String>,
    pub parent: Option<String>,
    pub is_user_message: bool,
    /// Data of an extension.
    pub is_custom: bool,
}

impl Outline {
    pub fn of(entry: &Value) -> Self {
        let text = |value: &Value| value.as_str().map(str::to_owned);
        Self {
            id: text(&entry["id"]),
            parent: text(&entry["parentId"]),
            is_user_message: entry["message"]["role"] == "user",
            is_custom: entry["type"] == "custom",
        }
    }

    /// Reads no more of the entry than it needs.
    fn parse(entry: &str) -> serde_json::Result<Self> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Entry {
            id: Option<String>,
            parent_id: Option<String>,
            r#type: Option<String>,
            message: Option<Message>,
        }
        #[derive(Deserialize)]
        struct Message {
            role: Option<String>,
        }
        let Ok(Entry { id, parent_id, r#type, message }) = json_line::parse_as(entry) else {
            // An extension can write an entry with other sorts of values.
            return Ok(Self::of(&json_line::parse(entry)?));
        };
        let role = message.and_then(|message| message.role);
        Ok(Self {
            id,
            parent: parent_id,
            is_user_message: role.as_deref() == Some("user"),
            is_custom: r#type.as_deref() == Some("custom"),
        })
    }
}

impl Spooled {
    /// `places` are the entries in the spool. Waits for the disk.
    pub fn new(spool: Spool, places: Vec<Range<u64>>) -> Result<Self> {
        let mut spooled = Self { spool, places, last_id: None };
        if let Some(last) = spooled.places.last() {
            spooled.last_id = Outline::parse(&spooled.text(last)?)?.id;
        }
        Ok(spooled)
    }

    pub fn bytes_in_memory(&self) -> usize {
        self.spool.bytes_in_memory()
    }

    fn text(&self, place: &Range<u64>) -> Result<String> {
        let read = || String::from_utf8(self.spool.read(place.clone())?).map_err(io::Error::other);
        read().context("read a stored entry of Pi")
    }
}

/// Everything except [`Self::len`] and [`Self::last_id`] waits for the disk.
impl Entries {
    pub fn len(&self) -> usize {
        match self {
            Self::Here(entries) => entries.len(),
            Self::Spooled(spooled) => spooled.places.len(),
        }
    }

    pub fn last_id(&self) -> Option<&str> {
        match self {
            Self::Here(entries) => last_id(entries),
            Self::Spooled(spooled) => spooled.last_id.as_deref(),
        }
    }

    pub fn get(&self, index: usize) -> Result<Cow<'_, Value>> {
        match self {
            Self::Here(entries) => Ok(Cow::Borrowed(&entries[index])),
            Self::Spooled(spooled) => Ok(Cow::Owned(json_line::parse(&spooled.text(&spooled.places[index])?)?)),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = Result<Cow<'_, Value>>> {
        (0..self.len()).map(|index| self.get(index))
    }

    pub fn outlines(&self) -> Result<Vec<Outline>> {
        match self {
            Self::Here(entries) => Ok(entries.iter().map(Outline::of).collect()),
            Self::Spooled(spooled) => {
                spooled.places.iter().map(|place| Ok(Outline::parse(&spooled.text(place)?)?)).collect()
            }
        }
    }
}

pub fn last_id(entries: &[Value]) -> Option<&str> {
    entries.last()?["id"].as_str()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn outline_from_the_text_is_the_one_from_the_value() {
        let entries = [
            json!({ "type": "message", "id": "b", "parentId": "a", "message": { "role": "user", "content": "Hi" } }),
            json!({ "type": "message", "id": "c", "parentId": null, "message": { "role": "assistant" } }),
            json!({ "type": "custom", "id": "d", "customType": "note", "message": "Hi" }),
            json!({ "type": "label", "id": 5 }),
            json!("text"),
        ];
        for entry in entries {
            assert_eq!(Outline::parse(&entry.to_string()).unwrap(), Outline::of(&entry), "{entry}");
        }
        let half = r#"{"id":"e","message":{"role":"user","content":"\ud83c"}}"#;
        let expected = Outline { id: Some("e".to_owned()), is_user_message: true, ..Outline::default() };
        assert_eq!(Outline::parse(half).unwrap(), expected);
    }
}
