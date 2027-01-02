//! The file `work.sqlite` for data about the work of agents that is no conversation. Each topic, such as the tasks,
//! brings its own tables. The README beside this file tells how.

use std::{
    error::Error,
    fmt::{self, Display, Formatter},
    ops::Deref,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use tokio::time::sleep;
use uuid::Uuid;

use crate::{
    journal::{Direction, Entry, Journal},
    safe_file::{Content, SafeFile},
    waiting::waiting,
};

/// The note in the journal that the windows have to read a topic again. It has no text of the user. The list of MCP servers
/// is such a topic too, in a file of its own.
pub const WORK_CHANGED: &str = "_circus/work_changed";
const LOOK_FOR_A_NEW_DAY: Duration = Duration::from_secs(60 * 60);
const TABLES: &str = "
    CREATE TABLE about (file TEXT NOT NULL) STRICT;
    CREATE TABLE topics (name TEXT PRIMARY KEY, steps INTEGER NOT NULL) STRICT;
";

/// One kind of data with its own tables.
pub struct Topic {
    pub name: &'static str,
    /// The SQL that makes the tables. Each file runs each step once, in this order. Never change a step that a user can
    /// have: add one. A step only adds tables and columns, because an older host can use the file too.
    pub steps: &'static [&'static str],
}

pub struct Work {
    file: SafeFile<Topics>,
}

struct Topics {
    topics: &'static [Topic],
    journal: Arc<Journal>,
}

/// A change of one topic. It is also the transaction for the SQL of the topic.
pub struct Change<'a> {
    transaction: Transaction<'a>,
    changed: Vec<String>,
}

/// The identity of a new record.
pub struct New {
    pub id: String,
    pub version: i64,
}

/// Someone else changed or removed the record after the caller read it.
#[derive(Debug)]
pub struct Stale {
    pub id: String,
    /// The version of now, or nothing if the record is gone.
    pub current: Option<i64>,
}

impl Work {
    pub fn new(path: PathBuf, topics: &'static [Topic], journal: Arc<Journal>) -> Self {
        Self { file: SafeFile::new(path, Topics { topics, journal }) }
    }

    /// Makes or repairs the file now, and keeps the changes of each day while the host runs. A file that does not open
    /// must not stop the agents.
    pub async fn keep_safe(self: Arc<Self>) {
        loop {
            let work = self.clone();
            if let Err(error) = waiting(move || work.back_up()).await {
                println!("The file work.sqlite has no new backup: {error:#}");
            }
            sleep(LOOK_FOR_A_NEW_DAY).await;
        }
    }

    /// Makes a backup if the newest one is from an earlier day and misses changes.
    pub fn back_up(&self) -> Result<()> {
        self.file.back_up_former_day()
    }

    /// All queries of the work see the same state.
    pub fn read<T>(&self, work: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.file.with(|database| work(&*database.transaction()?))
    }

    /// Stores everything that the work does, or nothing if it fails. Then it tells the windows.
    pub fn change<T>(&self, topic: &Topic, work: impl FnOnce(&mut Change) -> Result<T>) -> Result<T> {
        self.file.with(|database| {
            let (result, changed) = {
                let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let mut change = Change { transaction, changed: Vec::new() };
                let result = work(&mut change)?;
                change.transaction.commit()?;
                (result, change.changed)
            };
            if !changed.is_empty() {
                self.file.content().tell(json!({ "topic": topic.name, "ids": changed }));
                self.file.back_up_daily(database);
            }
            Ok(result)
        })
    }
}

impl Change<'_> {
    /// Gives a new record its ID and its first version. The caller inserts it with both.
    pub fn add(&mut self) -> New {
        let id = Uuid::now_v7().to_string();
        self.changed.push(id.clone());
        New { id, version: next_version(0) }
    }

    /// The first version of a new record whose ID the caller has already.
    pub fn add_as(&mut self, id: &str) -> i64 {
        self.changed.push(id.to_owned());
        next_version(0)
    }

    /// Permits a change of a record only if its version is still `from`, else it fails with [`Stale`]. The caller stores
    /// the record with the new version, or removes it. The table has the columns `id` and `version`.
    pub fn replace(&mut self, table: &'static str, id: &str, from: i64) -> Result<i64> {
        let find = format!("SELECT version FROM {table} WHERE id = ?");
        let current: Option<i64> = self.transaction.query_row(&find, [id], |row| row.get(0)).optional()?;
        if current != Some(from) {
            return Err(Stale { id: id.to_owned(), current }.into());
        }
        self.changed.push(id.to_owned());
        Ok(next_version(from))
    }

    /// Lets the windows read these records again, though nobody changed them: something that they show did.
    pub fn tell_again(&mut self, ids: impl IntoIterator<Item = String>) {
        self.changed.extend(ids);
    }
}

/// The time, so that a version that got lost with a damaged file does not come again for another content.
fn next_version(from: i64) -> i64 {
    Timestamp::now().as_microsecond().max(from + 1)
}

impl<'a> Deref for Change<'a> {
    type Target = Transaction<'a>;

    fn deref(&self) -> &Self::Target {
        &self.transaction
    }
}

impl Display for Stale {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        match self.current {
            Some(version) => write!(formatter, "{} changed meanwhile. Its version is now {version}", self.id),
            None => write!(formatter, "{} does not exist any more", self.id),
        }
    }
}

impl Error for Stale {}

impl Topics {
    /// The change is stored already, so a failure here must not look like a failed change.
    fn tell(&self, params: Value) {
        let message = json!({ "jsonrpc": "2.0", "method": WORK_CHANGED, "params": params });
        // No agent has a part in it.
        if let Err(error) = self.journal.append(&Entry { message: Some(message), ..Entry::new("", Direction::Host) }) {
            println!("The windows do not hear of a change in work.sqlite: {error:#}");
        }
    }
}

impl Content for Topics {
    const NAME: &'static str = "work";

    fn create(&self, change: &Transaction) -> Result<()> {
        change.execute_batch(TABLES)?;
        change.execute("INSERT INTO about (file) VALUES (?)", [Uuid::now_v7().to_string()])?;
        // It can take the place of a damaged file while windows are open.
        self.tell(json!({}));
        Ok(())
    }

    fn restore(&self, _copy: &Connection) -> Result<()> {
        // A window that reads now waits until the file is in its place.
        self.tell(json!({}));
        Ok(())
    }

    /// Runs the new steps of each topic. A file of a newer host has more steps than this one knows, and they stay.
    fn open(&self, database: &mut Connection) -> Result<()> {
        let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for Topic { name, steps } in self.topics {
            let find = "SELECT steps FROM topics WHERE name = ?";
            let done: u32 = change.query_row(find, [name], |row| row.get(0)).optional()?.unwrap_or(0);
            for (number, step) in (1..).zip(steps.iter()).filter(|(number, _)| *number > done) {
                change.execute_batch(step).with_context(|| format!("make the tables of {name}"))?;
                change.execute("INSERT OR REPLACE INTO topics (name, steps) VALUES (?, ?)", params![name, number])?;
            }
        }
        Ok(change.commit()?)
    }
}
