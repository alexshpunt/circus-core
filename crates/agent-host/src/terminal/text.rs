//! The conversation as plain text, made from the updates of a session.

use std::collections::HashMap;

use serde_json::Value;

const USER: &str = "❯ ";
const TOOL: &str = "• ";
const FAILED: &str = "✗ ";

/// Turns updates into complete lines.
#[derive(Default)]
pub struct Conversation {
    /// The message that arrives in parts, with its last line that is not complete.
    message: Option<Partial>,
    /// The titles of the calls that have no line yet.
    calls: HashMap<String, String>,
}

struct Partial {
    id: String,
    line: String,
}

impl Conversation {
    /// The lines that this update completes.
    pub fn read(&mut self, update: &Value) -> Vec<String> {
        let id = update["messageId"].as_str().unwrap_or_default();
        match update["sessionUpdate"].as_str().unwrap_or_default() {
            "user_message" => {
                let mut lines = self.end_message();
                lines.extend(marked(USER, &text_of(&update["content"])));
                lines
            }
            "user_message_chunk" => self.add(id, USER, &text_of(&update["content"])),
            "agent_message_chunk" => self.add(id, "", &text_of(&update["content"])),
            "agent_message" => {
                // The parts of this message are printed already.
                if self
                    .message
                    .as_ref()
                    .is_some_and(|message| message.id == id)
                {
                    return self.end_message();
                }
                let mut lines = self.end_message();
                lines.extend(
                    clean(&text_of(&update["content"]))
                        .lines()
                        .map(str::to_owned),
                );
                lines
            }
            "tool_call_update" | "tool_call" => self.read_call(update),
            "notice" => {
                let mut lines = self.end_message();
                let title = update["title"].as_str().unwrap_or_default();
                lines.extend(marked("! ", title));
                lines
            }
            "state_update" => self.end_message(),
            _ => Vec::new(),
        }
    }

    fn add(&mut self, id: &str, mark: &str, text: &str) -> Vec<String> {
        let mut lines = Vec::new();
        if self.message.as_ref().is_none_or(|message| message.id != id) {
            lines = self.end_message();
        }
        let message = self.message.get_or_insert_with(|| Partial {
            id: id.to_owned(),
            line: mark.to_owned(),
        });
        message.line.push_str(&clean(text));
        while let Some(end) = message.line.find('\n') {
            let rest = message.line.split_off(end + 1);
            message.line.pop();
            lines.push(std::mem::replace(&mut message.line, rest));
        }
        lines
    }

    fn end_message(&mut self) -> Vec<String> {
        let message = self.message.take();
        let line = message.map(|message| message.line);
        line.into_iter().filter(|line| !line.is_empty()).collect()
    }

    /// A call gets its line when it starts, because its title is complete only then.
    fn read_call(&mut self, update: &Value) -> Vec<String> {
        let id = update["toolCallId"].as_str().unwrap_or_default();
        if let Some(title) = update["title"].as_str() {
            self.calls.insert(id.to_owned(), title.to_owned());
        }
        let status = update["status"].as_str().unwrap_or("pending");
        if status == "pending" {
            return Vec::new();
        }
        let mut lines = Vec::new();
        if let Some(title) = self.calls.remove(id) {
            lines = self.end_message();
            lines.extend(marked(TOOL, &title));
        }
        if status == "failed" {
            lines.push(format!("{FAILED}failed"));
        }
        lines
    }
}

/// The text of one block or of a list of blocks.
pub fn text_of(content: &Value) -> String {
    let blocks = match content {
        Value::Array(blocks) => blocks.as_slice(),
        block => std::slice::from_ref(block),
    };
    let texts = blocks.iter().map(|block| match block["type"].as_str() {
        Some("text") => block["text"].as_str().unwrap_or_default().to_owned(),
        Some("image") => "[image]".to_owned(),
        _ => String::new(),
    });
    texts.collect()
}

fn marked(mark: &str, text: &str) -> Vec<String> {
    let indent = " ".repeat(mark.chars().count());
    let text = clean(text);
    let lines = text.lines().enumerate();
    lines
        .map(|(number, line)| format!("{}{line}", if number == 0 { mark } else { &indent }))
        .collect()
}

/// A model can write sequences that change the terminal.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_control() || "\n\t".contains(*character))
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn chunk(id: &str, text: &str) -> Value {
        json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": id,
            "content": { "type": "text", "text": text },
        })
    }

    #[test]
    fn a_turn_reads_as_text() {
        let call = |fields: Value| {
            let mut update = json!({ "sessionUpdate": "tool_call_update", "toolCallId": "c" });
            update
                .as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            update
        };
        let mut conversation = Conversation::default();
        let lines: Vec<_> = [
            json!({
                "sessionUpdate": "user_message",
                "messageId": "u",
                "content": [{ "type": "text", "text": "Look\nhere" }],
            }),
            chunk("a", "I lo"),
            chunk("a", "ok.\nAnd\u{1b}[2J "),
            chunk("a", "read"),
            call(json!({ "title": "read", "status": "pending" })),
            call(json!({ "title": "read notes.md", "status": "pending" })),
            call(json!({ "status": "in_progress" })),
            call(json!({ "status": "completed" })),
            chunk("b", "Done"),
            json!({ "sessionUpdate": "state_update", "state": "idle" }),
        ]
        .iter()
        .flat_map(|update| conversation.read(update))
        .collect();
        assert_eq!(
            lines,
            [
                "❯ Look",
                "  here",
                "I look.",
                "And[2J read",
                "• read notes.md",
                "Done"
            ]
        );
    }

    #[test]
    fn a_streamed_message_is_not_printed_again() {
        let mut conversation = Conversation::default();
        conversation.read(&chunk("a", "One\n"));
        let whole = json!({
            "sessionUpdate": "agent_message",
            "messageId": "a",
            "content": [{ "type": "text", "text": "One\nTwo" }],
        });
        assert_eq!(conversation.read(&whole), [""; 0]);
    }
}
