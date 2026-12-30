//! The stored entries of a Pi session as ACP v2 updates. Messages and calls have the IDs that the live events gave.
//! The rest gets the ID of its entry, which the events do not have.

use std::collections::{HashMap, HashSet};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

use super::{
    content::plain_text,
    events::{Translator, completed_compaction, extension_message},
};
use crate::convert::meta::{FIRST_KEPT, TIME, add_meta};

const BRANCH_SUMMARY: &str = "branch_summary";

/// The updates of the active branch. Reads the other branches too, because messages of one time get numbers.
pub fn replay(translator: &mut Translator, entries: &[Value], leaf: &Value) -> Vec<Value> {
    let active = active_branch(entries, leaf);
    let mut updates = Vec::new();
    // The active entries until now, with the message or call that each one shows.
    let mut shown = Vec::new();
    for entry in entries {
        let mut converted = convert(translator, entry);
        if let Some(id) = entry["id"].as_str().filter(|id| active.contains(id)) {
            for update in &mut converted {
                add_meta(update, TIME, &entry["timestamp"]);
            }
            if entry["type"] == "compaction" {
                add_meta(&mut converted[0], FIRST_KEPT, &first_kept(&shown, &entry["firstKeptEntryId"]));
            }
            shown.push((id, message_of(entry, &converted)));
            updates.extend(converted);
        }
    }
    translator.take_lost_cursors(usize::MAX, &active);
    updates
}

/// The ID of the message or call that a user message, an answer or a result shows first. The ID of other messages can
/// be different live.
fn message_of(entry: &Value, updates: &[Value]) -> Value {
    let update = if entry["type"] == "message" { updates.first() } else { None };
    let ids = update.map(|update| [&update["messageId"], &update["toolCallId"]]);
    ids.into_iter().flatten().find(|id| id.is_string()).cloned().unwrap_or_default()
}

/// The first message from this entry on. The entry itself can show nothing, such as a change of the model.
fn first_kept(shown: &[(&str, Value)], entry: &Value) -> Value {
    let kept = shown.iter().skip_while(|(id, _)| entry != id);
    kept.map(|(_, message)| message).find(|message| !message.is_null()).cloned().unwrap_or_default()
}

/// The first message that the last compaction with this first entry kept. The event of a compaction names only the entry.
pub fn kept_message(mut empty: Translator, entries: &[Value], leaf: &Value, first_entry: &str) -> Option<Value> {
    let stored = entries.iter().rfind(|entry| entry["firstKeptEntryId"] == first_entry)?;
    let id = compaction_id(stored);
    let updates = replay(&mut empty, entries, leaf);
    let update = updates.iter().find(|update| update["compactionId"] == *id)?;
    update["_meta"].get(FIRST_KEPT).cloned()
}

fn compaction_id(entry: &Value) -> String {
    format!("compaction-{}", entry["id"].as_str().unwrap_or_default())
}

/// Ends the calls without a result after a replay, if the agent does not work on them any more.
pub fn end_open_calls(translator: &mut Translator, entries: &[Value]) -> Vec<Value> {
    let end = entries.last().map(|entry| &entry["timestamp"]);
    let mut cancelled = translator.cancel_open_calls();
    for update in &mut cancelled {
        add_meta(update, TIME, end.unwrap_or(&Value::Null));
    }
    cancelled
}

/// The cursors of the user messages that Pi stored since the last call.
pub fn new_cursors(translator: &mut Translator, entries: &[Value]) -> Vec<Value> {
    entries
        .iter()
        .filter(|entry| entry["message"]["role"] == "user")
        .filter_map(|entry| translator.cursor(entry))
        .collect()
}

/// The cursor after the work that Pi just ended, if it had an answer.
pub fn end_cursor(translator: &mut Translator, leaf: &Value) -> Option<Value> {
    translator.end_cursor(leaf.as_str()?)
}

/// Takes back those of the first `count` cursors whose entries are not in the session any more. `entries` is all that
/// Pi has.
pub fn lost_cursors(translator: &mut Translator, count: usize, entries: &[Value]) -> Vec<Value> {
    let entries = entries.iter().filter_map(|entry| entry["id"].as_str()).collect();
    let lost = translator.take_lost_cursors(count, &entries).into_iter();
    lost.map(|cursor| json!({ "sessionUpdate": "cursor_update", "cursorId": cursor, "capabilities": null })).collect()
}

