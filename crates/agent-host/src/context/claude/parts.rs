//! Sorts what a request has into the kinds of the report. Claude Code joins the texts of many sources into one message.
//! Its rows of the type `attachment` have the same texts one by one, so they tell where each part comes from.

use std::{collections::HashMap, slice};

use serde_json::Value;

use super::transcript::{Message, Request, Shape};
use crate::context::{Item, Kind, Label, PICTURE_CHARACTERS, Prompt, Report, tokens_of, tool_text};

const OPEN: &str = "<system-reminder>";
const CLOSE: &str = "</system-reminder>";
/// For a text of Claude Code whose source is not known.
const UNKNOWN: &str = "Added by Claude Code";
/// How the notes of Claude Code begin that have the role of the user: about a command, such as `/compact`, and about work
/// in the background.
const NOTES: [&str; 4] = ["<local-command-", "<command-name>", "<command-message>", "<task-notification>"];
/// The words before a list of files or skills.
const INTRODUCTION: &str = "Introduction";
/// The rows with a whole state. A later one takes the place of an earlier one.
const STATES: [&str; 6] = ["instructions", "skill_listing", "environment", "date", "model", "session_context"];
/// About how many characters the signature of a hidden thought has for each token.
const SIGNATURE_CHARACTERS_PER_TOKEN: usize = 12;

pub fn report(request: Request) -> Report {
    let mut parts = Parts { sources: sources(&request.attachments), ..Parts::default() };
    parts.add_prompt(&request.system, &request.attachments);
    for tool in &request.tools {
        // The model does not get the text of such a tool before the tool is loaded.
        if tool["defer_loading"] != true {
            parts.add_tool(tool);
        }
    }
    for message in request.messages {
        parts.add_message(message, &request.tools);
    }
    let Parts { mut items, tools, .. } = parts;
    items.extend(tools);
    Report::new(request.used, items)
}

/// A text that Claude Code added, with the places where its pieces begin. The first one begins at 0.
struct Source {
    text: String,
    pieces: Vec<(usize, Kind, Label)>,
}

/// The system prompt, the tools, the instruction files and the skills. The lists that Claude Code adds to while it works,
/// such as the tools that load on demand, are not here: after a compaction they are the same in another order.
pub fn prompt(shape: &Shape) -> Prompt {
    let mut parts = Parts::default();
    parts.add_prompt(&shape.system, &shape.attachments);
    let mut prompt = Prompt::default();
    for Item { kind, label, text, .. } in parts.items {
        prompt.add(kind, label.name, text);
    }
    if shape.system.is_empty() {
        prompt.miss(Kind::Prompt, "System prompt");
    }
    for tool in &shape.tools {
        let description = tool["description"].as_str().unwrap_or_default();
        prompt.add(
            Kind::Tools,
            tool["name"].as_str().unwrap_or_default(),
            tool_text(description, &tool["input_schema"]),
        );
    }
    if shape.tools.is_empty() {
        prompt.miss(Kind::Tools, "Tools");
    }
    let is_state =
        |attachment: &Value| STATES.iter().any(|kind| attachment["type"] == *kind) && attachment["changes"].is_null();
    for row in shape.attachments.iter().filter(|row| is_state(&row["attachment"])) {
        for source in sources(slice::from_ref(row)).values() {
            for Item { kind, label, text, .. } in source.items() {
                prompt.set(kind, &label.name, &text);
            }
        }
    }
    prompt
}

#[derive(Default)]
struct Parts {
    items: Vec<Item>,
    tools: Vec<Item>,
    sources: HashMap<String, Source>,
    /// The name and the short text of each call.
    calls: HashMap<String, Label>,
}

impl Parts {
    fn add_prompt(&mut self, system: &[Value], attachments: &[Value]) {
        let snapshot = attachments.iter().rev().map(|row| &row["attachment"]);
        let mut snapshot = snapshot.filter(|attachment| attachment["type"] == "prompt_snapshot");
        let sections = snapshot.next().map_or(&[][..], |snapshot| list(&snapshot["systemPrompt"]));
        let sections = sections.iter().filter_map(Value::as_str).map(str::trim).filter(|section| !section.is_empty());
        let sections: Vec<_> = sections.map(|text| Source::whole(text, Kind::Prompt, prompt_label(text))).collect();
        for text in system.iter().filter_map(|block| block["text"].as_str()) {
            self.items.extend(split(text, sections.iter(), &|gap| (Kind::Prompt, prompt_label(gap))));
        }
    }

