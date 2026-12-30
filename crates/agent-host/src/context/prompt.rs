//! The system prompt and the tools of a session, for the history. Unlike a [`super::Report`], a prompt with a hole is
//! still useful, so it names what is missing.

use anyhow::Result;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Kind;

/// The parts that are different in each session or on each day. A new version keeps them, but they make none.
const PASSING: [&str; 7] =
    ["cwd", "date", "environment", "environment context", "model", "session context", "temp-dir"];
/// Codex writes the name of the model into its instructions.
const MODEL_LINE: &str = "The current model is ";

/// What an agent got besides the conversation.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Prompt {
    pub parts: Vec<PromptPart>,
    #[serde(default)]
    pub missing: Vec<Missing>,
}

/// What the agent does not tell.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Missing {
    pub kind: Kind,
    /// In words for a person.
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PromptPart {
    pub kind: Kind,
    pub name: String,
    pub text: String,
}

/// A prompt with the time when the agent got it, if its files tell the time.
#[derive(Debug, PartialEq)]
pub struct Told {
    pub prompt: Prompt,
    pub since: Option<Timestamp>,
}

/// A part that differs between two versions. A new part has no `before`, and a removed one no `after`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Change {
    pub kind: Kind,
    pub name: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

impl Prompt {
    /// Takes the parts out of the report of Pi, see "What fills the context" in the protocol.
    pub fn of_report(report: &Value) -> Result<Self> {
        let mut prompt = Self::default();
        for part in report["parts"].as_array().into_iter().flatten() {
            let kind = Kind::deserialize(&part["kind"])?;
            if !kind.is_prompt() {
                continue;
            }
            for item in part["items"].as_array().into_iter().flatten() {
                // The session has it, but the model did not get it.
                if item["requestOnly"] != "removed" {
                    let text = |name: &str| item[name].as_str().unwrap_or_default();
                    prompt.add(kind, text("name"), text("text"));
                }
            }
        }
        Ok(prompt)
    }

    pub(super) fn add(&mut self, kind: Kind, name: impl Into<String>, text: impl Into<String>) {
        self.parts.push(PromptPart { kind, name: name.into(), text: text.into() });
    }

    /// Takes the place of the part with the same name.
    pub(super) fn set(&mut self, kind: Kind, name: &str, text: &str) {
        match self.parts.iter_mut().find(|part| part.kind == kind && part.name == name) {
            Some(part) => text.clone_into(&mut part.text),
            None => self.add(kind, name, text),
        }
    }

    pub(super) fn miss(&mut self, kind: Kind, name: &str) {
        self.missing.push(Missing { kind, name: name.to_owned() });
    }

    pub fn missing_names(&self) -> Vec<&str> {
        self.missing.iter().map(|missing| missing.name.as_str()).collect()
    }

    /// What changed since the older prompt, without the passing parts. A part that one of the two does not know is no
    /// change.
    pub fn changes_since(&self, older: &Self) -> Vec<Change> {
        let is_known = |kind: Kind| self.knows(kind) && older.knows(kind);
        let mut before: Vec<_> = older.parts.iter().filter(|part| is_known(part.kind) && !part.is_passing()).collect();
        let mut changes = Vec::new();
        for part in self.parts.iter().filter(|part| is_known(part.kind) && !part.is_passing()) {
            // Some parts of Pi share a name, so an equal one goes first.
            let same = before.iter().position(|old| part.is_same(old) && part.has_same_text(old));
            if let Some(same) = same.or_else(|| before.iter().position(|old| part.is_same(old))) {
                let old = before.remove(same);
                if !part.has_same_text(old) {
                    changes.push(part.change(Some(old.text.clone()), Some(part.text.clone())));
                }
            } else {
                changes.push(part.change(None, Some(part.text.clone())));
            }
        }
        changes.extend(before.into_iter().map(|old| old.change(Some(old.text.clone()), None)));
        changes
    }

    fn knows(&self, kind: Kind) -> bool {
        self.missing.iter().all(|missing| missing.kind != kind) || self.parts.iter().any(|part| part.kind == kind)
    }
}

