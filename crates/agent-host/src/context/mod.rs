//! What fills the context of an open session, for the agents that write it down themselves. Pi tells it through its bridge.
//!
//! Each agent has a reader of its own. A reader returns `None` if it does not know every part: a list with holes would
//! look complete.

mod claude;
mod codex;
mod opencode;
mod prompt;

use std::path::PathBuf;

use anyhow::Result;
use serde::{Deserialize, Serialize};

pub use claude::projects_folder as claude_projects;
pub use codex::{home as codex_home, sessions_folder as codex_sessions};
pub use opencode::database as opencode_database;
pub use prompt::{Change, Missing, Prompt, PromptPart, Told};

/// Pi counts a picture as this many characters too.
const PICTURE_CHARACTERS: usize = 4800;
pub const CHARACTERS_PER_TOKEN: f64 = 4.0;
const MAX_DETAIL: usize = 200;

/// Where the host reads what an agent sent to the model.
#[derive(Clone, Debug)]
pub enum Source {
    /// The transcripts of Claude Code in this folder.
    ClaudeTranscripts(PathBuf),
    /// The sessions of Codex in this folder.
    CodexSessions(PathBuf),
    /// The database of OpenCode.
    OpenCodeDatabase(PathBuf),
}

impl Source {
    /// Reads files, so it can take a while.
    pub fn read(&self, session: &str) -> Result<Option<Report>> {
        match self {
            Self::ClaudeTranscripts(projects) => claude::read(projects, session),
            // They tell only the total of the conversation.
            Self::CodexSessions(_) | Self::OpenCodeDatabase(_) => Ok(None),
        }
    }

    /// The system prompt and the tools of the last request. `None` if the agent wrote none of them.
    pub fn read_prompt(&self, session: &str) -> Result<Option<Told>> {
        match self {
            Self::ClaudeTranscripts(projects) => claude::read_prompt(projects, session),
            Self::CodexSessions(folder) => codex::read_prompt(folder, session),
            Self::OpenCodeDatabase(path) => opencode::read_prompt(path, session),
        }
    }
}

/// The answer to a window, see "What fills the context" in the protocol.
#[derive(Debug, PartialEq, Serialize)]
pub struct Report {
    used: Option<u64>,
    /// `None` if the source does not have it. The window knows it from `usage_update`.
    size: Option<u64>,
    parts: Vec<Part>,
}

#[derive(Debug, PartialEq, Serialize)]
struct Part {
    kind: Kind,
    items: Vec<Entry>,
}

/// In the order of the report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Prompt,
    Tools,
    Files,
    Skills,
    Talk,
    Results,
}

impl Kind {
    /// The others are the conversation.
    fn is_prompt(self) -> bool {
        self < Self::Talk
    }
}

#[derive(Debug, PartialEq, Serialize)]
struct Entry {
    #[serde(flatten)]
    label: Label,
    tokens: u64,
    text: String,
}

/// What an item is, without its text.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
struct Label {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

impl Label {
    fn new(name: impl Into<String>) -> Self {
        Self { name: name.into(), ..Self::default() }
    }

    fn of_role(role: &'static str) -> Self {
        Self { name: role.to_owned(), role: Some(role), detail: None }
    }

    fn with_detail(self, detail: &str) -> Self {
        let detail = detail.chars().take(MAX_DETAIL).collect::<String>();
        Self { detail: Some(detail).filter(|detail| !detail.is_empty()), ..self }
    }
}

/// The declaration of a tool, as a person reads it.
fn tool_text(description: &str, parameters: &serde_json::Value) -> String {
    format!("{description}\n\n{}", serde_json::to_string_pretty(parameters).unwrap_or_default())
}

struct Item {
    kind: Kind,
    label: Label,
    text: String,
    /// An estimate, because the provider counts only the whole.
    tokens: f64,
}

impl Item {
    fn new(kind: Kind, label: Label, text: impl Into<String>) -> Self {
        let text = text.into();
        let tokens = tokens_of(text.chars().count());
        Self { kind, label, text, tokens }
    }
}

#[expect(clippy::cast_precision_loss, reason = "no context is that long")]
fn tokens_of(characters: usize) -> f64 {
    characters as f64 / CHARACTERS_PER_TOKEN
}

impl Report {
    /// The items share the total by their estimates. Without a total, the estimates stay as they are.
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "counts of tokens are small and positive"
    )]
    fn new(used: Option<u64>, mut items: Vec<Item>) -> Self {
        items.sort_by_key(|item| item.kind);
        let sum: f64 = items.iter().map(|item| item.tokens).sum();
        let factor = used.filter(|_| sum > 0.0).map_or(1.0, |used| used as f64 / sum);
        let mut parts: Vec<Part> = Vec::new();
        let mut before = 0.0_f64;
        for Item { kind, label, text, tokens } in items {
            // The rounded sizes add up to the rounded total.
            let start = before.round() as u64;
            before += tokens * factor;
            let entry = Entry { label, tokens: before.round() as u64 - start, text };
            match parts.last_mut().filter(|part| part.kind == kind) {
                Some(part) => part.items.push(entry),
                None => parts.push(Part { kind, items: vec![entry] }),
            }
        }
        Self { used, size: None, parts }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn sizes_add_up_to_the_total() {
        let item = |kind, name: &str| Item::new(kind, Label::new(name), "12345678");
        let items = vec![item(Kind::Talk, "a"), item(Kind::Prompt, "b"), item(Kind::Talk, "c")];
        assert_eq!(
            serde_json::to_value(Report::new(Some(100), items)).unwrap(),
            json!({ "used": 100, "size": null, "parts": [
                { "kind": "prompt", "items": [{ "name": "b", "tokens": 33, "text": "12345678" }] },
                { "kind": "talk", "items": [
                    { "name": "a", "tokens": 34, "text": "12345678" },
                    { "name": "c", "tokens": 33, "text": "12345678" },
                ] },
            ] })
        );
    }

    #[test]
    fn sizes_stay_estimates_without_a_total() {
        let report = Report::new(None, vec![Item::new(Kind::Talk, Label::new("a"), "12345678")]);
        assert_eq!((report.used, report.parts[0].items[0].tokens), (None, 2));
    }
}
