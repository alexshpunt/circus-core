//! One item of a conversation, such as a message or a call: all its updates as one.

use base64::{Engine, engine::general_purpose::STANDARD};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::convert::meta::{CUSTOM_TYPE, DURATION, FROM_EXTENSION, INPUT_CHUNK, TIME, WORK_LINE, WORK_PART, add_meta};

const ENDED: [&str; 3] = ["completed", "failed", "cancelled"];

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub key: String,
    /// One ACP v2 update that tells the whole item.
    pub update: Value,
}

/// What stays the same if an agent gives an item another ID in a replay. It is a hash, because the text can be long.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Likeness([u8; 32]);

/// What an item is for the blocks of work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Request,
    Reply,
    Step,
    /// Shows nothing of its own between the messages, such as a terminal of a call.
    Detail,
}

/// The item next to a cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Anchor {
    pub key: String,
    /// The cursor stands before the item, not after it.
    pub is_before: bool,
}

/// Where the updates of one item keep their ID, and what each of them does.
struct Shape {
    id_field: &'static str,
    /// The update that tells an item of this sort as a whole.
    whole: &'static str,
    change: Change,
}

enum Change {
    /// Sets the fields that it has.
    Fields,
    /// Adds a block to this field.
    Block(&'static str),
    /// Adds bytes to the output of a terminal.
    Output,
}

fn shape_of(update: &Value) -> Option<Shape> {
    use Change::{Block, Fields, Output};

    let (id_field, whole, change) = match update["sessionUpdate"].as_str()? {
        "user_message" => ("messageId", "user_message", Fields),
        "user_message_chunk" => ("messageId", "user_message", Block("content")),
        "agent_message" => ("messageId", "agent_message", Fields),
        "agent_message_chunk" => ("messageId", "agent_message", Block("content")),
        "agent_thought" => ("messageId", "agent_thought", Fields),
        "agent_thought_chunk" => ("messageId", "agent_thought", Block("content")),
        "tool_call_update" => ("toolCallId", "tool_call_update", Fields),
        "tool_call_content_chunk" => ("toolCallId", "tool_call_update", Block("content")),
        "terminal_update" => ("terminalId", "terminal_update", Fields),
        "terminal_output_chunk" => ("terminalId", "terminal_update", Output),
        "compaction_update" => ("compactionId", "compaction_update", Fields),
        "compaction_summary_chunk" => ("compactionId", "compaction_update", Block("summary")),
        // A place where the conversation can be forked. Its anchor names the item next to it.
        "cursor_update" => ("cursorId", "cursor_update", Fields),
        // The state, the usage and the settings are not a part of the conversation.
        _ => return None,
    };
    Some(Shape { id_field, whole, change })
}

/// The key of the item that the update belongs to. Only an update of the conversation has one.
pub fn key_of(update: &Value) -> Option<String> {
    let id_field = shape_of(update)?.id_field;
    Some(format!("{id_field}/{}", update[id_field].as_str()?))
}

pub fn is_cursor(key: &str) -> bool {
    key.starts_with("cursorId/")
}

/// The key of the tool call with this ID.
pub fn key_of_call(id: &str) -> String {
    format!("toolCallId/{id}")
}

impl Item {
    /// Begins with the first update of the item. `now` is the time of an update that does not tell its own.
    pub fn new(key: String, update: &Value, now: Option<&str>) -> Self {
        let shape = shape_of(update).expect("only an update of the conversation has a key");
        let mut item = Self {
            key,
            update: json!({
                "sessionUpdate": shape.whole,
                shape.id_field: update[shape.id_field],
            }),
        };
        item.apply(update, now);
        item
    }

    pub fn apply(&mut self, update: &Value, now: Option<&str>) {
        let shape = shape_of(update).expect("only an update of the conversation has a key");
        let had_ended = self.has_ended();
        match shape.change {
            Change::Fields => self.set_fields(update),
            Change::Block(field) => self.add_block(field, &update["content"]),
            Change::Output => self.add_output(&update["data"]),
        }
        self.take_meta(&update["_meta"]);
        // What comes after the end of a compaction does not move it behind the next messages.
        if !(had_ended && self.is_compaction()) {
            self.take_time(update["_meta"][TIME].as_str().or(now));
        }
    }

    /// Takes the fields of ours that the agent does not tell again.
    pub fn keep_meta(&mut self, old: &Self) {
        for (name, value) in old.update["_meta"].as_object().into_iter().flatten() {
            // A replay has only the times of the messages around a call.
            let is_better = name == DURATION;
            if is_better || name != INPUT_CHUNK && self.update["_meta"][name].is_null() {
                add_meta(&mut self.update, name, value);
            }
        }
    }

    /// Takes what only we know about the same item, which the agent tells again later than it happened.
    pub fn keep_known(&mut self, old: &Self) {
        for name in [TIME, WORK_LINE, WORK_PART] {
            add_meta(&mut self.update, name, &old.update["_meta"][name]);
        }
    }