    fn add_tool(&mut self, tool: &Value) {
        let name = tool["name"].as_str().unwrap_or_default();
        self.remove_tool(name);
        let description = tool["description"].as_str().unwrap_or_default();
        self.tools.push(Item {
            // The model gets the declaration without the spaces.
            tokens: tokens_of(tool.to_string().chars().count()),
            ..Item::new(
                Kind::Tools,
                Label::new(name).with_detail(description),
                tool_text(description, &tool["input_schema"]),
            )
        });
    }

    fn remove_tool(&mut self, name: &str) {
        self.tools.retain(|tool| tool.label.name != name);
    }

    fn add_message(&mut self, message: Message, tools: &[Value]) {
        let Message { role, content, is_summary, thinking } = message;
        let hidden = content.iter().filter(|block| is_hidden(block)).count();
        for block in &content {
            let text = block["text"].as_str().unwrap_or_default();
            match block["type"].as_str().unwrap_or_default() {
                "text" if is_summary => self.add(Kind::Talk, Label::of_role("summary"), text),
                "text" if role == "assistant" => self.add(Kind::Talk, Label::of_role("assistant"), text),
                "text" => self.add_text(&role, text),
                _ if is_hidden(block) => {
                    let signature = block["signature"].as_str().or(block["data"].as_str()).unwrap_or_default().len();
                    let tokens = thinking.map_or_else(
                        || tokens_of(signature * 4 / SIGNATURE_CHARACTERS_PER_TOKEN),
                        |tokens| tokens_of(usize::try_from(tokens).unwrap_or_default() * 4 / hidden),
                    );
                    self.items.push(Item { tokens, ..Item::new(Kind::Talk, Label::of_role("thinking"), "") });
                }
                "thinking" => {
                    self.add(Kind::Talk, Label::of_role("thinking"), block["thinking"].as_str().unwrap_or_default());
                }
                "tool_use" => self.add_call(block),
                "tool_result" => self.add_result(block, tools),
                "image" => self.add_picture(Kind::Talk, Label::of_role("user").with_detail("Picture")),
                "document" => self.add_picture(Kind::Talk, Label::of_role("user").with_detail("Document")),
                "tool_addition" => {
                    let definition = &block["tool"]["definition"];
                    if definition.is_object() {
                        self.add_tool(definition);
                    } else {
                        self.load_tool(&block["tool"]["name"], tools);
                    }
                }
                "tool_removal" => self.remove_tool(block["tool"]["name"].as_str().unwrap_or_default()),
                // Such as the calls that the provider runs itself.
                kind => self.add(Kind::Talk, Label::new(kind.replace('_', " ")), &block.to_string()),
            }
        }
    }

    /// Adds a tool that the request names, but whose text it did not have before.
    fn load_tool(&mut self, name: &Value, tools: &[Value]) {
        if let Some(tool) = tools.iter().find(|tool| tool["name"] == *name) {
            self.add_tool(tool);
        }
    }

    fn add(&mut self, kind: Kind, label: Label, text: &str) {
        if !text.trim().is_empty() {
            self.items.push(Item::new(kind, label, text));
        }
    }

    fn add_picture(&mut self, kind: Kind, label: Label) {
        self.items.push(Item { tokens: tokens_of(PICTURE_CHARACTERS), ..Item::new(kind, label, "") });
    }

