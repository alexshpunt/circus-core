//! The conversation of a chat as text for an agent that goes on with it in a session of its own: what its last agent
//! has in its context, as far as it fits. See [`Store::carried`].

use anyhow::Result;
use serde_json::Value;

use super::{
    Store,
    item::{Item, Role},
    search::{Writer, writer_of},
    store::{Conversation, core_messages},
};
use crate::{convert::meta::FIRST_KEPT, list::Chat};

const MAX_INPUT_CHARS: usize = 300;
const MAX_RESULT_CHARS: usize = 500;
const PAUSE: &str = "\n\n";

struct Entry {
    /// The step for `circus history show`.
    id: String,
    text: String,
    /// What a step gave. It goes before anything else.
    result: Option<String>,
    is_summary: bool,
}

impl Entry {
    fn chars(&self) -> usize {
        let result = self.result.as_ref().map_or(0, |result| result.chars().count());
        self.text.chars().count() + result + PAUSE.len()
    }
}

impl Store {
    /// The last of these chats from its last compaction on, with the summary of this compaction. Without one, the chat
    /// before it comes first, and so on. The oldest chat is the first of `chats`. The end stays if the whole has more
    /// than `max_chars`: the results of the steps go first, then the oldest messages. Nothing if no chat has anything.
    pub fn carried(&self, chats: &[Chat], max_chars: usize) -> Result<Option<String>> {
        let mut entries = Vec::new();
        let mut chars = 0;
        // Whether something older is not even read.
        let mut is_cut = false;
        for (number, chat) in chats.iter().enumerate().rev() {
            let (mut found, has_summary) = self.context_of(chat)?;
            chars += found.iter().map(|entry| entry.text.chars().count() + PAUSE.len()).sum::<usize>();
            found.append(&mut entries);
            entries = found;
            if has_summary || chars > max_chars {
                is_cut = !has_summary && number > 0;
                break;
            }
        }
        Ok(fit(entries, max_chars, is_cut))
    }

    /// What the agent of this chat has in its context, and whether a summary stands for what is older.
    fn context_of(&self, chat: &Chat) -> Result<(Vec<Entry>, bool)> {
        let of = Conversation { agent: &chat.agent, session: &chat.session };
        let items = self.since(of, None)?;
        let from_core = core_messages(&self.database(), of)?;
        let compaction = items.iter().rposition(|item| item.is_compaction() && !item.summary().trim().is_empty());
        let mut entries = Vec::new();
        let start = match compaction {
            Some(at) => {
                entries.push(entry(
                    chat,
                    &items[at],
                    format!("### Summary of the earlier conversation\n{}", items[at].summary()),
                ));
                entries[0].is_summary = true;
                // Some agents keep their last messages as they were, and the summary stands before them.
                let kept = items[at].update["_meta"][FIRST_KEPT].as_str();
                kept.and_then(|kept| {
                    items[..at].iter().position(|item| !item.key.is_empty() && id_of(item) == Some(kept))
                })
                .unwrap_or(at + 1)
            }
            None => 0,
        };
        for item in &items[start..] {
            match item.role() {
                Role::Request | Role::Reply => {
                    let who = match writer_of(item, &from_core) {
                        Writer::Circus => "Circus",
                        Writer::Agent => &chat.agent,
                        _ => "User",
                    };
                    let said = said(&item.update["content"]);
                    if !said.is_empty() {
                        entries.push(entry(chat, item, format!("### {who}\n{said}")));
                    }
                }
                Role::Step if item.is_call() => entries.push(step(chat, item, &items)),
                // Thoughts and what only the screen shows.
                Role::Step | Role::Detail => {}
            }
        }
        Ok((entries, compaction.is_some()))
    }
}

/// Only a message and a call have one that another item can name.
fn id_of(item: &Item) -> Option<&str> {
    item.update["messageId"].as_str().or_else(|| item.update["toolCallId"].as_str())
}

fn entry(chat: &Chat, item: &Item, text: String) -> Entry {
    let id = format!("{}/{}/{}", chat.agent, chat.session, item.id());
    Entry { id, text: quoted(&text), result: None, is_summary: false }
}