/// Every branch of the session, for `_app.circus/session/tree`.
pub fn tree(entries: &[Value], leaf: &Value) -> Value {
    let nodes: Vec<_> = entries
        .iter()
        .map(|entry| {
            let message = &entry["message"];
            let mut node = json!({
                "id": entry["id"],
                "parentId": entry["parentId"],
                "timestamp": entry["timestamp"],
                "type": entry["type"],
            });
            if let Some(role) = message["role"].as_str() {
                node["role"] = role.into();
            }
            // The system prompt is long, and it is not a part of the conversation.
            let text = plain_text(&message["content"]);
            if message["role"] != "system" && !text.is_empty() {
                node["text"] = text.into();
            }
            node
        })
        .collect();
    json!({ "nodes": nodes, "leafId": leaf })
}

pub fn shell_start(id: &str, command: &str, folder: &str) -> Value {
    json!({
        "sessionUpdate": "terminal_update",
        "terminalId": id,
        "command": command,
        "cwd": folder,
    })
}

pub fn shell_output(id: &str, output: &str) -> Value {
    json!({
        "sessionUpdate": "terminal_output_chunk",
        "terminalId": id,
        "data": STANDARD.encode(output),
    })
}

pub fn shell_end(id: &str, exit_code: &Value) -> Value {
    json!({
        "sessionUpdate": "terminal_update",
        "terminalId": id,
        "exitStatus": { "exitCode": exit_code },
    })
}

pub fn active_entries<'a>(entries: &'a [Value], leaf: &'a Value) -> impl Iterator<Item = &'a Value> {
    let active = active_branch(entries, leaf);
    entries.iter().filter(move |entry| entry["id"].as_str().is_some_and(|id| active.contains(id)))
}

fn active_branch<'a>(entries: &'a [Value], leaf: &'a Value) -> HashSet<&'a str> {
    let parents: HashMap<_, _> =
        entries.iter().filter_map(|entry| Some((entry["id"].as_str()?, entry["parentId"].as_str()))).collect();
    let mut branch = HashSet::new();
    let mut next = leaf.as_str();
    while let Some(id) = next {
        // A broken file could have a loop.
        if !branch.insert(id) {
            break;
        }
        next = parents.get(id).copied().flatten();
    }
    branch
}

fn convert(translator: &mut Translator, entry: &Value) -> Vec<Value> {
    match entry["type"].as_str().unwrap_or_default() {
        "message" if entry["message"]["role"] == "user" => {
            let message = translator.user_message(&entry["message"]);
            [message].into_iter().chain(translator.cursor(entry)).collect()
        }
        "message" => convert_message(translator, entry),
        "custom_message" => translator.custom_message(entry).into_iter().collect(),
        "compaction" => {
            let summary = entry["summary"].as_str().unwrap_or_default();
            vec![completed_compaction(&compaction_id(entry), summary, &entry["tokensBefore"])]
        }
        "branch_summary" => {
            let id = format!("branch-{}", entry["id"].as_str().unwrap_or_default());
            vec![extension_message(&id, &entry["summary"], &BRANCH_SUMMARY.into())]
        }
        "custom" => {
            translator.custom_entry(entry);
            Vec::new()
        }
        // Settings, labels and the data of extensions are not a part of the conversation.
        _ => Vec::new(),
    }
}

fn convert_message(translator: &mut Translator, entry: &Value) -> Vec<Value> {
    let message = &entry["message"];
    match message["role"].as_str().unwrap_or_default() {
        "assistant" => {
            let mut updates = translator.assistant_message(message);
            // After a call the work goes on.
            if message["stopReason"] != "toolUse" {
                updates.extend(entry["id"].as_str().and_then(|id| translator.end_cursor(id)));
            }
            updates
        }
        "toolResult" => vec![translator.call_result(message)],
        "custom" => translator.custom_message(message).into_iter().collect(),
        "bashExecution" => {
            let id = format!("shell-{}", entry["id"].as_str().unwrap_or_default());
            vec![
                json!({
                    "sessionUpdate": "terminal_update",
                    "terminalId": id,
                    "command": message["command"],
                    "output": { "data": STANDARD.encode(message["output"].as_str().unwrap_or_default()) },
                }),
                shell_end(&id, &message["exitCode"]),
            ]
        }
        _ => Vec::new(),
    }
}
