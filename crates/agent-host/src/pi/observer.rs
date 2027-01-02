//! Follows a session of Pi for its terminal, without a host.

use std::{collections::HashSet, path::PathBuf, time::Duration};

use serde_json::{Value, json};

use super::{
    dialogs::is_question,
    events::{Translation, Translator},
    history,
    session::extensions::is_for_bridge,
};
use crate::{entries::Outline, json_line, terminal::Sign};

const STATE_ID: &str = "circus-keeper/state";
const ENTRIES_ID: &str = "circus-keeper/entries";

/// What one line of Pi says.
#[derive(Default)]
pub struct Seen {
    pub signs: Vec<Sign>,
    /// The line answers the observer, so the host must not get it.
    pub is_own: bool,
}

impl Seen {
    fn of_agent(signs: Vec<Sign>) -> Self {
        Self { signs, is_own: false }
    }

    fn own(signs: Vec<Sign>) -> Self {
        Self { signs, is_own: true }
    }
}

pub struct Observer {
    folder: PathBuf,
    translator: Translator,
    /// The IDs of the prompts that Pi did not answer or start yet.
    prompts: HashSet<String>,
    /// Pi can queue a message before it tells that it works, such as when a background command just ended.
    has_queue: bool,
    /// The host stopped the work.
    pub is_stopped: bool,
}

impl Observer {
    pub fn new(folder: PathBuf) -> Self {
        Self {
            translator: Translator::new(folder.clone()),
            folder,
            prompts: HashSet::new(),
            has_queue: false,
            is_stopped: false,
        }
    }

    /// The commands for the title and the stored conversation. Their answers are only for the observer.
    pub fn questions() -> [String; 2] {
        [("get_state", STATE_ID), ("get_entries", ENTRIES_ID)]
            .map(|(command, id)| json!({ "type": command, "id": id }).to_string())
    }

    /// Reads a line for Pi.
    pub fn read_input(&mut self, line: &str) -> Vec<Sign> {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let id = record["id"].as_str().unwrap_or_default().to_owned();
        match record["type"].as_str() {
            Some("prompt") if !is_for_bridge(&record) => {
                self.prompts.insert(id);
                vec![self.accepted()]
            }
            Some("extension_ui_response") => vec![Sign::Answered { id }],
            Some("abort") => {
                self.is_stopped = true;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    pub fn read_output(&mut self, line: &str) -> Seen {
        let Ok(record) = json_line::parse(line) else {
            return Seen::default();
        };
        let signs = match record["type"].as_str().unwrap_or_default() {
            "response" => return self.read_answer(&record),
            "extension_ui_request" => read_question(&record),
            kind => {
                self.follow_messages(kind, &record);
                let mut signs = match self.translator.translate(&record) {
                    Translation::Updates(updates) => updates.into_iter().map(Sign::Update).collect(),
                    Translation::Skipped(_) | Translation::Unknown => Vec::new(),
                };
                // After the updates: between a message and its work, the agent is never idle.
                signs.push(self.accepted());
                signs
            }
        };
        Seen::of_agent(signs)
    }

    fn follow_messages(&mut self, kind: &str, record: &Value) {
        match kind {
            "agent_start" => {
                self.prompts.clear();
                self.is_stopped = false;
            }
            "queue_update" => {
                let queues = [&record["steering"], &record["followUp"]];
                let mut queues = queues.into_iter().filter_map(Value::as_array);
                self.has_queue = queues.any(|queue| !queue.is_empty());
            }
            // Pi does not start again for what is left.
            "agent_settled" => self.has_queue = false,
            _ => {}
        }
    }

    fn accepted(&self) -> Sign {
        Sign::Accepted(self.has_queue || !self.prompts.is_empty())
    }

    fn read_answer(&mut self, record: &Value) -> Seen {
        let data = &record["data"];
        match record["id"].as_str().unwrap_or_default() {
            STATE_ID => {
                let name = &data["sessionName"];
                let title = json!({ "sessionUpdate": "session_info_update", "title": name });
                Seen::own(vec![Sign::Update(title), Sign::Update(self.translator.state())])
            }
            ENTRIES_ID => {
                let mut stored = Translator::new(self.folder.clone());
                let entries = data["entries"].as_array().map_or(&[][..], Vec::as_slice);
                let outlines: Vec<_> = entries.iter().map(Outline::of).collect();
                let mut replay = history::Replay::new(&outlines, &data["leafId"]);
                let updates = entries.iter().flat_map(|entry| replay.take(&mut stored, entry));
                Seen::own(vec![Sign::History(updates.collect())])
            }
            // The start of the work follows.
            _ if data["disposition"] == "started" => Seen::default(),
            id if self.prompts.remove(id) => Seen::of_agent(vec![self.accepted()]),
            _ => Seen::default(),
        }
    }
}

fn read_question(record: &Value) -> Vec<Sign> {
    if !is_question(record["method"].as_str().unwrap_or_default()) {
        return Vec::new();
    }
    vec![Sign::Asked {
        id: record["id"].as_str().unwrap_or_default().to_owned(),
        limit: record["timeout"].as_u64().map(Duration::from_millis),
    }]
}
