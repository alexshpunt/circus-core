//! Text of Circus for the model in a message of the user. It stands at the end of the message, and no window shows it.

use std::mem;

use serde_json::{Value, json};

const CLOSE: &str = "</hc>";
const ALL: [Aside; 2] = [MEMORY, ROUTINES];

pub const MEMORY: Aside = Aside {
    from: "Memory",
    about: "These records of the memory can help with this message. Read one with `hc memory show ID`.",
};
pub const ROUTINES: Aside = Aside {
    from: "Routines",
    about: "Your routines had these results since the last message. Your user sees them in this chat already.",
};

pub struct Aside {
    from: &'static str,
    /// Tells the model what the text is. With it, a text of the user does not look like an aside.
    about: &'static str,
}

impl Aside {
    fn start(&self) -> String {
        format!("<hc from=\"{}\">{}", self.from, self.about)
    }

    /// The message must be one for [prompt_of].
    pub fn add(&self, message: &mut Value, text: &str) {
        let text = format!("\n\n{}\n\n{text}{CLOSE}", self.start());
        if let Some(prompt) = message["params"]["prompt"].as_array_mut() {
            prompt.push(json!({ "type": "text", "text": text }));
        }
    }
}

/// The blocks of a message that can have an aside. A command takes no other text.
pub fn prompt_of(message: &Value) -> Option<&Vec<Value>> {
    let prompt = message["params"]["prompt"].as_array().filter(|_| message["method"] == "session/prompt")?;
    let is_command = prompt.first().and_then(|block| block["text"].as_str()).is_some_and(|text| text.starts_with('/'));
    (!is_command).then_some(prompt)
}

/// The agent tells a message as it got it, also from its own history.
pub fn hide(message: &mut Value) {
    let update = &mut message["params"]["update"];
    if !update["sessionUpdate"].as_str().is_some_and(|kind| kind.starts_with("user_message")) {
        return;
    }
    match &mut update["content"] {
        Value::Array(blocks) => blocks.retain_mut(|block| !hide_in(block)),
        block @ Value::Object(_) => {
            hide_in(block);
        }
        _ => {}
    }
}

/// Returns whether the block has nothing else.
fn hide_in(block: &mut Value) -> bool {
    let Some(Value::String(text)) = block.get_mut("text") else {
        return false;
    };
    let start = ALL.iter().filter_map(|aside| text.find(&aside.start())).min();
    // The text of an aside can have the same sign.
    let Some((start, end)) = start.zip(text.rfind(CLOSE)) else {
        return false;
    };
    let rest = mem::take(text);
    *text = format!("{}{}", rest[..start].trim_end(), &rest[end + CLOSE.len()..]);
    text.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str) -> Value {
        json!({ "type": "text", "text": text })
    }

    /// How the agent tells the message with both asides, in one block or in several.
    fn sent(asides: [&Aside; 2]) -> Vec<Value> {
        let mut message = json!({ "method": "session/prompt", "params": { "prompt": [text("Hello")] } });
        for aside in asides {
            aside.add(&mut message, "A text with </hc> in it");
        }
        prompt_of(&message).unwrap().clone()
    }

    fn shown(content: Value) -> Value {
        let mut message = json!({ "params": { "update": { "sessionUpdate": "user_message", "content": content } } });
        hide(&mut message);
        message["params"]["update"]["content"].take()
    }

    #[test]
    fn the_window_never_sees_an_aside() {
        for asides in [[&MEMORY, &ROUTINES], [&ROUTINES, &MEMORY]] {
            let blocks = sent(asides);
            let joined: String = blocks.iter().filter_map(|block| block["text"].as_str()).collect();
            assert_eq!(shown(json!(blocks)), json!([text("Hello")]));
            assert_eq!(shown(json!([text(&joined)])), json!([text("Hello")]));
            assert_eq!(shown(text(&joined)), text("Hello"));
        }
    }

    #[test]
    fn a_text_of_the_user_that_looks_like_an_aside_stays() {
        for own in ["Write </hc>", "<hc from=\"Memory\">My own words</hc>"] {
            assert_eq!(shown(json!([text(own)])), json!([text(own)]));
        }
    }
}
