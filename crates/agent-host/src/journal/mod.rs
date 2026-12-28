//! The journal: every message in order, in the files of the run. The interface reads it from there, also when it
//! connects late, and we can look at a run again. The oldest files go away, and [`lasting`] has what still counts.

mod files;
mod lasting;
mod lines;
mod reader;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::Duration,
};

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{OwnedSemaphorePermit, watch};

use files::{Segment, remove_old_files};
use lasting::Change;
pub use lines::Line;
use lines::{Lines, Position};
pub use reader::Reader;

/// How many bytes the journal may have on the disk.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The next file starts after this. A file can have one write more.
    pub file: u64,
    /// All files together, also those of former runs.
    pub all_files: u64,
}

impl Limits {
    /// The rest is for the file that starts.
    fn old_files(self) -> u64 {
        self.all_files.saturating_sub(self.file)
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self { file: 64 * 1024 * 1024, all_files: 1024 * 1024 * 1024 }
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    ToAgent,
    FromAgent,
    /// A line from the error output of the agent.
    Stderr,
    /// A note of the host itself, such as the exit of an agent.
    Host,
}

#[derive(Debug, Serialize)]
pub struct Entry {
    pub agent: String,
    pub direction: Direction,
    /// The ACP v2 message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<Value>,
    /// A record in the own protocol of an agent that the host converts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<Value>,
    /// The session of a native record. The record itself does not name it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// The number of the journal line that this one was converted from or answers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<usize>,
    /// Why a native record has no ACP message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
    /// The text of a line that is not a message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Where the message breaks the pinned schema.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
}

impl Entry {
    pub fn new(agent: &str, direction: Direction) -> Self {
        Self {
            agent: agent.to_owned(),
            direction,
            message: None,
            native: None,
            session: None,
            cause: None,
            skipped: None,
            text: None,
            problems: Vec::new(),
        }
    }
}

pub struct Journal {
    path: PathBuf,
    lines: Arc<Lines>,
    /// Wakes the readers for a new line, and at its end because no more lines come.
    news: watch::Sender<()>,
}

impl Journal {
    pub fn create(folder: &Path) -> Result<Self> {
        Self::with_limits(folder, Limits::default())
    }

    /// Starts a new file in the folder and removes the oldest ones. Its name is the time of the start.
    pub fn with_limits(folder: &Path, limits: Limits) -> Result<Self> {
        fs::create_dir_all(folder).with_context(|| format!("create {}", folder.display()))?;
        if let Err(error) = remove_old_files(folder, limits.old_files()) {
            eprintln!("Old journals stay in {}: {error}", folder.display());
        }
        let first = Segment::create(folder, Position::default(), None)
            .with_context(|| format!("create a journal in {}", folder.display()))?;
        let path = folder.join(first.name());

        let lines = Arc::new(Lines::new(folder.to_owned(), limits, first));
        let writer = lines.clone();
        // A thread of its own, because one slow write to the disk would stop all agents on a thread of the runtime.
        thread::Builder::new().name("journal".to_owned()).spawn(move || writer.write_all())?;
        Ok(Self { path, lines, news: watch::Sender::new(()) })
    }

    /// The first file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The name stays the same for the whole run.
    pub fn name(&self) -> String {
        let name = self.path.file_name().expect("the journal is a file");
        name.to_string_lossy().into_owned()
    }

    /// The first number from which the journal has all lines. Before it, a reader gets only the ones that still count.
    pub fn first(&self) -> usize {
        self.lines.first()
    }

    /// Adds the entry and returns its number. The readers get it at once. The file gets it as soon as the disk can.
    pub fn append(&self, entry: &Entry) -> Result<usize> {
        // Before anything that the other agents wait for: an entry can have megabytes.
        let json = serde_json::to_string(entry)?;
        let seq = self.lines.add(&entry.agent, &json, Change::of(entry));
        self.news.send_replace(());
        Ok(seq)
    }

    /// Gives the room back when the file has all lines until now.
    pub fn release(&self, room: OwnedSemaphorePermit) {
        self.lines.release(room);
    }

    /// Waits until the file has all lines until now. Returns whether it was in time.
    pub fn flush(&self, limit: Duration) -> bool {
        self.lines.wait_for_file(limit)
    }

    /// Reads the lines after `seq` and then each new one.
    pub fn read_after(&self, seq: usize) -> Reader {
        Reader::new(self.lines.clone(), self.news.subscribe(), seq)
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        self.lines.end();
    }
}

/// The journal as one agent sees it.
#[derive(Clone)]
pub struct AgentLog {
    agent: String,
    journal: Arc<Journal>,
}

impl AgentLog {
    pub fn new(agent: &str, journal: Arc<Journal>) -> Self {
        Self { agent: agent.to_owned(), journal }
    }

    pub fn entry(&self, direction: Direction) -> Entry {
        Entry::new(&self.agent, direction)
    }

    /// Adds the entry and returns its number.
    pub fn add(&self, entry: &Entry) -> Option<usize> {
        self.journal.append(entry).inspect_err(|error| eprintln!("{}: {error:#}", self.agent)).ok()
    }

    /// See `Journal::release`.
    pub fn release(&self, room: OwnedSemaphorePermit) {
        self.journal.release(room);
    }

    pub fn text(&self, direction: Direction, text: String) {
        self.add(&Entry { text: Some(text), ..self.entry(direction) });
    }

    pub fn note(&self, text: String) {
        self.text(Direction::Host, text);
    }
}
