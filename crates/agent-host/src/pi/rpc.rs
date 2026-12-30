//! Commands to one Pi process and the answers to them. Writes every record to the journal.

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex,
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
    entries::{Entries, Outline},
    journal::{AgentLog, Direction, Entry},
    waiting::waiting,
};

/// How many of the last lines of the error output an error repeats. A crash of Node prints its message and a stack.
const LAST_ERROR_LINES: usize = 20;

pub struct Rpc {
    process: AgentProcess,
    log: AgentLog,
    session: String,
    /// Makes the IDs differ from those of a former host. Pi can still answer its commands.
    host: Uuid,
    next_id: AtomicU64,
    /// Commands without an answer, by their ID.
    calls: Mutex<HashMap<String, Call>>,
    end: Mutex<End>,
}

/// What the process told about its end.
#[derive(Default)]
struct End {
    error_lines: VecDeque<String>,
    /// How it exited.
    exit: Option<String>,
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
    /// Only of a long answer to `get_entries`.
    entries: Option<Entries>,
    seq: Option<usize>,
}

/// The entries that Pi stored.
#[derive(Clone)]
pub struct Stored {
    pub entries: Arc<Entries>,
    pub leaf: Value,
    pub cause: Option<usize>,
}

impl Stored {
    pub async fn outlines(&self) -> Result<Vec<Outline>, Failure> {
        let entries = self.entries.clone();
        Ok(waiting(move || entries.outlines()).await?)
    }
}

impl Rpc {
    pub fn new(process: AgentProcess, log: AgentLog, session: String) -> Self {
        Self {
            process,
            log,
            session,
            host: Uuid::now_v7(),
            next_id: AtomicU64::new(1),
            calls: Mutex::default(),
            end: Mutex::default(),
        }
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
        let Answer { mut record, seq, .. } = self.wait_for_answer(id, command, cause, false).await?;
        Ok(Outcome { result: record["data"].take(), cause: seq })
    }

    /// Asks for all stored entries. They are the whole conversation, so the journal does not repeat them.
    pub async fn read_conversation(&self, cause: Option<usize>) -> Result<Stored, Failure> {
        self.ask_for_entries(None, cause, true).await
    }

    /// Asks for the entries after this one, or for all. The journal has them too, if they are not many.
    pub async fn read_entries(&self, since: Option<&str>, cause: Option<usize>) -> Result<Stored, Failure> {
        self.ask_for_entries(since, cause, false).await
    }

    async fn ask_for_entries(
        &self,
        since: Option<&str>,
        cause: Option<usize>,
        is_brief: bool,
    ) -> Result<Stored, Failure> {
        let mut command = json!({ "type": "get_entries" });
        if let Some(entry) = since {
            command["since"] = entry.into();
        }
        let Answer { mut record, entries, seq } =
            self.wait_for_answer(&self.new_id(), command, cause, is_brief).await?;
        let data = &mut record["data"];
        let entries = entries.unwrap_or_else(|| match data["entries"].take() {
            Value::Array(entries) => Entries::Here(entries),
            _ => Entries::Here(Vec::new()),
        });
        Ok(Stored { entries: Arc::new(entries), leaf: data["leafId"].take(), cause: seq })
    }

    async fn wait_for_answer(
        &self,
        id: &str,
        command: Value,
        cause: Option<usize>,
        is_brief: bool,
    ) -> Result<Answer, Failure> {
        let (done, answer) = oneshot::channel();
        self.submit(id, command, cause, Some(done), is_brief)
            .map_err(|error| Failure::internal(format!("{error:#}")))?;
        let answer = answer.await.map_err(|_| Failure::internal(self.why_no_answer()))?;

        if answer.record["success"] == true {
            Ok(answer)
        } else {
            let message = answer.record["error"].as_str().unwrap_or("Pi refused the command");
            Err(Failure::internal(message).caused_by(answer.seq))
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

    /// Writes an answer of Pi to the journal and hands it to the call that waits for it. A long answer to `get_entries`
    /// comes with its entries, and the journal gets only their number.
    pub fn receive_answer(&self, mut record: Value, entries: Option<Entries>) -> Option<usize> {
        let call = record["id"].as_str().and_then(|id| self.calls().remove(id));
        let command = call.as_ref().and_then(|call| call.seq);
        let is_brief = call.as_ref().is_some_and(|call| call.is_brief);
        let logged = match &entries {
            Some(entries) => {
                let mut logged = record.clone();
                logged["data"]["entries"] = entries.len().into();
                logged
            }
            None if is_brief => without_entries(&mut record),
            None => record.clone(),
        };
        let seq = self.log_native(Direction::FromAgent, logged, command, None, false);
        if let Some(done) = call.and_then(|call| call.done) {
            // The caller can be gone together with its session.
            let _ = done.send(Answer { record, entries, seq });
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

    /// Writes a line of the error output to the journal and keeps the last ones for the error of an open call.
    pub fn receive_error_line(&self, line: String) {
        let mut end = self.end();
        if end.error_lines.len() == LAST_ERROR_LINES {
            end.error_lines.pop_front();
        }
        end.error_lines.push_back(line.clone());
        drop(end);
        self.log.text(Direction::Stderr, line);
    }

    /// Keeps how the process exited for the error of an open call.
    pub fn exited(&self, note: String) {
        self.end().exit = Some(note);
    }

    fn why_no_answer(&self) -> String {
        let end = self.end();
        let mut why = "Pi exited before it answered".to_owned();
        if let Some(exit) = &end.exit {
            why = format!("{why}. {exit}");
        }
        for line in &end.error_lines {
            why.push('\n');
            why.push_str(line);
        }
        why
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

    fn end(&self) -> std::sync::MutexGuard<'_, End> {
        self.end.lock().expect("no code panics while it holds the end")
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
