//! Codex writes everything that it adds to the conversation into the file of the session: its instructions and the tools
//! at the start, later only what changed. The file is not documented, so what does not fit is missing in the prompt.

use std::{
    env,
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde_json::Value;
use uuid::Uuid;

use super::{Kind, Prompt, PromptPart, Told, tool_text};
use crate::json_line;

const BASE: &str = "Base prompt";
const ADDED: &str = "Developer instructions";
const REMOVED: &str = "This tool is not there any more.";
/// Only lines with one of these can have a part of the prompt. Most lines are the conversation, and they can be long.
const WORTH: [&str; 5] =
    ["\"session_meta\"", "\"compacted\"", "\"developer\"", "# AGENTS.md instructions", "<environment_context>"];
/// Codex tells the state of its commands in the same way as an instruction.
const STATE: &str = "command_sessions";
/// How Codex tells what changed in the tools that work only in a script.
const DEFINITIONS: &str = "Use these definitions";
const REMOVALS: &str = "Listed `Tool:` entries are unavailable";
const NAMESPACE_REMOVALS: &str = "The following namespaces are no longer available";
const TOOLS_NOTE: &str = "This is an incremental tools update";
/// A fork of a fork reads its sources too. No real chain is that long.
const MAX_SOURCES: usize = 50;

/// Where Codex keeps its sessions. The agent gets the environment of the host.
pub fn sessions_folder() -> PathBuf {
    let own = env::var_os("CODEX_HOME").filter(|folder| !folder.is_empty()).map(PathBuf::from);
    own.unwrap_or_else(|| env::home_dir().unwrap_or_default().join(".codex")).join("sessions")
}

pub fn read_prompt(folder: &Path, session: &str) -> Result<Option<Told>> {
    let mut reader = Reader::default();
    reader.read_session(folder, session, None, MAX_SOURCES)?;
    let Reader { mut prompt, since } = reader;
    if prompt.parts.is_empty() {
        return Ok(None);
    }
    for (kind, name) in [(Kind::Prompt, "System prompt"), (Kind::Tools, "Tools")] {
        if prompt.parts.iter().all(|part| part.kind != kind) {
            prompt.miss(kind, name);
        }
    }
    Ok(Some(Told { prompt, since }))
}

#[derive(Default)]
struct Reader {
    prompt: Prompt,
    since: Option<jiff::Timestamp>,
}

impl Reader {
    /// `end`: the first line that a fork does not have.
    fn read_session(&mut self, folder: &Path, session: &str, end: Option<u64>, sources: usize) -> Result<()> {
        let Some(path) = find(folder, session)? else {
            return Ok(());
        };
        let context = || format!("read {}", path.display());
        for line in BufReader::new(File::open(&path).with_context(context)?).split(b'\n') {
            let line = line.with_context(context)?;
            // The last line can be one that Codex writes just now.
            let Ok(line) = str::from_utf8(&line) else { continue };
            if !WORTH.iter().any(|worth| line.contains(worth)) {
                continue;
            }
            let Ok(row) = json_line::parse(line) else { continue };
            if end.is_some_and(|end| row["ordinal"].as_u64().is_some_and(|ordinal| ordinal >= end)) {
                break;
            }
            // A fork keeps only its own lines and names the session with the others.
            let source = &row["payload"]["history_base"];
            if let (Some(source), Some(end)) = (source["thread_id"].as_str(), source["end_ordinal_exclusive"].as_u64())
                && sources > 0
            {
                self.read_session(folder, source, Some(end), sources - 1)?;
                continue;
            }
            let before = self.prompt.clone();
            self.take(&row);
            if self.prompt != before {
                self.since = row["timestamp"].as_str().and_then(|time| time.parse().ok()).or(self.since);
            }
        }
        Ok(())
    }

    fn take(&mut self, row: &Value) {
        let payload = &row["payload"];
        match row["type"].as_str().unwrap_or_default() {
            "session_meta" => {
                if let Some(text) = payload["base_instructions"]["text"].as_str() {
                    self.prompt.set(Kind::Prompt, BASE, text);
                }
            }
            "response_item" => self.take_item(payload),
            // Codex begins again with these items.
            "compacted" => {
                let items = payload["replacement_history"].as_array().map_or(&[][..], Vec::as_slice);
                if !items.is_empty() {
                    self.prompt.parts.retain(|part| part.kind == Kind::Prompt && part.name == BASE);
                    items.iter().for_each(|item| self.take_item(item));
                }
            }
            _ => {}
        }
    }

    fn take_item(&mut self, item: &Value) {
        if item["type"] == "additional_tools" {
            for tool in item["tools"].as_array().into_iter().flatten() {
                self.take_tool("", tool);
            }
            return;
        }
        if item["type"] != "message" {
            return;
        }
        let texts = item["content"].as_array().into_iter().flatten().filter_map(|block| block["text"].as_str());
        match item["role"].as_str().unwrap_or_default() {
            "developer" => {
                let mut added = Vec::new();
                for text in texts {
                    if !self.take_known(text) {
                        added.push(text);
                    }
                }
                if !added.is_empty() {
                    self.prompt.set(Kind::Prompt, ADDED, &added.join("\n\n"));
                }
            }
            "user" => {
                for text in texts {
                    if text.starts_with("# AGENTS.md instructions") {
                        self.prompt.set(Kind::Files, "AGENTS.md", text);
                    } else if text.starts_with("<environment_context>") {
                        self.prompt.set(Kind::Prompt, "Environment context", text);
                    }
                }
            }
            _ => {}
        }
    }

    /// Returns `false` for a text without a name of its own.
    fn take_known(&mut self, text: &str) -> bool {
        if text.starts_with(DEFINITIONS) {
            self.take_definitions(text);
        } else if text.starts_with(REMOVALS) {
            for name in text.lines().filter_map(|line| line.strip_prefix("- Tool: ")) {
                self.prompt.set(Kind::Tools, name.trim().trim_start_matches("tools."), REMOVED);
            }
        } else if text.starts_with(NAMESPACE_REMOVALS) {
            for space in text.lines().filter_map(|line| line.strip_prefix("- ")) {
                self.remove_namespace(space.trim());
            }
        } else if text.starts_with("You are Codex") {
            self.prompt.set(Kind::Prompt, BASE, text);
        } else if let Some((tag, inner)) = tagged(text) {
            match tag {
                STATE => {}
                "model_instructions" => self.prompt.set(Kind::Prompt, BASE, inner),
                "skills_instructions" => self.prompt.set(Kind::Skills, "Skills", inner),
                "tools" => self.take_deferred(inner),
                tag => self.prompt.set(Kind::Prompt, &readable(tag), inner),
            }
        } else {
            return text.starts_with(TOOLS_NOTE);
        }
        true
    }

    fn remove_namespace(&mut self, space: &str) {
        let start = format!("{space}.");
        let is_inside = |part: &&mut PromptPart| part.kind == Kind::Tools && part.name.starts_with(&start);
        self.prompt.parts.iter_mut().filter(is_inside).for_each(|part| REMOVED.clone_into(&mut part.text));
    }

    /// Each tool stands below a heading with its name.
    fn take_definitions(&mut self, text: &str) {
        for definition in text.split("\n### `").skip(1) {
            if let Some((name, about)) = definition.split_once("`\n") {
                let about = about.split("\n## Namespace: ").next().unwrap_or_default();
                self.prompt.set(Kind::Tools, name, about.trim());
            }
        }
    }

    fn take_deferred(&mut self, text: &str) {
        const NAME: &str = "Tools that load on demand";
        let known = self.prompt.parts.iter().find(|part| part.name == NAME).map(|part| part.text.clone());
        match known.filter(|_| !text.starts_with("Deferred")) {
            Some(known) => self.prompt.set(Kind::Tools, NAME, &format!("{known}\n\n{text}")),
            None => self.prompt.set(Kind::Tools, NAME, text),
        }
    }

    fn take_tool(&mut self, space: &str, tool: &Value) {
        let name = tool["name"].as_str().unwrap_or_default();
        if let Some(tools) = tool["tools"].as_array() {
            // The tools of this space have no prefix in the texts of Codex.
            let space = if name == "functions" { String::new() } else { format!("{name}.") };
            tools.iter().for_each(|tool| self.take_tool(&space, tool));
        } else if !name.is_empty() {
            let about = tool["description"].as_str().unwrap_or_default();
            let input = if tool["parameters"].is_null() { &tool["format"] } else { &tool["parameters"] };
            self.prompt.set(Kind::Tools, &format!("{space}{name}"), &tool_text(about, input));
        }
    }
}

/// The name of the file ends with the ID, in a folder for each day. The newest day is the first.
fn find(folder: &Path, session: &str) -> Result<Option<PathBuf>> {
    // Anything else could name a file outside.
    if Uuid::try_parse(session).is_err() {
        return Ok(None);
    }
    let end = format!("{session}.jsonl");
    let mut folders = vec![folder.to_owned()];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = fs::read_dir(&folder) else { continue };
        let mut paths = Vec::new();
        for entry in entries {
            paths.push(entry.with_context(|| format!("read {}", folder.display()))?.path());
        }
        paths.sort();
        for path in paths {
            if path.extension().is_none() {
                folders.push(path);
            } else if path.file_name().is_some_and(|name| name.to_string_lossy().ends_with(&end)) {
                return Ok(Some(path));
            }
        }
    }
    Ok(None)
}

/// The name of the tag around the text, and what it holds.
fn tagged(text: &str) -> Option<(&str, &str)> {
    let (tag, rest) = text.trim().strip_prefix('<')?.split_once('>')?;
    let inner = rest.strip_suffix(&format!("</{tag}>"))?;
    Some((tag, inner.trim()))
}

/// `permissions instructions` becomes "Permissions instructions".
fn readable(tag: &str) -> String {
    let words = tag.replace('_', " ");
    let mut letters = words.chars();
    letters.next().map_or_else(String::new, |first| first.to_uppercase().chain(letters).collect())
}

#[cfg(test)]
mod tests;