    /// A text that is not of the model: words of the user, or something that Claude Code added.
    fn add_text(&mut self, role: &str, text: &str) {
        let bare = without_frame(text);
        if let Some(source) = self.sources.get(bare) {
            self.items.extend(source.items());
        } else if text.starts_with("This session is being continued from a previous conversation") {
            self.add(Kind::Talk, Label::of_role("summary"), text);
        } else if role == "system" || text.starts_with(OPEN) {
            let unknown = |_: &str| (Kind::Talk, Label::new(UNKNOWN));
            self.items.extend(split(bare, self.sources.values(), &unknown));
        } else if NOTES.iter().any(|note| text.starts_with(note)) {
            self.add(Kind::Talk, Label::new(UNKNOWN), text);
        } else {
            self.add(Kind::Talk, Label::of_role("user"), text);
        }
    }

    fn add_call(&mut self, call: &Value) {
        let input = &call["input"];
        let about = input.as_object().and_then(|input| input.values().find_map(Value::as_str)).unwrap_or_default();
        let label = Label::new(call["name"].as_str().unwrap_or_default()).with_detail(about);
        self.calls.insert(call["id"].as_str().unwrap_or_default().to_owned(), label.clone());
        self.add(Kind::Talk, label, &input.to_string());
    }

    fn add_result(&mut self, result: &Value, tools: &[Value]) {
        let id = result["tool_use_id"].as_str().unwrap_or_default();
        let label = self.calls.get(id).cloned().unwrap_or_else(|| Label::new("Result"));
        let mut texts = Vec::new();
        let mut pictures = 0;
        if let Some(text) = result["content"].as_str() {
            texts.push(text);
        }
        for block in list(&result["content"]) {
            match block["type"].as_str().unwrap_or_default() {
                "image" | "document" => pictures += 1,
                "tool_reference" => {
                    texts.extend(block["tool_name"].as_str());
                    self.load_tool(&block["tool_name"], tools);
                }
                _ => texts.extend(block["text"].as_str()),
            }
        }
        let mut item = Item::new(Kind::Results, label, texts.join("\n"));
        item.tokens += tokens_of(pictures * PICTURE_CHARACTERS);
        if item.tokens > 0.0 {
            self.items.push(item);
        }
    }
}

impl Source {
    fn whole(text: &str, kind: Kind, label: Label) -> Self {
        Self { text: text.to_owned(), pieces: vec![(0, kind, label)] }
    }

    fn items(&self) -> impl Iterator<Item = Item> {
        let ends = self.pieces.iter().skip(1).map(|(start, ..)| *start).chain([self.text.len()]);
        self.pieces.iter().zip(ends).filter_map(|((start, kind, label), end)| {
            let text = self.text[*start..end].trim();
            (!text.is_empty()).then(|| Item::new(*kind, label.clone(), text))
        })
    }
}

/// Finds the known texts in a longer one. `unknown` names what is between them.
fn split<'a>(
    text: &str,
    sources: impl Iterator<Item = &'a Source>,
    unknown: &dyn Fn(&str) -> (Kind, Label),
) -> Vec<Item> {
    let mut found: Vec<(usize, &Source)> =
        sources.filter_map(|source| Some((text.find(source.text.as_str())?, source))).collect();
    // One can be a part of another one. The longer one knows more.
    found.sort_by_key(|(start, source)| (*start, usize::MAX - source.text.len()));
    let mut items = Vec::new();
    let mut end = 0;
    let add_gap = |items: &mut Vec<Item>, gap: &str| {
        let gap = gap.trim();
        if !gap.is_empty() {
            let (kind, label) = unknown(gap);
            items.push(Item::new(kind, label, gap));
        }
    };
    for (start, source) in found {
        if start >= end {
            add_gap(&mut items, &text[end..start]);
            items.extend(source.items());
            end = start + source.text.len();
        }
    }
    add_gap(&mut items, &text[end..]);
    items
}

fn sources(rows: &[Value]) -> HashMap<String, Source> {
    let mut sources = HashMap::new();
    for row in rows {
        for rendered in list(&row["rendered"]) {
            let content = &rendered["content"];
            let text = content.as_str().map_or_else(
                || list(content).iter().filter_map(|block| block["text"].as_str()).collect::<Vec<_>>().join("\n"),
                str::to_owned,
            );
            let text = without_frame(&text);
            if !text.is_empty() {
                let source = Source { text: text.to_owned(), pieces: pieces(&row["attachment"], text) };
                sources.insert(source.text.clone(), source);
            }
        }
    }
    sources
}