impl PromptPart {
    fn is_passing(&self) -> bool {
        PASSING.contains(&self.name.to_lowercase().as_str())
    }

    fn is_same(&self, other: &Self) -> bool {
        self.kind == other.kind && self.name == other.name
    }

    fn has_same_text(&self, other: &Self) -> bool {
        let lines = |text: &'_ str| {
            text.lines().filter(|line| !line.starts_with(MODEL_LINE)).map(str::to_owned).collect::<Vec<_>>()
        };
        self.text == other.text || lines(&self.text) == lines(&other.text)
    }

    fn change(&self, before: Option<String>, after: Option<String>) -> Change {
        Change { kind: self.kind, name: self.name.clone(), before, after }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn prompt(parts: &[(Kind, &str, &str)], missing: &[Kind]) -> Prompt {
        let mut prompt = Prompt::default();
        for (kind, name, text) in parts {
            prompt.add(*kind, *name, *text);
        }
        missing.iter().for_each(|kind| prompt.miss(*kind, "unknown"));
        prompt
    }

    fn names(changes: &[Change]) -> Vec<(&str, bool, bool)> {
        changes.iter().map(|change| (change.name.as_str(), change.before.is_some(), change.after.is_some())).collect()
    }

    #[test]
    fn changed_new_and_removed_parts_are_named() {
        let old =
            prompt(&[(Kind::Prompt, "rules", "a"), (Kind::Prompt, "rules", "b"), (Kind::Tools, "bash", "1")], &[]);
        let new =
            prompt(&[(Kind::Prompt, "rules", "b"), (Kind::Prompt, "rules", "c"), (Kind::Tools, "edit", "1")], &[]);
        assert_eq!(
            names(&new.changes_since(&old)),
            [("rules", true, true), ("edit", false, true), ("bash", true, false)]
        );
        assert_eq!(new.changes_since(&new), []);
    }

    #[test]
    fn day_folder_and_model_are_no_change() {
        let of = |day: &str, model: &str| {
            let base = format!("{MODEL_LINE}{model}.\nBe kind");
            prompt(
                &[(Kind::Prompt, "Date", day), (Kind::Prompt, "model", model), (Kind::Prompt, "Base prompt", &base)],
                &[],
            )
        };
        assert_eq!(of("Monday", "small").changes_since(&of("Tuesday", "large")), []);
    }

    #[test]
    fn part_that_is_not_known_is_no_change() {
        let whole = prompt(&[(Kind::Prompt, "Base prompt", "a"), (Kind::Tools, "bash", "1")], &[]);
        let hole = prompt(&[(Kind::Prompt, "Base prompt", "b")], &[Kind::Tools]);
        assert_eq!(names(&hole.changes_since(&whole)), [("Base prompt", true, true)]);
        assert_eq!(names(&whole.changes_since(&hole)), [("Base prompt", true, true)]);
    }

    /// OpenCode never tells its tools, and the user can add the first rules later.
    #[test]
    fn first_file_is_a_change_also_when_the_tools_are_not_known() {
        let old = prompt(&[(Kind::Prompt, "date", "Monday")], &[Kind::Tools]);
        let new = prompt(&[(Kind::Prompt, "date", "Monday"), (Kind::Files, "AGENTS.md", "a")], &[Kind::Tools]);
        assert_eq!(names(&new.changes_since(&old)), [("AGENTS.md", false, true)]);
        assert_eq!(names(&old.changes_since(&new)), [("AGENTS.md", true, false)]);
    }

    #[test]
    fn report_of_pi_gives_what_the_model_got() {
        let item = |name: &str| json!({ "name": name, "tokens": 1, "text": "text" });
        let removed = json!({ "name": "gone", "text": "text", "requestOnly": "removed" });
        let report = json!({ "used": 1, "parts": [
            { "kind": "prompt", "items": [item("Base prompt"), removed] },
            { "kind": "files", "items": [item("AGENTS.md")] },
            { "kind": "talk", "items": [item("user")] },
        ] });
        let expected = prompt(&[(Kind::Prompt, "Base prompt", "text"), (Kind::Files, "AGENTS.md", "text")], &[]);
        assert_eq!(Prompt::of_report(&report).unwrap(), expected);
    }
}
