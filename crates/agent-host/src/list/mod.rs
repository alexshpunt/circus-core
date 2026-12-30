//! The list of projects and chats, which all windows and apps on this computer share. The host understands only
//! one field, `private` of a project, and keeps all others as they are, so an older host keeps what a newer app writes.

mod access;
mod edit;
mod file;
mod log;
mod merge;

use std::{collections::HashMap, path::PathBuf, sync::Mutex};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use self::edit::{Change, Edit, Fields};
pub use self::{
    access::{Access, Caller, Chat, LEFT_OUT, Reads, View},
    merge::{Copy, Import},
};

pub struct List {
    path: PathBuf,
    /// Opened at the first request, and again after damage. A list that does not open must not stop the agents.
    database: Mutex<Option<Connection>>,
}

/// Something that the user did, or that a window did by itself. All its changes come together.
#[derive(Debug, Deserialize)]
pub struct Operation {
    /// The window makes it, such as a UUID. The same one has an effect only once.
    id: String,
    window: Option<String>,
    name: String,
    changes: Vec<Change>,
}

/// Which list this is, and its state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct About {
    pub list: String,
    /// Another one after a restore from a backup.
    pub generation: String,
    /// Grows with each change.
    pub rev: i64,
}

/// What an operation did. Another time with the same ID gives the same answer.
#[derive(Debug, Serialize)]
pub struct Answer {
    #[serde(flatten)]
    pub about: About,
    #[serde(flatten)]
    pub result: Value,
    /// Whether the other windows have to read the list again.
    #[serde(skip)]
    pub is_news: bool,
}

#[derive(Debug, Serialize)]
pub struct Snapshot {
    #[serde(flatten)]
    about: About,
    rows: Vec<Row>,
    parts: Vec<StoredPart>,
    removed: Vec<String>,
    /// The copies of old windows that are in the list.
    imports: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Row {
    id: String,
    kind: String,
    parent: Option<String>,
    position: f64,
    fields: Fields,
    identity: Option<String>,
    rev: i64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StoredPart {
    row: String,
    key: String,
    value: Value,
    rev: i64,
    expires: Option<String>,
}

fn about(database: &Connection) -> Result<About> {
    let read = |row: &rusqlite::Row| Ok(About { list: row.get(0)?, generation: row.get(1)?, rev: row.get(2)? });
    Ok(database.query_row("SELECT list, generation, rev FROM about", [], read)?)
}

fn from_json<T: serde::de::DeserializeOwned>(text: &str) -> rusqlite::Result<T> {
    serde_json::from_str(text).map_err(|error| rusqlite::Error::ToSqlConversionFailure(error.into()))
}

impl List {
    pub fn new(path: PathBuf) -> Self {
        Self { path, database: Mutex::default() }
    }

    fn with<T>(&self, work: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut place = self.database.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut database = match place.take() {
            Some(database) => database,
            None => file::open(&self.path)?,
        };
        let result = work(&mut database);
        // The next request looks for a backup.
        if !result.as_ref().is_err_and(file::is_damage) {
            *place = Some(database);
        }
        result
    }

    /// Everything that changed after this number, or the whole list.
    pub fn read(&self, after: i64) -> Result<Snapshot> {
        self.with(|database| {
            let database = database.transaction()?;
            let mut rows = database.prepare_cached(
                "SELECT id, kind, parent, position, fields, identity, rev FROM rows WHERE rev > ? ORDER BY position, id",
            )?;
            let rows = rows.query_map([after], |row| {
                Ok(Row {
                    id: row.get(0)?,
                    kind: row.get(1)?,
                    parent: row.get(2)?,
                    position: row.get(3)?,
                    fields: from_json(&row.get::<_, String>(4)?)?,
                    identity: row.get(5)?,
                    rev: row.get(6)?,
                })
            })?;
            let mut parts = database.prepare_cached(
                "SELECT row, key, value, rev, expires FROM parts WHERE rev > ? ORDER BY row, key",
            )?;
            let parts = parts.query_map([after], |row| {
                let value: Option<String> = row.get(2)?;
                Ok(StoredPart {
                    row: row.get(0)?,
                    key: row.get(1)?,
                    value: value.map(|text| from_json(&text)).transpose()?.unwrap_or_default(),
                    rev: row.get(3)?,
                    expires: row.get(4)?,
                })
            })?;
            let mut removed = database.prepare_cached("SELECT id FROM removed WHERE rev > ?")?;
            let removed = removed.query_map([after], |row| row.get(0))?;
            let mut imports = database.prepare_cached("SELECT id FROM imports")?;
            let imports = imports.query_map([], |row| row.get(0))?;
            Ok(Snapshot {
                about: about(&database)?,
                rows: rows.collect::<rusqlite::Result<_>>()?,
                parts: parts.collect::<rusqlite::Result<_>>()?,
                removed: removed.collect::<rusqlite::Result<_>>()?,
                imports: imports.collect::<rusqlite::Result<_>>()?,
            })
        })
    }

    /// The results stand in the order of the changes.
    pub fn change(&self, operation: Operation) -> Result<Answer> {
        let Operation { id, window, name, changes } = operation;
        self.edit(&id, window.as_deref(), &name, |edit| {
            let results = changes.into_iter().map(|change| edit.apply(change)).collect::<Result<Vec<_>>>()?;
            Ok(json!({ "results": results }))
        })
    }

    /// Runs the work as one operation, all of it or nothing.
    fn edit(
        &self,
        id: &str,
        window: Option<&str>,
        name: &str,
        work: impl FnOnce(&Edit) -> Result<Value>,
    ) -> Result<Answer> {
        self.with(|database| {
            let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if let Some(result) = applied(&change, id)? {
                return Ok(Answer { about: about(&change)?, result, is_news: false });
            }
            let rev = about(&change)?.rev + 1;
            let operation = log::begin(&change, id, window, name)?;
            let result = work(&Edit { change: &change, rev, operation })?;
            change.execute("UPDATE about SET rev = ?", [rev])?;
            change.execute(
                "INSERT INTO applied (id, time, answer) VALUES (?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), ?)",
                params![id, result.to_string()],
            )?;
            log::trim(&change)?;
            let about = about(&change)?;
            change.commit()?;
            // The change is stored. A full disk can stop only the backup.
            if let Err(error) = file::back_up_daily(database, &self.path) {
                println!("The list has no new backup: {error:#}");
            }
            Ok(Answer { about, result, is_news: true })
        })
    }
}

fn applied(change: &Transaction, id: &str) -> Result<Option<Value>> {
    let find = "SELECT answer FROM applied WHERE id = ?";
    Ok(change.query_row(find, [id], |row| from_json(&row.get::<_, String>(0)?)).optional()?)
}

/// The new IDs of rows whose own ID was taken, or whose chat is already in the list.
type NewIds = HashMap<String, String>;
