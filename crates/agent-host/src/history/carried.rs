//! The conversation of a chat as text for an agent that goes on with it after another one: what the last agent has in
//! its context, or only what came while the agent was away, as far as it fits. See [`Store::carried`].

use anyhow::Result;
use jiff::Timestamp;
use serde_json::Value;

use super::{
    Store,
    item::{Item, Role},
    search::{Writer, writer_of},
    store::{Conversation, core_messages},
};
use crate::{
    convert::meta::FIRST_KEPT,
    list::{Chat, Former},
};

/// What stays of a long step when not all of them fit.
const MAX_INPUT_CHARS: usize = 300;
const MAX_RESULT_CHARS: usize = 500;
const PAUSE: &str = "\n\n";

struct Entry {
    /// The step for `circus history show`.
    id: String,
    text: String,
    /// What a step got and gave. Both become short before anything else goes, and then the result goes first.
    input: Option<String>,
    result: Option<String>,
    is_summary: bool,
}

impl Entry {
    fn chars(&self) -> usize {
        let parts = [Some(&self.text), self.input.as_ref(), self.result.as_ref()];
        parts.into_iter().flatten().map(|part| part.chars().count()).sum::<usize>() + PAUSE.len()
    }

    fn shorten(&mut self) {
        for (part, max) in [(&mut self.input, MAX_INPUT_CHARS), (&mut self.result, MAX_RESULT_CHARS)] {
            *part = part.take().map(|text| start_of(&text, max));
        }
    }
}

/// The turns of a session that belong to one time of the chat there.
struct Stay<'a> {
    chat: &'a Chat,
    /// The turns that began until then belong to an earlier time.
    after: Option<Timestamp>,
    until: Option<Timestamp>,
}

fn stays(former: &[Former]) -> Vec<Stay<'_>> {
    let numbered = former.iter().enumerate();
    let stays = numbered.map(|(number, Former { chat, until })| {
        let is_same = |other: &&Former| other.chat == *chat;
        let after = former[..number].iter().filter(is_same).filter_map(|earlier| earlier.until).max();
        // Without a time, the whole session belongs to its last stay, as in the window.
        let comes_back = former[number + 1..].iter().any(|later| is_same(&later));
        Stay { chat, after, until: until.or_else(|| comes_back.then_some(Timestamp::MIN)) }
    });
    stays.collect()
}

impl Stay<'_> {
    /// Where its items begin and end. A turn with all its items belongs to the time when it began.
    fn range(&self, items: &[Item]) -> (usize, usize) {
        let first_later = |than: Timestamp| {
            let later = |item: &Item| item.is_user_message() && item.time().is_some_and(|time| time > than);
            items.iter().position(later).unwrap_or(items.len())
        };
        let start = self.after.map_or(0, first_later);
        (start, self.until.map_or(items.len(), first_later).max(start))
    }
}

impl Store {
    /// The last of these sessions from its last compaction on, with the summary of this compaction. Without one, the
    /// session before it comes first, and so on. The oldest is the first of `former`, and the agent knows the first
    /// `known` ones itself. If the whole has more than `max_chars`, the oldest steps become short, then their results go,
    /// and then the oldest messages. Nothing if no session has anything.
    pub fn carried(&self, former: &[Former], known: usize, max_chars: usize) -> Result<Option<String>> {
        let mut entries = Vec::new();
        let mut chars = 0;
        // Whether something older is not even read.
        let mut is_cut = false;
        for (number, stay) in stays(former).iter().enumerate().skip(known).rev() {
            let (mut found, has_summary) = self.context_of(stay)?;
            chars += found.iter().map(|entry| entry.text.chars().count() + PAUSE.len()).sum::<usize>();
            found.append(&mut entries);
            entries = found;
            if has_summary || chars > max_chars {
                is_cut = !has_summary && number > known;
                break;
            }
        }
        Ok(fit(entries, max_chars, is_cut))
    }

    /// What its agent got into its context in this time, and whether a summary stands for all that is older.
    fn context_of(&self, stay: &Stay) -> Result<(Vec<Entry>, bool)> {
        let chat = stay.chat;
        let of = Conversation { agent: &chat.agent, session: &chat.session };
        let items = self.since(of, None)?;
        let from_core = core_messages(&self.database(), of)?;
        let (first, end) = stay.range(&items);
        let is_summary = |item: &Item| item.is_compaction() && !item.summary().trim().is_empty();
        let compaction = items[first..end].iter().rposition(is_summary).map(|at| first + at);
        let mut entries = Vec::new();
        let mut stands_for_all = compaction.is_some();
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
                let kept = kept.and_then(|kept| {
                    items[..at].iter().position(|item| !item.key.is_empty() && id_of(item) == Some(kept))
                });
                // Then neither the summary nor this time has what other agents said in between.
                stands_for_all = kept.is_none_or(|kept| kept >= first);
                kept.map_or(at + 1, |kept| kept.max(first))
            }
            None => first,
        };
        for item in &items[start..end] {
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
        Ok((entries, stands_for_all))
    }
}

/// Only a message and a call have one that another item can name.
fn id_of(item: &Item) -> Option<&str> {
    item.update["messageId"].as_str().or_else(|| item.update["toolCallId"].as_str())
}

fn entry(chat: &Chat, item: &Item, text: String) -> Entry {
    let id = format!("{}/{}/{}", chat.agent, chat.session, item.id());
    Entry { id, text: quoted(&text), input: None, result: None, is_summary: false }
}

fn step(chat: &Chat, item: &Item, items: &[Item]) -> Entry {
    let mut text = format!("- {} ran: {}", chat.agent, item.title().unwrap_or("a tool"));
    if item.has_failed() {
        text.push_str(" (failed)");
    }
    let mut result = item.text();
    for terminal in item.terminals() {
        result.extend(items.iter().filter(|item| item.key == terminal).map(Item::output));
    }
    let mut step = entry(chat, item, text);
    let input = &item.update["rawInput"];
    step.input = (!input.is_null()).then(|| quoted(&format!("\n  Input: {input}")));
    let result = result.trim();
    step.result = (!result.is_empty()).then(|| quoted(&format!("\n  Result: {result}")));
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
            chars -= entry.chars();
            entry.shorten();
            chars += entry.chars();
        }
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
        for part in [&entry.input, &entry.result].into_iter().flatten() {
            text.push_str(part);
        }
    }
    Some(text)
}

#[cfg(test)]
mod tests;