fn step(chat: &Chat, item: &Item, items: &[Item]) -> Entry {
    let mut text = format!("- {} ran: {}", chat.agent, item.title().unwrap_or("a tool"));
    let input = &item.update["rawInput"];
    if !input.is_null() {
        text.push_str(&format!(" {}", start_of(&input.to_string(), MAX_INPUT_CHARS)));
    }
    if item.has_failed() {
        text.push_str(" (failed)");
    }
    let mut result = item.text();
    for terminal in item.terminals() {
        result.extend(items.iter().filter(|item| item.key == terminal).map(Item::output));
    }
    let mut step = entry(chat, item, text);
    let result = result.trim();
    step.result = (!result.is_empty()).then(|| quoted(&format!("\n  Result: {}", start_of(result, MAX_RESULT_CHARS))));
    step
}

/// The text of a message, with a word for each thing that is not text.
fn said(content: &Value) -> String {
    let blocks = content.as_array().into_iter().flatten();
    let parts = blocks.filter_map(|block| match block["type"].as_str()? {
        "text" => block["text"].as_str().map(str::to_owned),
        "image" => Some("[A picture was here.]".to_owned()),
        "audio" => Some("[A recording was here.]".to_owned()),
        "resource_link" => Some(format!("[A file was here: {}]", block["uri"].as_str().unwrap_or_default())),
        _ => block["resource"]["uri"].as_str().map(|uri| format!("[A file was here: {uri}]")),
    });
    parts.collect::<Vec<_>>().join("\n").trim().to_owned()
}

/// So that no words of the past look like a text of Circus, neither to the model nor to what hides it from the windows.
fn quoted(text: &str) -> String {
    text.replace("<circus ", "<circus-quoted ").replace("</circus>", "</circus-quoted>")
}

fn start_of(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

fn end_of(text: &str, max: usize) -> String {
    let skipped = text.chars().count().saturating_sub(max);
    let mut chars = text.chars();
    let prefix = if skipped > 0 { "…" } else { "" };
    if skipped > 0 {
        chars.nth(skipped - 1);
    }
    format!("{prefix}{}", chars.as_str())
}

/// Tells where the rest is.
fn notice(oldest: &str) -> String {
    format!(
        "Older parts of this conversation are left out here, because they do not fit. `circus history show {oldest} --around 30` \
         shows the steps around the oldest one below, and `circus history search <words>` finds the others."
    )
}

fn fit(mut entries: Vec<Entry>, max_chars: usize, mut is_cut: bool) -> Option<String> {
    let mut chars: usize = entries.iter().map(Entry::chars).sum();
    // Room for the notice, once something has to go.
    let room =
        |entries: &[Entry]| max_chars.saturating_sub(entries.last().map_or(0, |last| notice(&last.id).len() + 40));
    if is_cut || chars > max_chars {
        let max = room(&entries);
        for entry in &mut entries {
            if chars <= max {
                break;
            }
            if let Some(result) = entry.result.take() {
                chars -= result.chars().count();
                is_cut = true;
            }
        }
        // The summary stands for much, so it stays if it leaves room for the end.
        let first = usize::from(entries.first().is_some_and(|entry| entry.is_summary && entry.chars() <= max / 2));
        let mut gone = first;
        while chars > max && gone + 1 < entries.len() {
            chars -= entries[gone].chars();
            gone += 1;
        }
        is_cut |= gone > first;
        entries.drain(first..gone);
        if chars > max
            && let Some(last) = entries.last_mut()
        {
            let others = chars - last.chars();
            last.text = end_of(&last.text, max.saturating_sub(others + PAUSE.len() + 1));
            is_cut = true;
        }
    }
    let oldest = entries.iter().find(|entry| !entry.is_summary).or(entries.first())?;
    let mut text = if is_cut { notice(&oldest.id) } else { String::new() };
    for entry in &entries {
        if !text.is_empty() {
            text.push_str(PAUSE);
        }
        text.push_str(&entry.text);
        text.push_str(entry.result.as_deref().unwrap_or_default());
    }
    Some(text)
}

#[cfg(test)]
mod tests;
