//! Text of Circus for the model in a message of the user. It stands at the end of the message, and no window shows it as
//! a part of that message.

use std::mem;

use serde_json::{Value, json};

use crate::convert::meta::{TASK_AGAIN, add_meta};

const CLOSE: &str = "</hc>";
const ALL: [Aside; 3] = [MEMORY, ROUTINES, TASK];

pub const MEMORY: Aside = Aside {
    from: "Memory",
    about: "These records of the memory can help with this message. Read one with `hc memory show ID`.",
};
pub const ROUTINES: Aside = Aside {
    from: "Routines",
    about: "Your routines had these results since the last message. Your user sees them in this chat already.",
};
/// The window gets its text in [TASK_AGAIN]. It comes after all others, so that its end is the end of the message.
pub const TASK: Aside = Aside {
    from: "Task",
    about: "Your context was compacted, so Circus gives you your task again. This is no new request.",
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

    /// The same text as a message of its own. The new line tells it from an aside, because a window shows it.
    pub fn letter(&self, text: &str) -> String {
        format!("<hc from=\"{}\">\n{}\n\n{text}{CLOSE}", self.from, self.about)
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
    let mut task = None;
    match &mut update["content"] {
        Value::Array(blocks) => blocks.retain_mut(|block| !hide_in(block, &mut task)),
        block @ Value::Object(_) => {
            hide_in(block, &mut task);
        }
        _ => {}
    }
    if let Some(task) = task {
        add_meta(update, TASK_AGAIN, &task.into());
    }
}

/// Returns whether the block has nothing else.
fn hide_in(block: &mut Value, task: &mut Option<String>) -> bool {
    let Some(Value::String(text)) = block.get_mut("text") else {
        return false;
    };
    let start = ALL.iter().filter_map(|aside| text.find(&aside.start())).min();
    // The text of an aside can have the same sign.
    let Some((start, end)) = start.zip(text.rfind(CLOSE)) else {
        return false;
    };
    let of_task = TASK.start();
    if let Some(at) = text[..end].find(&of_task) {
        *task = Some(text[at + of_task.len()..end].trim().to_owned());
    }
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

    /// The message as the agent gets it.
    fn sent(asides: &[&Aside]) -> Vec<Value> {
        let mut message = json!({ "method": "session/prompt", "params": { "prompt": [text("Hello")] } });
        for aside in asides {
            aside.add(&mut message, "A text with </hc> in it");
        }
        prompt_of(&message).unwrap().clone()
    }

    fn told(content: Value) -> Value {
        let mut message = json!({ "params": { "update": { "sessionUpdate": "user_message", "content": content } } });
        hide(&mut message);
        message["params"]["update"].take()
    }

    fn shown(content: Value) -> Value {
        told(content)["content"].take()
    }

    #[test]
    fn the_window_never_sees_an_aside() {
        let blocks = sent(&[&MEMORY, &ROUTINES, &TASK]);
        let joined: String = blocks.iter().filter_map(|block| block["text"].as_str()).collect();
        assert_eq!(shown(json!(blocks)), json!([text("Hello")]));
        assert_eq!(shown(json!([text(&joined)])), json!([text("Hello")]));
        assert_eq!(shown(text(&joined)), text("Hello"));
        for content in [json!(blocks), text(&joined)] {
            assert_eq!(told(content)["_meta"][TASK_AGAIN], "A text with </hc> in it");
        }
    }

    #[test]
    fn a_window_sees_the_task_that_came_as_a_message() {
        let letter = json!([text(&TASK.letter("DEV-1"))]);
        assert_eq!(told(letter.clone()), json!({ "sessionUpdate": "user_message", "content": letter }));
    }

    #[test]
    fn a_text_of_the_user_that_looks_like_an_aside_stays() {
        for own in ["Write </hc>", "<hc from=\"Memory\">My own words</hc>", "<hc from=\"Task\">My own words</hc>"] {
            assert_eq!(shown(json!([text(own)])), json!([text(own)]));
        }
    }
}
