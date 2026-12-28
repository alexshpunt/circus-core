//! Messages of Pi as ACP v2 content, and their IDs.

use std::collections::HashMap;

use serde_json::{Value, json};

use super::voice::{self, Recordings};
use crate::convert::text_block;

/// Gives a message the same ID live and in a replay: Pi stores the time of a message, but no ID in its events.
#[derive(Default)]
pub struct MessageIds {
    /// How many times each ID was given.
    given: HashMap<String, usize>,
}

#[derive(Clone, Copy)]
pub enum MessageKind {
    User,
    Assistant,
    /// From an extension.
    Custom,
}

impl MessageIds {
    /// The ID of the next message. Call it once per message, in their order.
    pub fn next(&mut self, kind: MessageKind, message: &Value) -> String {
        let prefix = match kind {
            MessageKind::User => 'u',
            MessageKind::Assistant => 'a',
            MessageKind::Custom => 'x',
        };
        self.unique(format!("{prefix}{}", message["timestamp"]))
    }

    /// Numbers an ID that was already given.
    pub fn unique(&mut self, id: String) -> String {
        let count = self.given.entry(id.clone()).or_default();
        *count += 1;
        if *count == 1 { id } else { format!("{id}.{count}") }
    }
}

/// Pi writes the content as a text or as blocks. Its text and image blocks have the form of ACP.
pub fn to_blocks(content: &Value) -> Vec<Value> {
    match content {
        Value::String(text) => vec![text_block(text)],
        Value::Array(blocks) => blocks.iter().filter_map(to_block).collect(),
        _ => Vec::new(),
    }
}

fn to_block(block: &Value) -> Option<Value> {
    match block["type"].as_str()? {
        "text" => Some(text_block(block["text"].as_str()?)),
        "image" => Some(json!({ "type": "image", "data": block["data"], "mimeType": block["mimeType"] })),
        _ => None,
    }
}

/// The plain text of a message, as Pi compares it with its queue.
pub fn plain_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks.iter().filter_map(|block| block["text"].as_str()).collect(),
        _ => String::new(),
    }
}

/// The content of a message of the user, which can name recordings.
pub fn to_user_blocks(content: &Value) -> Vec<Value> {
    let with_recordings = |block: Value| match block["text"].as_str() {
        Some(text) => voice::to_blocks(text),
        None => vec![block],
    };
    to_blocks(content).into_iter().flat_map(with_recordings).collect()
}

/// A prompt of the interface as the `message` and the `images` of a Pi command. Without `recordings` no extension in
/// this Pi takes voice messages.
pub fn from_prompt(blocks: &[Value], recordings: Option<&Recordings>) -> Result<(String, Vec<Value>), String> {
    let mut texts = Vec::new();
    let mut images = Vec::new();
    for block in blocks {
        match block["type"].as_str().unwrap_or_default() {
            "text" => texts.push(block["text"].as_str().unwrap_or_default().to_owned()),
            "resource_link" => {
                let uri = block["uri"].as_str().unwrap_or_default();
                texts.push(uri.strip_prefix("file://").unwrap_or(uri).to_owned());
            }
            "image" => images.push(to_block(block).expect("the block is an image")),
            "audio" => {
                let recordings =
                    recordings.ok_or("Pi does not take voice messages with this model and its extensions")?;
                texts.push(recordings.keep(block)?);
            }
            other => return Err(format!("Pi does not take content of the type {other}")),
        }
    }
    Ok((texts.join("\n"), images))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_of_the_same_millisecond_get_different_ids() {
        let mut ids = MessageIds::default();
        let message = json!({ "timestamp": 5 });
        assert_eq!(ids.next(MessageKind::User, &message), "u5");
        assert_eq!(ids.next(MessageKind::User, &message), "u5.2");
        assert_eq!(ids.next(MessageKind::Assistant, &message), "a5");
    }

    #[test]
    fn prompt_keeps_text_links_and_images() {
        let image = json!({ "type": "image", "data": "AA==", "mimeType": "image/png" });
        let link = json!({ "type": "resource_link", "name": "a", "uri": "file:///tmp/a.txt" });
        let (text, images) = from_prompt(&[text_block("Look at"), link, image.clone()], None).unwrap();
        assert_eq!(text, "Look at\n/tmp/a.txt");
        assert_eq!(images, [image]);
    }
}