/// Where the pieces of an added text begin, and what they are.
fn pieces(attachment: &Value, text: &str) -> Vec<(usize, Kind, Label)> {
    let name = attachment["type"].as_str().unwrap_or_default();
    let (kind, found) = match name {
        "instructions" => (Kind::Files, files_in(attachment, text)),
        "skill_listing" => (Kind::Skills, skills_in(attachment, text)),
        "nested_memory" => {
            let path = attachment["path"].as_str().unwrap_or(INTRODUCTION);
            return vec![(0, Kind::Files, Label::new(path))];
        }
        "invoked_skills" => (Kind::Skills, Vec::new()),
        "deferred_tools_delta" => return vec![(0, Kind::Tools, Label::new("Tools that load on demand"))],
        "agent_listing_delta"
        | "auto_mode"
        | "date"
        | "environment"
        | "mcp_instructions_delta"
        | "model"
        | "remote_session_change"
        | "session_context" => (Kind::Prompt, Vec::new()),
        "queued_command" if attachment["origin"]["kind"].as_str().is_none_or(|kind| kind == "human") => {
            return vec![(0, Kind::Talk, Label::of_role("user"))];
        }
        _ => (Kind::Talk, Vec::new()),
    };
    if found.is_empty() {
        return vec![(0, kind, Label::new(readable(name)))];
    }
    let introduction = (found[0].0 > 0).then(|| (0, Label::new(INTRODUCTION)));
    introduction.into_iter().chain(found).map(|(start, label)| (start, kind, label)).collect()
}

fn files_in(attachment: &Value, text: &str) -> Vec<(usize, Label)> {
    let mut from = 0;
    let paths = list(&attachment["files"]).iter().filter_map(|file| Some((file["path"].as_str()?, file)));
    let found = paths.filter_map(|(path, file)| {
        let start = from + text[from..].find(&format!("Contents of {path}"))?;
        // The file can itself have the words that begin the next one.
        let content = file["content"].as_str().unwrap_or_default().trim();
        from = text[start..].find(content).map_or(start, |place| start + place + content.len());
        Some((start, Label::new(path)))
    });
    found.collect()
}

fn skills_in(attachment: &Value, text: &str) -> Vec<(usize, Label)> {
    let mut from = 0;
    let names = list(&attachment["names"]).iter().filter_map(Value::as_str);
    let found = names.filter_map(|name| {
        let line = format!("- {name}");
        let mut places = text[from..].match_indices(&line).map(|(place, _)| from + place);
        let start = places.find(|place| {
            let (before, after) = (&text[..*place], &text[place + line.len()..]);
            (before.is_empty() || before.ends_with('\n')) && (after.is_empty() || after.starts_with([':', '\n']))
        })?;
        from = start + line.len();
        let about = text[from..].lines().next().unwrap_or_default();
        Some((start, Label::new(name).with_detail(about.trim_start_matches(':').trim())))
    });
    found.collect()
}

/// A section has the name of its heading. The others have only their first words.
fn prompt_label(text: &str) -> Label {
    let first = text.trim_start().lines().next().unwrap_or_default();
    match first.strip_prefix("# ") {
        Some(heading) => Label::new(heading.trim()),
        None => Label::new("Base prompt").with_detail(first),
    }
}

/// `agent_listing_delta` becomes "Agent listing".
fn readable(name: &str) -> String {
    let words = name.trim_end_matches("_delta").replace('_', " ");
    let mut letters = words.chars();
    letters.next().map_or_else(|| UNKNOWN.to_owned(), |first| first.to_uppercase().chain(letters).collect())
}

/// In a message of its own, an added text stands between tags. In a joined one it does not.
fn without_frame(text: &str) -> &str {
    let text = text.trim();
    text.strip_prefix(OPEN).and_then(|text| text.strip_suffix(CLOSE)).unwrap_or(text).trim()
}

fn is_hidden(block: &Value) -> bool {
    match block["type"].as_str() {
        Some("thinking") => block["thinking"].as_str().is_none_or(str::is_empty),
        Some("redacted_thinking") => true,
        _ => false,
    }
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}