    pub fn line(&self) -> Option<&str> {
        self.update["_meta"][WORK_LINE].as_str()
    }

    /// Returns the update that tells the interface only the line.
    pub fn set_line(&mut self, line: &str) -> Value {
        self.tell_meta(WORK_LINE, &line.into())
    }

    /// The line of the part of a long block that begins here, and the ID of the last step in it.
    pub fn part_line(&self) -> Option<(&str, &str)> {
        let part = &self.update["_meta"][WORK_PART];
        Some((part["line"].as_str()?, part["last"].as_str()?))
    }

    /// Returns the update that tells the interface only the line.
    pub fn set_part_line(&mut self, line: &str, last: &str) -> Value {
        self.tell_meta(WORK_PART, &json!({ "line": line, "last": last }))
    }

    fn tell_meta(&mut self, name: &str, value: &Value) -> Value {
        add_meta(&mut self.update, name, value);
        let id_field = self.id_field();
        json!({
            "sessionUpdate": self.update["sessionUpdate"],
            id_field: self.update[id_field],
            "_meta": { name: value },
        })
    }

    /// The ID that the agent gave.
    pub fn id(&self) -> &str {
        self.update[self.id_field()].as_str().expect("an item has an ID")
    }

    fn id_field(&self) -> &'static str {
        shape_of(&self.update).expect("an item has a shape").id_field
    }

    pub fn is_call(&self) -> bool {
        self.update["sessionUpdate"] == "tool_call_update"
    }

    pub fn is_compaction(&self) -> bool {
        self.update["sessionUpdate"] == "compaction_update"
    }

    pub fn has_ended(&self) -> bool {
        self.update["status"].as_str().is_some_and(|status| ENDED.contains(&status))
    }

    pub fn role(&self) -> Role {
        let update = &self.update;
        match update["sessionUpdate"].as_str() {
            Some("tool_call_update") => Role::Step,
            Some("user_message") => Role::Request,
            _ if self.text().trim().is_empty() => Role::Detail,
            Some("agent_thought") => Role::Step,
            // The screen shows a message of an extension between the steps.
            Some("agent_message") if update["_meta"][CUSTOM_TYPE].is_null() => Role::Reply,
            _ => Role::Detail,
        }
    }

    /// Only a cursor has one.
    pub fn anchor(&self) -> Option<Anchor> {
        let anchor = &self.update["anchor"];
        let (id_field, id) =
            ["messageId", "toolCallId", "compactionId"].iter().find_map(|name| Some((name, anchor[name].as_str()?)))?;
        Some(Anchor { key: format!("{id_field}/{id}"), is_before: anchor["position"] == "before" })
    }

    /// The cursor next to the item with this key. The agent can know the item by another ID.
    pub fn with_anchor(mut self, key: &str) -> Self {
        if let Some((id_field, id)) = key.split_once('/') {
            self.update["anchor"][id_field] = id.into();
        }
        self
    }

    /// The text of a message, or the output of a call.
    pub fn text(&self) -> String {
        let blocks = self.update["content"].as_array().into_iter().flatten();
        blocks.filter_map(|block| block["text"].as_str().or(block["content"]["text"].as_str())).collect()
    }

    /// The summary of a compaction.
    pub fn summary(&self) -> String {
        text_of(&self.update["summary"])
    }

    /// The keys of the terminals that show the output of a call.
    pub fn terminals(&self) -> Vec<String> {
        let blocks = self.update["content"].as_array().into_iter().flatten();
        blocks.filter_map(|block| Some(format!("terminalId/{}", block["terminalId"].as_str()?))).collect()
    }

    /// What a terminal shows.
    pub fn output(&self) -> String {
        String::from_utf8_lossy(&bytes_of(&self.update["output"]["data"])).into_owned()
    }

    /// Only a call has one.
    pub fn title(&self) -> Option<&str> {
        self.update["title"].as_str().filter(|_| self.is_call())
    }

    pub fn has_failed(&self) -> bool {
        self.update["status"] == "failed"
    }

    pub fn begin_at(&mut self, time: &Value) {
        add_meta(&mut self.update, TIME, time);
    }

    /// The screen names a picture of a tool and does not show it, and one chat can have tens of megabytes of them.
    pub fn empty_tool_pictures(&mut self) {
        if !self.is_call() {
            return;
        }
        let blocks = self.update["content"].as_array_mut().into_iter().flatten();
        for picture in blocks.filter_map(|block| block.get_mut("content")) {
            if picture["type"] == "image" {
                picture["data"] = "".into();
            }
        }
    }

    /// Empties each picture in the content, the arguments and the raw output of a call.
    pub fn drop_pictures(&mut self) {
        if self.is_call() {
            drop_pictures(&mut self.update);
        }
    }

    pub fn is_user_message(&self) -> bool {
        self.update["sessionUpdate"] == "user_message"
    }

