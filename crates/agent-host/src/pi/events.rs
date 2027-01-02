//! Events of a Pi session as ACP v2 updates. No input or output: the same events always give the same updates.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

use super::{
    content::{MessageIds, MessageKind, to_blocks, to_user_blocks},
    limits, tools,
};
use crate::convert::{
    meta::{COMPACTION_REASON, COST, CUSTOM_TYPE, DURATION, FROM_EXTENSION, PARENT_CALL, TOKENS_BEFORE, add_meta},
    notice,
    sink::INTERNAL_ERROR,
    text_block,
};

/// What the ID of the cursor after an answer starts with. The rest is an entry. The ID of a cursor before a message of the
/// user is only its entry.
pub const AFTER_ENTRY: &str = "after:";
/// The reason of a compaction that something asked for: the user or an extension.
pub const MANUAL: &str = "manual";
const HIDDEN_MESSAGE: &str = "The extension hides this message";
/// The bridge stores an entry of this type before each message that an extension writes in the name of the user.
const EXTENSION_MESSAGE: &str = "circus:extension-message";

/// What one record of Pi means for the interface.
#[derive(Debug, PartialEq)]
pub enum Translation {
    Updates(Vec<Value>),
    /// The record adds nothing to the updates. The text says why.
    Skipped(&'static str),
    /// Pi has a record that the converter was not written for.
    Unknown,
}

impl From<Value> for Translation {
    fn from(update: Value) -> Self {
        Self::Updates(vec![update])
    }
}

pub struct Translator {
    folder: PathBuf,
    /// Whether Pi can go back to a message of the user.
    rewinds: bool,
    ids: MessageIds,
    agent_works: bool,
    /// The run ended, but Pi did not settle yet: it can still retry or compact, and its extensions finish their work.
    settles: bool,
    compacts: bool,
    /// The assistant message that Pi streams now, or the last one.
    current_message: String,
    /// The text of each block that the interface already has.
    streamed: HashMap<u64, String>,
    /// How the last model call ended. The session gets idle with this reason. Empty before the first work.
    last_stop: Value,
    /// The call that each block of the current message writes.
    written_calls: HashMap<u64, String>,
    /// Calls without an end, in no order.
    open_calls: HashSet<String>,
    call_paths: HashMap<String, String>,
    /// The last message of the agent since the last one of the user, if the interface has it.
    last_answer: Option<String>,
    /// User messages without a cursor, in their order. Pi stores a message only after its events.
    without_cursor: VecDeque<String>,
    /// The cursors that the interface can use, in their order, with the stored entry of each.
    cursors: Vec<(String, String)>,
    /// The times of the next user messages that extensions wrote.
    from_extensions: HashSet<u64>,
    /// The compaction that runs now, or the last one.
    compaction: String,
    /// The terminals that Pi runs in the background. Nothing if the host does not know them.
    background: Option<Vec<String>>,
}

impl Translator {
    pub fn new(folder: PathBuf) -> Self {
        Self {
            rewinds: false,
            folder,
            ids: MessageIds::default(),
            agent_works: false,
            settles: false,
            compacts: false,
            current_message: String::new(),
            streamed: HashMap::new(),
            last_stop: Value::Null,
            written_calls: HashMap::new(),
            open_calls: HashSet::new(),
            call_paths: HashMap::new(),
            last_answer: None,
            without_cursor: VecDeque::new(),
            cursors: Vec::new(),
            from_extensions: HashSet::new(),
            compaction: String::new(),
            background: None,
        }
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    pub fn set_rewinds(&mut self, rewinds: bool) {
        self.rewinds = rewinds;
    }

    /// The paths of the next calls start in this folder.
    pub fn move_to(&mut self, folder: PathBuf) {
        self.folder = folder;
    }

    pub fn translate(&mut self, event: &Value) -> Translation {
        use Translation::{Skipped, Unknown, Updates};

        match event["type"].as_str().unwrap_or_default() {
            "agent_start" => self.start(),
            "agent_settled" => Updates(self.settle(event)),
            "message_start" => self.start_message(&event["message"]),
            "message_update" => self.update_message(&event["assistantMessageEvent"]),
            "message_end" => self.end_message(&event["message"]),
            "tool_execution_start" => self.start_call(event).into(),
            "tool_execution_update" => tools::with_output(text(&event["toolCallId"]), &event["partialResult"]).into(),
            "tool_execution_end" => self.end_call(event).into(),
            "compaction_start" => Updates(self.start_compaction(event)),
            "compaction_end" => Updates(self.end_compaction(event)),
            "auto_retry_start" | "summarization_retry_scheduled" => retry_notice(event).into(),
            "auto_retry_end" if event["success"] == false => {
                notice("error", "Pi stopped trying again", event["finalError"].as_str()).into()
            }
            "extension_error" => notice(
                "error",
                &format!("Extension failed: {}", text(&event["extensionPath"])),
                event["error"].as_str(),
            )
            .into(),
            "session_info_changed" => json!({ "sessionUpdate": "session_info_update", "title": event["name"] }).into(),
            "auto_retry_end" => Skipped("The next answer shows that the retry worked"),
            "summarization_retry_attempt_start" | "summarization_retry_finished" => {
                Skipped("The notice about the retry and the end of the compaction say this")
            }
            "turn_start" | "turn_end" => Skipped("ACP has no model turns, only the work of the session"),
            "agent_end" => {
                self.settles = true;
                Skipped("Pi can still retry or compact: agent_settled ends the work")
            }
            "entry_appended" => self.append_entry(&event["entry"]),
            _ => Unknown,
        }
    }

    /// Returns whether this is news.
    pub fn set_background(&mut self, terminals: Vec<String>) -> bool {
        let is_news = self.background.as_ref() != Some(&terminals);
        self.background = Some(terminals);
        is_news
    }

    /// A translator for the same Pi that knows nothing of the conversation.
    pub fn empty(&self) -> Self {
        Self { rewinds: self.rewinds, ..Self::new(self.folder.clone()) }
    }

    /// Starts the conversation again. What runs in the background is not a part of it.
    pub fn restart(&mut self) -> Self {
        let mut new = self.empty();
        new.background = self.background.take();
        new
    }

    pub fn is_running(&self) -> bool {
        self.agent_works || self.compacts
    }

    /// Whether Pi compacts the conversation now. It refuses a prompt then.
    pub fn compacts(&self) -> bool {
        self.compacts
    }

    /// The ID of the compaction that runs now, or of the last one.
    pub fn compaction(&self) -> &str {
        &self.compaction
    }

    /// Whether a prompt is safe in Pi now. While Pi settles, it puts a prompt aside without an answer, and loses it if
    /// an extension starts a compaction in that time.
    pub fn takes_prompts(&self) -> bool {
        !self.settles && !self.compacts
    }

    /// The state that the interface must know now, with the reason of the last stop if the session is idle.
    pub fn state(&self) -> Value {
        let is_running = self.is_running();
        let mut state =
            json!({ "sessionUpdate": "state_update", "state": if is_running { "running" } else { "idle" } });
        if !is_running {
            merge(&mut state, &self.last_stop);
        }
        // ACP wants the complete list in every state.
        if let Some(terminals) = &self.background {
            let list = terminals.iter().map(|id| json!({ "type": "terminal", "terminalId": id }));
            state["background"] = list.collect();
        }
        state
    }

    /// The process of Pi is gone: nothing that was open can end by itself.
    pub fn break_off(&mut self, message: &str) -> Vec<Value> {
        if !self.is_running() {
            return Vec::new();
        }
        self.agent_works = false;
        self.compacts = false;
        self.last_stop = error_stop(message);
        let mut updates = self.cancel_open_calls();
        updates.push(self.state());
        updates
    }

    pub fn user_message(&mut self, message: &Value) -> Value {
        let id = self.ids.next(MessageKind::User, message);
        self.last_answer = None;
        self.without_cursor.push_back(id.clone());
        let mut update = json!({
            "sessionUpdate": "user_message",
            "messageId": id,
            "content": to_user_blocks(&message["content"]),
        });
        // The next message can have the same time.
        if message["timestamp"].as_u64().is_some_and(|time| self.from_extensions.remove(&time)) {
            add_meta(&mut update, FROM_EXTENSION, &true.into());
        }
        update
    }

    /// Takes data that an extension stored in the session.
    pub fn custom_entry(&mut self, entry: &Value) {
        if entry["customType"] == EXTENSION_MESSAGE {
            self.from_extensions.extend(entry["data"]["timestamp"].as_u64());
        }
    }

    /// Pi went back to a place before some messages. Their cursors must not come any more. `entries` is what is left.
    pub fn rewind(&mut self, entries: &HashSet<&str>) {
        self.take_lost_cursors(usize::MAX, entries);
        self.last_answer = None;
        self.without_cursor.clear();
    }

    pub fn count_cursors(&self) -> usize {
        self.cursors.len()
    }

    /// Forgets those of the first `count` cursors whose entries are not in the list, and returns them.
    pub fn take_lost_cursors(&mut self, count: usize, entries: &HashSet<&str>) -> Vec<String> {
        let count = count.min(self.cursors.len());
        let lost = self.cursors.extract_if(..count, |(_, entry)| !entries.contains(entry.as_str()));
        lost.map(|(cursor, _)| cursor).collect()
    }

    pub fn has_message_without_cursor(&self) -> bool {
        !self.without_cursor.is_empty()
    }

    /// Marks the place before the oldest user message without a cursor. A fork from there names the stored entry.
    pub fn cursor(&mut self, entry: Option<&str>) -> Option<Value> {
        let message = self.without_cursor.pop_front()?;
        let id = entry?;
        self.cursors.push((id.to_owned(), id.to_owned()));
        let capabilities = if self.rewinds { json!({ "fork": {}, "rewind": {} }) } else { json!({ "fork": {} }) };
        Some(json!({
            "sessionUpdate": "cursor_update",
            "cursorId": id,
            "anchor": { "type": "user_message", "messageId": message, "position": "before" },
            "capabilities": capabilities,
        }))
    }

    /// The last answer, if the work is over.
    pub fn ended_with(&self) -> Option<&str> {
        self.last_answer.as_deref().filter(|_| !self.is_running())
    }

    /// Marks the place after the last answer, which is also the place after this entry. Pi has no answer to name if
    /// the work ended without one.
    pub fn end_cursor(&mut self, entry: &str) -> Option<Value> {
        let message = self.last_answer.as_ref()?;
        let cursor = format!("{AFTER_ENTRY}{entry}");
        // Two requests for the entries can be on their way at once.
        if self.cursors.iter().any(|(known, _)| *known == cursor) {
            return None;
        }
        self.cursors.push((cursor.clone(), entry.to_owned()));
        Some(json!({
            "sessionUpdate": "cursor_update",
            "cursorId": cursor,
            "anchor": { "type": "agent_message", "messageId": message, "position": "after" },
            "capabilities": { "fork": {} },
        }))
    }

    /// A message of an extension. One that Pi hides from the user has no update.
    pub fn custom_message(&mut self, message: &Value) -> Option<Value> {
        // A stored entry has its own time, some moments after the one in the event.
        let id = match message["id"].as_str() {
            Some(entry) => format!("x-{entry}"),
            None => self.ids.next(MessageKind::Custom, message),
        };
        (message["display"] == true).then(|| extension_message(&id, &message["content"], &message["customType"]))
    }

    /// A complete assistant message, for a replay.
    pub fn assistant_message(&mut self, message: &Value) -> Vec<Value> {
        let id = self.ids.next(MessageKind::Assistant, message);
        self.current_message.clone_from(&id);
        let blocks = message["content"].as_array().into_iter().flatten();
        let mut updates = Vec::new();
        for (index, block) in (0..).zip(blocks) {
            match text(&block["type"]) {
                // A cancelled answer keeps empty blocks. The live updates never showed them.
                "text" if text(&block["text"]).is_empty() => {}
                "thinking" if text(&block["thinking"]).is_empty() => {}
                "text" => {
                    self.last_answer = Some(block_id(&id, index));
                    updates.push(whole_block("agent_message", &id, index, &block["text"]));
                }
                "thinking" => {
                    updates.push(whole_block("agent_thought", &id, index, &block["thinking"]));
                }
                "toolCall" => updates.push(self.complete_call(block)),
                _ => {}
            }
        }
        updates
    }

    /// A stored message with the result of a call, for a replay.
    pub fn call_result(&mut self, message: &Value) -> Value {
        let id = text(&message["toolCallId"]);
        self.open_calls.remove(id);
        tools::finished(id, message, message["isError"] == true, self.call_paths.get(id).map(String::as_str))
    }

    /// Ends the calls that got no result, such as after a cancelled answer.
    pub fn cancel_open_calls(&mut self) -> Vec<Value> {
        let mut open: Vec<_> = self.open_calls.drain().collect();
        open.sort();
        open.iter().map(|id| tools::with_status(id, "cancelled")).collect()
    }

    /// An extension can store a message without the events of a message.
    fn append_entry(&mut self, entry: &Value) -> Translation {
        match text(&entry["type"]) {
            "custom_message" => self.custom_message(entry).map_or(Translation::Skipped(HIDDEN_MESSAGE), Into::into),
            "custom" => {
                self.custom_entry(entry);
                Translation::Skipped("An extension stored data of its own")
            }
            _ => Translation::Skipped("The events already gave the content of this entry"),
        }
    }

    fn start(&mut self) -> Translation {
        self.settles = false;
        if self.agent_works {
            return Translation::Skipped("The session already runs: Pi continues after a retry");
        }
        self.agent_works = true;
        self.last_stop = end_turn();
        self.state().into()
    }

    fn settle(&mut self, event: &Value) -> Vec<Value> {
        self.agent_works = false;
        self.settles = false;
        if event["aborted"] == true {
            self.last_stop = json!({ "stopReason": "cancelled" });
        }
        let mut updates = self.cancel_open_calls();
        updates.push(self.state());
        updates
    }

    fn start_message(&mut self, message: &Value) -> Translation {
        use Translation::Skipped;

        match text(&message["role"]) {
            "user" => self.user_message(message).into(),
            "assistant" => {
                self.current_message = self.ids.next(MessageKind::Assistant, message);
                self.streamed.clear();
                self.written_calls.clear();
                Skipped("The message gets visible with its first text, thought or call")
            }
            "custom" => self.custom_message(message).map_or(Skipped(HIDDEN_MESSAGE), Into::into),
            "toolResult" => Skipped("The end of the call already gave this result"),
            "system" => Skipped("The system prompt is not a part of the conversation"),
            _ => Translation::Unknown,
        }
    }

    fn update_message(&mut self, event: &Value) -> Translation {
        use Translation::Skipped;

        match text(&event["type"]) {
            "text_delta" => {
                self.last_answer = Some(block_id(&self.current_message, block_index(event)));
                self.append("agent_message_chunk", event).into()
            }
            "thinking_delta" => self.append("agent_thought_chunk", event).into(),
            "text_end" => {
                self.last_answer = Some(block_id(&self.current_message, block_index(event)));
                self.complete("agent_message", event)
            }
            "thinking_end" => self.complete("agent_thought", event),
            "toolcall_start" => {
                let id = text(&event["id"]);
                self.open_calls.insert(id.to_owned());
                self.written_calls.insert(block_index(event), id.to_owned());
                tools::announced(id, text(&event["toolName"])).into()
            }
            "toolcall_end" => self.complete_call(&event["toolCall"]).into(),
            "toolcall_delta" => match self.written_calls.get(&block_index(event)) {
                Some(id) => tools::input_chunk(id, text(&event["delta"])).into(),
                None => Skipped("Pi did not announce this call: its arguments come with toolcall_end"),
            },
            "start" | "text_start" | "thinking_start" => Skipped("The block gets visible with its first text"),
            "done" | "error" => Skipped("message_end follows with the same content"),
            _ => Translation::Unknown,
        }
    }

    fn append(&mut self, update: &str, event: &Value) -> Value {
        let index = block_index(event);
        let delta = text(&event["delta"]);
        self.streamed.entry(index).or_default().push_str(delta);
        json!({
            "sessionUpdate": update,
            "messageId": block_id(&self.current_message, index),
            "content": text_block(delta),
        })
    }

    fn complete(&mut self, update: &str, event: &Value) -> Translation {
        let index = block_index(event);
        let content = text(&event["content"]);
        if self.streamed.get(&index).map_or("", String::as_str) == content {
            return Translation::Skipped("The interface already has the complete text");
        }
        whole_block(update, &self.current_message, index, &event["content"]).into()
    }

    fn end_message(&mut self, message: &Value) -> Translation {
        if message["role"] != "assistant" {
            return Translation::Skipped("message_start already gave this message");
        }
        self.last_stop = match text(&message["stopReason"]) {
            "length" => json!({ "stopReason": "max_tokens" }),
            "aborted" => json!({ "stopReason": "cancelled" }),
            "error" => match limits::used_up(message) {
                Some(error) => json!({ "stopReason": "error", "error": error }),
                None => error_stop(message["errorMessage"].as_str().unwrap_or("The model call failed")),
            },
            _ => end_turn(),
        };
        if message["usage"]["totalTokens"].as_u64().unwrap_or_default() == 0 {
            return Translation::Skipped("The model call used no tokens");
        }
        let mut update = json!({
            "sessionUpdate": "token_usage",
            "model": format!("{}/{}", text(&message["provider"]), text(&message["model"])),
            "usage": token_counts(&message["usage"]),
        });
        if let Some(cost) = message["usage"]["cost"]["total"].as_f64() {
            update["_meta"] = json!({ COST: { "amount": cost, "currency": "USD" } });
        }
        update.into()
    }

    fn complete_call(&mut self, call: &Value) -> Value {
        self.know_call(text(&call["id"]), text(&call["name"]), &call["arguments"])
    }

    fn know_call(&mut self, id: &str, name: &str, arguments: &Value) -> Value {
        self.open_calls.insert(id.to_owned());
        if let Some(path) = tools::file_path(arguments, &self.folder) {
            self.call_paths.insert(id.to_owned(), path);
        }
        tools::with_arguments(id, name, arguments, &self.folder)
    }

    fn start_call(&mut self, event: &Value) -> Value {
        let id = text(&event["toolCallId"]);
        let mut update = if self.open_calls.contains(id) {
            tools::with_status(id, "in_progress")
        } else {
            // A tool can call another tool. The model did not write such a call, so no message announced it.
            let mut update = self.know_call(id, text(&event["toolName"]), &event["args"]);
            update["status"] = "in_progress".into();
            update
        };
        add_meta(&mut update, PARENT_CALL, &event["parentToolCallId"]);
        update
    }

    fn end_call(&mut self, event: &Value) -> Value {
        let id = text(&event["toolCallId"]);
        self.open_calls.remove(id);
        let mut update = tools::finished(
            id,
            &event["result"],
            event["isError"] == true,
            self.call_paths.get(id).map(String::as_str),
        );
        add_meta(&mut update, DURATION, &event["durationMs"]);
        update
    }

    fn start_compaction(&mut self, event: &Value) -> Vec<Value> {
        let was_running = self.is_running();
        self.compacts = true;
        // The next host can read this event again, and the ID has to stay the same.
        self.compaction = self.ids.unique(format!("compaction-{}", self.current_message));
        let mut update = json!({
            "sessionUpdate": "compaction_update",
            "compactionId": self.compaction,
            "status": "in_progress",
        });
        // Pi says `manual` for an extension too. The session knows whether the user asked.
        if event["reason"] != MANUAL {
            add_meta(&mut update, COMPACTION_REASON, &event["reason"]);
        }
        let mut updates = vec![update];
        if !was_running {
            updates.insert(0, self.state());
        }
        updates
    }

    fn end_compaction(&mut self, event: &Value) -> Vec<Value> {
        self.compacts = false;
        let id = &self.compaction;
        let mut updates = Vec::new();
        if let Some(summary) = event["result"]["summary"].as_str() {
            updates.push(completed_compaction(id, summary, &event["result"]["tokensBefore"]));
        } else {
            let mut update = json!({
                "sessionUpdate": "compaction_update",
                "compactionId": id,
                "status": if event["aborted"] == true { "cancelled" } else { "failed" },
            });
            if let Some(error) = event["errorMessage"].as_str() {
                update["error"] = error.into();
            }
            updates.push(update);
        }

        if !self.is_running() {
            // A compaction ends no work. With a reason, this rest counts as the end of a turn and extensions remind the
            // agent, but the one that compacted lets it go on only after this.
            self.last_stop = if event["aborted"] == true { json!({ "stopReason": "cancelled" }) } else { Value::Null };
            updates.push(self.state());
        }
        updates
    }
}

pub fn completed_compaction(id: &str, summary: &str, tokens_before: &Value) -> Value {
    let mut update = json!({
        "sessionUpdate": "compaction_update",
        "compactionId": id,
        "status": "completed",
        "summary": [text_block(summary)],
    });
    add_meta(&mut update, TOKENS_BEFORE, tokens_before);
    update
}

pub fn extension_message(id: &str, content: &Value, custom_type: &Value) -> Value {
    json!({
        "sessionUpdate": "agent_message",
        "messageId": id,
        "content": to_blocks(content),
        "_meta": { CUSTOM_TYPE: custom_type },
    })
}

/// Token counts of one call or of a whole session. Pi counts the cache apart from the input, ACP counts it as input.
pub fn token_counts(usage: &Value) -> Value {
    let count = |name: &str| usage[name].as_u64().unwrap_or_default();
    let mut counts = json!({
        "totalTokens": usage["totalTokens"].as_u64().unwrap_or_else(|| count("total")),
        "inputTokens": count("input") + count("cacheRead") + count("cacheWrite"),
        "outputTokens": count("output"),
        "cachedReadTokens": count("cacheRead"),
        "cachedWriteTokens": count("cacheWrite"),
    });
    if let Some(thought) = usage["reasoning"].as_u64() {
        counts["thoughtTokens"] = thought.into();
    }
    counts
}

fn block_index(event: &Value) -> u64 {
    event["contentIndex"].as_u64().unwrap_or_default()
}

fn whole_block(update: &str, message: &str, index: u64, content: &Value) -> Value {
    json!({
        "sessionUpdate": update,
        "messageId": block_id(message, index),
        "content": [text_block(text(content))],
    })
}

fn block_id(message: &str, index: u64) -> String {
    format!("{message}/{index}")
}

fn retry_notice(event: &Value) -> Value {
    let title = format!(
        "Trying again in {} s, {} of {}",
        event["delayMs"].as_u64().unwrap_or_default().div_ceil(1000),
        event["attempt"],
        event["maxAttempts"]
    );
    notice("warning", &title, event["errorMessage"].as_str())
}

fn end_turn() -> Value {
    json!({ "stopReason": "end_turn" })
}

fn error_stop(message: &str) -> Value {
    json!({ "stopReason": "error", "error": { "code": INTERNAL_ERROR, "message": message } })
}

fn merge(target: &mut Value, fields: &Value) {
    for (name, value) in fields.as_object().into_iter().flatten() {
        target[name] = value.clone();
    }
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rest_after_a_compaction_is_not_the_end_of_a_turn() {
        let end = json!({ "type": "compaction_end", "result": { "summary": "All", "tokensBefore": 1 } });
        let (start, settled) = (json!({ "type": "agent_start" }), json!({ "type": "agent_settled" }));
        let compacts = json!({ "type": "compaction_start", "reason": "manual" });
        // An extension compacts when the agent settles, and Pi can tell of either first.
        for events in [[&start, &settled, &compacts, &end], [&start, &compacts, &settled, &end]] {
            let mut translator = Translator::new(PathBuf::new());
            let mut last = Value::Null;
            for event in events {
                if let Translation::Updates(updates) = translator.translate(event) {
                    last = updates.last().cloned().unwrap_or(last);
                }
            }
            assert_eq!(last, json!({ "sessionUpdate": "state_update", "state": "idle" }));
        }
    }

    #[test]
    fn automatic_compaction_tells_its_reason_and_a_manual_one_does_not_name_the_user() {
        let reason = |event: Value| {
            let Translation::Updates(updates) = Translator::new(PathBuf::new()).translate(&event) else {
                panic!("a compaction has updates");
            };
            updates.last().unwrap()["_meta"][COMPACTION_REASON].clone()
        };
        let start = |reason: &str| json!({ "type": "compaction_start", "reason": reason });
        assert_eq!(reason(start("threshold")), "threshold");
        assert_eq!(reason(start("overflow")), "overflow");
        assert_eq!(reason(start("manual")), Value::Null);
        assert_eq!(reason(json!({ "type": "compaction_start" })), Value::Null);
    }
}
