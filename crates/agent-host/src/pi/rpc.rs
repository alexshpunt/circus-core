//! Commands to one Pi process and the answers to them. Writes every record to the journal.

use std::{
    collections::HashMap,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::Result;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::{
    agent_process::AgentProcess,
    convert::sink::{AUTH_REQUIRED, Failure, Outcome},
    journal::{AgentLog, Direction, Entry},
};

pub struct Rpc {
    process: AgentProcess,
    log: AgentLog,
    session: String,
    /// Makes the IDs differ from those of a former host. Pi can still answer its commands.
    host: Uuid,
    next_id: AtomicU64,
    /// Commands without an answer, by their ID.
    calls: Mutex<HashMap<String, Call>>,
}

struct Call {
    /// The journal line of the command.
    seq: Option<usize>,
    done: Option<oneshot::Sender<Answer>>,
    /// The journal gets only the number of the entries.
    is_brief: bool,
}

/// The answer to a command and its journal line.
struct Answer {
    record: Value,
    seq: Option<usize>,
}

impl Rpc {
    pub fn new(process: AgentProcess, log: AgentLog, session: String) -> Self {
        Self { process, log, session, host: Uuid::now_v7(), next_id: AtomicU64::new(1), calls: Mutex::default() }
    }

    pub fn process(&self) -> &AgentProcess {
        &self.process
    }

    pub fn new_id(&self) -> String {
        let number = self.next_id.fetch_add(1, Ordering::Relaxed);
        format!("circus-{}-{number}", self.host.simple())
    }

    /// Sends a command and returns the data of its answer. `cause` is the journal line of the request behind it.
    pub async fn call(&self, command: Value, cause: Option<usize>) -> Result<Outcome, Failure> {
        self.call_with_id(&self.new_id(), command, cause).await
    }

    /// As [`Self::call`], for a command whose events carry its ID.
    pub async fn call_with_id(&self, id: &str, command: Value, cause: Option<usize>) -> Result<Outcome, Failure> {
        self.wait_for_answer(id, command, cause, false).await
    }

    /// Asks for all stored entries. They are the whole conversation, so the journal does not repeat them.
    pub async fn read_entries(&self, cause: Option<usize>) -> Result<Outcome, Failure> {
        self.wait_for_answer(&self.new_id(), json!({ "type": "get_entries" }), cause, true).await
    }

    async fn wait_for_answer(
        &self,
        id: &str,
        command: Value,
        cause: Option<usize>,
        is_brief: bool,
    ) -> Result<Outcome, Failure> {
        let (done, answer) = oneshot::channel();
        self.submit(id, command, cause, Some(done), is_brief)
            .map_err(|error| Failure::internal(format!("{error:#}")))?;
        let Answer { mut record, seq } = answer.await.map_err(|_| Failure::internal("Pi exited before it answered"))?;

        if record["success"] == true {
            Ok(Outcome { result: record["data"].take(), cause: seq })
        } else {
            let message = record["error"].as_str().unwrap_or("Pi refused the command");
            Err(Failure::internal(message).caused_by(seq))
        }
    }

    /// Sends a command. The session handles the answer itself.
    pub fn send(&self, id: &str, command: Value, cause: Option<usize>) -> Result<()> {
        self.submit(id, command, cause, None, false)
    }

    /// Sends a record that gets no answer.
    pub fn tell(&self, record: Value, cause: Option<usize>) {
        self.log_native(Direction::ToAgent, record.clone(), cause, None, false);
        // A process that is gone needs no answer from the user.
        let _ = self.process.write_line(&record.to_string());
    }

    /// Writes an answer of Pi to the journal and hands it to the call that waits for it.
    pub fn receive_answer(&self, mut record: Value) -> Option<usize> {
        let call = record["id"].as_str().and_then(|id| self.calls().remove(id));
        let command = call.as_ref().and_then(|call| call.seq);
        let is_brief = call.as_ref().is_some_and(|call| call.is_brief);
        let logged = if is_brief { without_entries(&mut record) } else { record.clone() };
        let seq = self.log_native(Direction::FromAgent, logged, command, None, false);
        if let Some(done) = call.and_then(|call| call.done) {
            // The caller can be gone together with its session.
            let _ = done.send(Answer { record, seq });
        }
        seq
    }

    /// Writes an event of Pi to the journal.
    pub fn log_event(&self, record: Value, skipped: Option<&'static str>, unknown: bool) -> Option<usize> {
        self.log_native(Direction::FromAgent, record, None, skipped, unknown)
    }

    pub fn log(&self) -> &AgentLog {
        &self.log
    }

    /// The process is gone: every open call fails.
    pub fn fail_calls(&self) {
        self.calls().clear();
    }

    fn submit(
        &self,
        id: &str,
        mut command: Value,
        cause: Option<usize>,
        done: Option<oneshot::Sender<Answer>>,
        is_brief: bool,
    ) -> Result<()> {
        command["id"] = id.into();
        let line = command.to_string();
        let seq = self.log_native(Direction::ToAgent, command, cause, None, false);
        self.calls().insert(id.to_owned(), Call { seq, done, is_brief });

        self.process.write_line(&line).inspect_err(|_| {
            self.calls().remove(id);
        })
    }

    fn log_native(
        &self,
        direction: Direction,
        record: Value,
        cause: Option<usize>,
        skipped: Option<&str>,
        unknown: bool,
    ) -> Option<usize> {
        let problems = if unknown { vec!["The converter does not know this record".to_owned()] } else { Vec::new() };
        self.log.add(&Entry {
            native: Some(record),
            session: Some(self.session.clone()),
            cause,
            skipped: skipped.map(str::to_owned),
            problems,
            ..self.log.entry(direction)
        })
    }

    fn calls(&self) -> std::sync::MutexGuard<'_, HashMap<String, Call>> {
        self.calls.lock().expect("no code panics while it holds the calls")
    }
}

/// Why Pi did not take a message. Pi has no code for a missing login, so its words have to tell it.
pub fn refusal(error: String) -> Failure {
    let needs_login = error.starts_with("No API key found") || error.contains("Use /login");
    if needs_login { Failure::new(AUTH_REQUIRED, error) } else { Failure::internal(error) }
}

/// A copy of the answer with the number of its entries in their place. The answer of a failed command has none.
fn without_entries(answer: &mut Value) -> Value {
    let Some(place) = answer.pointer_mut("/data/entries") else {
        return answer.clone();
    };
    // Without them the copy is cheap.
    let entries = place.take();
    let mut copy = answer.clone();
    copy["data"]["entries"] = entries.as_array().map_or(0, Vec::len).into();
    answer["data"]["entries"] = entries;
    copy
}
