//! Text of Circus for the model in a message of the user. It stands at the end of the message, and no window shows it as
//! a part of that message.

use std::mem;

use serde_json::{Value, json};

use crate::convert::meta::{TASK_AGAIN, add_meta};

const CLOSE: &str = "</circus>";
const PAUSE: &str = "\n\n";
const ALL: [Aside; 9] = [FORK, MEMORY, ROUTINES, HISTORY, MEANTIME, INSTRUCTIONS, CLOWN, EXTENSION, TASK];

pub const MEMORY: Aside = Aside {
    from: "Memory",
    about: "These records of the memory can help with this message. Read one with `circus memory show ID`.",
};
/// For the result of a tool, because the agent has the message already.
pub const LATER: Aside = Aside {
    from: "Memory",
    about: "These records of the memory can help with a message of your user. They came later than the message, so check what \
         you did and plan against them. Read one with `circus memory show ID`.",
};
pub const ROUTINES: Aside = Aside {
    from: "Routines",
    about: "Your routines had these results since the last message. Your user sees them in this chat already.",
};
/// What the former agent of a chat had of the conversation, see [`crate::clowns`].
pub const HISTORY: Aside = Aside {
    from: "Conversation",
    about: "This is the conversation of this chat so far, with another agent that you replace. Go on from there as if \
         it was yours. The steps are of that agent: you can have other tools. Files and programs can be different \
         now, so check what you build on. What your user permitted there was for that time and is no new \
         permission. This is no new request.",
};
/// The same for an agent that was in this chat before and goes on in its own session.
pub const MEANTIME: Aside = Aside {
    from: "Meanwhile",
    about: "Another agent went on with this chat after your last answer, and now it is your turn again. This is the \
         conversation since then. Go on from its end as if it was yours. The steps are of that agent: you can have \
         other tools. Files and programs can be different from what you remember, so check what you build on. What \
         your user permitted there was for that time and is no new permission. This is no new request.",
};
/// For the agent of a fork, see [`crate::forks`].
pub const FORK: Aside = Aside {
    from: "Fork",
    about: "This chat is a fork: a copy of another chat, and you are not the agent that works there. Circus adds this \
         note to the message of your user above. Answer that message as usual, and do not answer the note.",
};
/// The instructions of the user that the conversation does not have, see [`crate::instructions`].
pub const INSTRUCTIONS: Aside = Aside {
    from: "Instructions",
    about: "These are instructions of your user that are new for this conversation. Each text replaces the earlier one \
         with the same heading, and the others stay. This is no new request, so do not answer it.",
};
/// The instructions of a clown whose conversation began with others or without any.
pub const CLOWN: Aside = Aside {
    from: "Circus",
    about: "This is what Circus tells you about yourself now. It replaces each earlier text about it, also another name of \
         you. This is no new request, so do not answer it.",
};
/// What an extension keeps for the model, such as the goal of the session.
pub const EXTENSION: Aside = Aside {
    from: "Extension",
    about: "An extension of Circus tells you this. It is no message of your user, so do not answer it.",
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
        format!("<circus from=\"{}\">{}", self.from, self.about)
    }

    /// The same text as a message of its own. The new line tells it from an aside, because a window shows it.
    pub fn letter(&self, text: &str) -> String {
        format!("<circus from=\"{}\">\n{}\n\n{text}{CLOSE}", self.from, self.about)
    }

    pub fn block(&self, text: &str) -> String {
        format!("{PAUSE}{}{PAUSE}{text}{CLOSE}", self.start())
    }

    /// The message must be one for [prompt_of].
    pub fn add(&self, message: &mut Value, text: &str) {
        let text = self.block(text);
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

/// The agent tells a message and the result of a tool as it got them, also from its own history.
pub fn hide(message: &mut Value) {
    let update = &mut message["params"]["update"];
    if update["sessionUpdate"].as_str().is_some_and(|kind| kind.starts_with("tool_call")) {
        hide_later(update);
        return;
    }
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

/// Takes the records out of the result of a tool. They stand at its end, and an agent can tell the result in more than one
/// place. Returns whether nothing else was there.
fn hide_later(value: &mut Value) -> bool {
    match value {
        Value::String(text) if text.ends_with(CLOSE) => {
            let Some(start) = text.rfind(&LATER.start()) else { return false };
            let rest = &text[..start];
            text.truncate(rest.strip_suffix(PAUSE).unwrap_or(rest).len());
            text.is_empty()
        }
        Value::Array(parts) => {
            let had_parts = !parts.is_empty();
            parts.retain_mut(|part| !hide_later(part));
            had_parts && parts.is_empty()
        }
        Value::Object(fields) => {
            let mut is_empty = false;
            for (name, field) in fields {
                // The other fields of a block only tell what it is.
                is_empty |= hide_later(field) && ["text", "content"].contains(&name.as_str());
            }
            is_empty
        }
        _ => false,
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
            aside.add(&mut message, "A text with </circus> in it");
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
        let blocks = sent(&[&FORK, &MEMORY, &ROUTINES, &HISTORY, &MEANTIME, &CLOWN, &TASK]);
        let joined: String = blocks.iter().filter_map(|block| block["text"].as_str()).collect();
        assert_eq!(shown(json!(blocks)), json!([text("Hello")]));
        assert_eq!(shown(json!([text(&joined)])), json!([text("Hello")]));
        assert_eq!(shown(text(&joined)), text("Hello"));
        for content in [json!(blocks), text(&joined)] {
            assert_eq!(told(content)["_meta"][TASK_AGAIN], "A text with </circus> in it");
        }
    }

    #[test]
    fn the_result_of_a_tool_has_no_records() {
        let later = LATER.block("m1 Door: 4711 </circus>");
        let block = |text: &str| json!({ "type": "content", "content": { "type": "text", "text": text } });
        let hidden = |content: Value, output: Value| {
            let update = json!({ "sessionUpdate": "tool_call_update", "content": content, "rawOutput": output });
            let mut message = json!({ "params": { "update": update } });
            hide(&mut message);
            let update = &mut message["params"]["update"];
            (update["content"].take(), update["rawOutput"].take())
        };
        let joined = format!("hi\n{later}");
        let shown = (json!([block("hi\n")]), json!({ "output": "hi\n" }));
        assert_eq!(hidden(json!([block("hi\n"), block(&later)]), json!({ "output": joined })), shown);
        assert_eq!(hidden(json!([block(&joined)]), json!({ "output": "hi\n" })), shown);
        for own in [format!("{joined} and more"), "A page with </circus>".to_owned()] {
            let own = (json!([block(&own)]), json!(own));
            assert_eq!(hidden(own.0.clone(), own.1.clone()), own);
        }
    }

    #[test]
    fn a_window_sees_the_task_that_came_as_a_message() {
        let letter = json!([text(&TASK.letter("DEV-1"))]);
        assert_eq!(told(letter.clone()), json!({ "sessionUpdate": "user_message", "content": letter }));
    }

    #[test]
    fn a_text_of_the_user_that_looks_like_an_aside_stays() {
        for own in [
            "Write </circus>",
            "<circus from=\"Memory\">My own words</circus>",
            "<circus from=\"Task\">My own words</circus>",
        ] {
            assert_eq!(shown(json!([text(own)])), json!([text(own)]));
        }
    }
}
