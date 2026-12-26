//! Messages to the ACP v1 process and the journal lines of both directions.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::{
    agent_process::AgentProcess,
    journal::{AgentLog, Direction, Entry},
};

pub struct Wire {
    process: Arc<AgentProcess>,
    log: AgentLog,
    next_id: u64,
}

impl Wire {
    pub fn new(process: Arc<AgentProcess>, log: AgentLog) -> Self {
        Self {
            process,
            log,
            next_id: 1,
        }
    }

    /// The ID of the next request. A former host used the ones before it.
    pub fn next_id(&self) -> u64 {
        self.next_id
    }

    pub fn continue_at(&mut self, id: u64) {
        self.next_id = self.next_id.max(id);
    }

    /// Sends a request. Returns its ID and its journal line.
    pub fn request(
        &mut self,
        method: &str,
        params: &Value,
        cause: Option<usize>,
    ) -> (u64, Option<usize>) {
        let id = self.next_id;
        self.next_id += 1;
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        (id, self.send(message, cause))
    }

    pub fn notify(&self, method: &str, params: &Value, cause: Option<usize>) {
        let message = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        self.send(message, cause);
    }

    pub fn send(&self, message: Value, cause: Option<usize>) -> Option<usize> {
        let line = message.to_string();
        let seq = self.log.add(&Entry {
            cause,
            ..self.entry(Direction::ToAgent, message)
        });
        // An error means that the process is stopping. Its end answers everything that is open.
        let _ = self.process.write_line(&line);
        seq
    }

    /// Writes a message of the agent to the journal. `cause` is the request that it answers.
    pub fn received(&self, message: Value, cause: Option<usize>) -> Option<usize> {
        self.log.add(&Entry {
            cause,
            ..self.entry(Direction::FromAgent, message)
        })
    }

    pub fn skipped(&self, message: Value, reason: &str) {
        self.log.add(&Entry {
            skipped: Some(reason.to_owned()),
            ..self.entry(Direction::FromAgent, message)
        });
    }

    pub fn unknown(&self, message: Value) {
        self.log.add(&Entry {
            problems: vec!["The converter does not know this message".to_owned()],
            ..self.entry(Direction::FromAgent, message)
        });
    }

    fn entry(&self, direction: Direction, message: Value) -> Entry {
        Entry {
            session: message["params"]["sessionId"].as_str().map(str::to_owned),
            native: Some(message),
            ..self.log.entry(direction)
        }
    }
}
