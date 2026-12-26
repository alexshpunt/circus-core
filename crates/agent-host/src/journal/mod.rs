//! The journal: every message in order, in one file for each run. The interface reads it from there, also when it
//! connects late, and we can look at a run again.

mod old_files;
mod reader;

use std::{
    fs::{self, File},
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result};
use jiff::Timestamp;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::watch;

use old_files::{NAME_FORMAT, remove_old_files};
use reader::Written;
pub use reader::{Line, Reader};

/// Former runs keep this much on the disk together.
const OLD_FILES_LIMIT: u64 = 1024 * 1024 * 1024;
/// A reader finds its first line from the mark before it. A mark for each line would take memory without a limit.
const LINES_PER_MARK: usize = 1024;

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

#[derive(Serialize)]
struct Record<'a> {
    seq: usize,
    time: String,
    #[serde(flatten)]
    entry: &'a Entry,
}

pub struct Journal {
    path: PathBuf,
    file: Arc<File>,
    state: Mutex<State>,
}

struct State {
    written: watch::Sender<Written>,
    /// Where the file has the ends of the lines 0, 1024, 2048 and so on.
    marks: Vec<u64>,
}

impl Journal {
    /// Starts a new file in the folder and removes the oldest ones. Its name is the time of the start.
    pub fn create(folder: &Path) -> Result<Self> {
        fs::create_dir_all(folder).with_context(|| format!("create {}", folder.display()))?;
        if let Err(error) = remove_old_files(folder, OLD_FILES_LIMIT) {
            eprintln!("Old journals stay in {}: {error}", folder.display());
        }
        let name = Timestamp::now().strftime(NAME_FORMAT).to_string();
        let path = folder.join(name);
        let file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .with_context(|| format!("create {}", path.display()))?;

        let (written, _) = watch::channel(Written::default());
        Ok(Self {
            path,
            file: Arc::new(file),
            state: Mutex::new(State {
                written,
                marks: vec![0],
            }),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn name(&self) -> String {
        let name = self.path.file_name().expect("the journal is a file");
        name.to_string_lossy().into_owned()
    }

    /// Writes the entry and returns its number.
    pub fn append(&self, entry: &Entry) -> Result<usize> {
        let mut state = self
            .state
            .lock()
            .expect("no code panics while it holds the journal");
        let written = *state.written.borrow();
        let seq = written.lines + 1;
        let time = format!("{:.3}", Timestamp::now());
        let mut line = serde_json::to_vec(&Record { seq, time, entry })?;
        line.push(b'\n');

        // The next line overwrites one that a full disk cut off.
        self.file
            .write_all_at(&line, written.bytes)
            .with_context(|| format!("write {}", self.path.display()))?;

        let bytes = written.bytes + line.len() as u64;
        if seq.is_multiple_of(LINES_PER_MARK) {
            state.marks.push(bytes);
        }
        state.written.send_replace(Written { lines: seq, bytes });
        Ok(seq)
    }

    /// Reads the lines after `seq` and then each new one.
    pub fn read_after(&self, seq: usize) -> Reader {
        let state = self
            .state
            .lock()
            .expect("no code panics while it holds the journal");
        // A number from another journal can be too high. Its reader gets only what is new.
        let last_seen = seq.min(state.written.borrow().lines);
        let mark = last_seen / LINES_PER_MARK;
        let start = Written {
            lines: mark * LINES_PER_MARK,
            bytes: state.marks[mark],
        };
        Reader::new(
            self.file.clone(),
            state.written.subscribe(),
            start,
            last_seen,
        )
    }
}

/// The journal as one agent sees it. A line that cannot be written goes to the terminal and does not stop the agent.
#[derive(Clone)]
pub struct AgentLog {
    agent: String,
    journal: Arc<Journal>,
}

impl AgentLog {
    pub fn new(agent: &str, journal: Arc<Journal>) -> Self {
        Self {
            agent: agent.to_owned(),
            journal,
        }
    }

    pub fn entry(&self, direction: Direction) -> Entry {
        Entry::new(&self.agent, direction)
    }

    /// Writes the entry and returns its number.
    pub fn add(&self, entry: &Entry) -> Option<usize> {
        self.journal
            .append(entry)
            .inspect_err(|error| eprintln!("{}: {error:#}", self.agent))
            .ok()
    }

    pub fn text(&self, direction: Direction, text: String) {
        self.add(&Entry {
            text: Some(text),
            ..self.entry(direction)
        });
    }

    pub fn note(&self, text: String) {
        self.text(Direction::Host, text);
    }
}
