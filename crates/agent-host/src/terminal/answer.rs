//! The last answer of the agent, for the one who follows it.

use serde_json::Value;

use super::text::text_of;

/// Longer answers are for the history of the session.
const LENGTH: usize = 20_000;

/// The last message of the agent since the last message of the user.
#[derive(Default)]
pub struct Answer {
    id: String,
    text: String,
    /// What comes after this is a new message, also under the same ID.
    is_over: bool,
}

impl Answer {
    pub fn read(&mut self, update: &Value) {
        match update["sessionUpdate"].as_str().unwrap_or_default() {
            "agent_message_chunk" => {
                let id = update["messageId"].as_str().unwrap_or_default();
                if self.is_over || self.id != id {
                    *self = Self { id: id.to_owned(), ..Self::default() };
                }
                self.text.push_str(&text_of(&update["content"]));
            }
            "agent_message" => {
                let text = text_of(&update["content"]);
                if !text.is_empty() {
                    let id = update["messageId"].as_str().unwrap_or_default().to_owned();
                    *self = Self { id, text, is_over: false };
                }
            }
            "user_message" | "user_message_chunk" => *self = Self::default(),
            "tool_call" | "tool_call_update" => self.is_over = true,
            _ => {}
        }
    }

    pub fn text(&self) -> String {
        let text = self.text.trim();
        match text.char_indices().nth(LENGTH) {
            Some((end, _)) => format!("{}\n[cut]", &text[..end]),
            None => text.to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn message(kind: &str, id: &str, text: &str) -> Value {
        json!({ "sessionUpdate": kind, "messageId": id, "content": { "type": "text", "text": text } })
    }

    #[test]
    fn answer_is_the_last_message_of_the_turn() {
        let mut answer = Answer::default();
        answer.read(&message("agent_message_chunk", "a", "I look"));
        answer.read(&message("agent_message_chunk", "a", " here."));
        assert_eq!(answer.text(), "I look here.");

        // The first version of ACP has no IDs, so only the call divides the messages.
        answer.read(&json!({ "sessionUpdate": "tool_call", "toolCallId": "c" }));
        assert_eq!(answer.text(), "I look here.", "a call at the end of the turn hides no answer");
        answer.read(&message("agent_message_chunk", "a", "Which "));
        answer.read(&message("agent_message_chunk", "a", "branch?\n"));
        assert_eq!(answer.text(), "Which branch?");

        answer.read(&message("agent_message", "a", "Which branch, main?"));
        assert_eq!(answer.text(), "Which branch, main?");
        answer.read(&message("user_message", "u", "main"));
        assert_eq!(answer.text(), "", "the next turn has no answer yet");

        answer.read(&message("agent_message", "b", &"я".repeat(LENGTH + 1)));
        assert!(answer.text().ends_with("я\n[cut]"), "a cut is not silent");
    }
}