    /// Whether an extension wrote this message in the name of the user.
    pub fn is_from_extension(&self) -> bool {
        self.update["_meta"][FROM_EXTENSION] == true
    }

    pub fn time(&self) -> Option<Timestamp> {
        self.update["_meta"][TIME].as_str()?.parse().ok()
    }

    pub fn end(&self) -> Option<Timestamp> {
        let duration = self.update["_meta"][DURATION].as_i64().unwrap_or(0);
        self.time()?.checked_add(SignedDuration::from_millis(duration)).ok()
    }

    /// Calls have the ID of the model, so they need no likeness.
    pub fn likeness(&self) -> Option<Likeness> {
        let update = &self.update;
        let text = match update["sessionUpdate"].as_str()? {
            "user_message" | "agent_message" | "agent_thought" => text_of(&update["content"]),
            "compaction_update" => text_of(&update["summary"]),
            "terminal_update" => format!("{}\n{}", update["command"], update["output"]["data"]),
            _ => return None,
        };
        let text = text.trim();
        (!text.is_empty()).then(|| {
            let kind = update["sessionUpdate"].to_string();
            Likeness(Sha256::new().chain_update(kind).chain_update(text).finalize().into())
        })
    }

    fn set_fields(&mut self, update: &Value) {
        for (name, value) in update.as_object().into_iter().flatten() {
            if !value.is_null() && !["sessionUpdate", "_meta"].contains(&name.as_str()) {
                self.update[name] = value.clone();
            }
        }
        // An agent takes a place back this way, such as after a compaction.
        if update.get("capabilities").is_some_and(Value::is_null) {
            self.update["capabilities"] = Value::Null;
        }
        // The whole arguments stand for the parts that came before them.
        if !update["rawInput"].is_null()
            && let Some(meta) = self.update["_meta"].as_object_mut()
        {
            meta.remove(INPUT_CHUNK);
        }
    }

    fn add_block(&mut self, field: &str, block: &Value) {
        if !self.update[field].is_array() {
            self.update[field] = json!([]);
        }
        let blocks = self.update[field].as_array_mut().expect("it is a list now");
        let is_text = |block: &Value| block["type"] == "text";
        match (blocks.last_mut(), block["text"].as_str()) {
            (Some(last), Some(text)) if is_text(last) && is_text(block) => {
                append(&mut last["text"], text);
            }
            _ => blocks.push(block.clone()),
        }
    }

    fn add_output(&mut self, data: &Value) {
        // Each part is complete Base64, so the parts cannot be joined as text.
        let mut bytes = bytes_of(&self.update["output"]["data"]);
        bytes.extend(bytes_of(data));
        self.update["output"] = json!({ "data": STANDARD.encode(bytes) });
    }

    fn take_meta(&mut self, meta: &Value) {
        for (name, value) in meta.as_object().into_iter().flatten() {
            match (name.as_str(), value.as_str()) {
                (TIME, _) => {}
                (INPUT_CHUNK, Some(part)) => {
                    let mut input = self.update["_meta"][INPUT_CHUNK].take();
                    append(&mut input, part);
                    add_meta(&mut self.update, INPUT_CHUNK, &input);
                }
                _ => add_meta(&mut self.update, name, value),
            }
        }
    }

    /// The time of the item is its start. The time of a compaction is its end, where the summary stands.
    fn take_time(&mut self, time: Option<&str>) {
        let Some(time) = time else { return };
        let ended = self.has_ended();
        let Some(start) = self.time() else {
            return add_meta(&mut self.update, TIME, &time.into());
        };
        if !ended {
            return;
        }
        if self.is_compaction() {
            add_meta(&mut self.update, TIME, &time.into());
        } else if self.update["_meta"][DURATION].is_null()
            && let Ok(end) = time.parse::<Timestamp>()
        {
            let duration = end.duration_since(start).as_millis().max(0) as u64;
            add_meta(&mut self.update, DURATION, &duration.into());
        }
    }
}

fn drop_pictures(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            if fields.get("type").is_some_and(|kind| kind == "image")
                && let Some(data) = fields.get_mut("data")
            {
                *data = "".into();
            }
            fields.values_mut().for_each(drop_pictures);
        }
        Value::Array(values) => values.iter_mut().for_each(drop_pictures),
        _ => {}
    }
}

fn append(text: &mut Value, part: &str) {
    match text {
        Value::String(text) => text.push_str(part),
        _ => *text = part.into(),
    }
}

fn bytes_of(data: &Value) -> Vec<u8> {
    let data = data.as_str().unwrap_or_default();
    STANDARD.decode(data).unwrap_or_default()
}

fn text_of(blocks: &Value) -> String {
    let blocks = blocks.as_array().into_iter().flatten();
    blocks
        .map(|block| match block["text"].as_str() {
            Some(text) => text.to_owned(),
            None => block.to_string(),
        })
        .collect()
}
