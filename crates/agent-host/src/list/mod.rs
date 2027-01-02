//! The list of projects and chats, which all windows and apps on this computer share. The host understands only
//! two fields, `private` of a project and `parked` of a chat in the archive. It keeps all others as they are, so an
//! older host keeps what a newer app writes. A project that the user closed is one of them: it keeps its row with `closed`.

mod access;
mod edit;
mod file;
mod folder;
mod log;
mod merge;
mod standing;

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Mutex,
};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;

pub use self::{
    access::{Access, CLOWNS, Caller, Chat, ClownChat, Former, Home, LEFT_OUT, Reads, View, private_clown},
    folder::Folder,
    merge::{Copy, Import},
    standing::{Known, Standing},
};
use self::{
    edit::{Change, Edit, Fields},
    file::Rows,
};
use crate::safe_file::SafeFile;

pub struct List {
    file: SafeFile<Rows>,
    changed: watch::Sender<()>,
    /// The owners of helpers on other machines. Each question of such a helper tells them again.
    owners_afar: Mutex<HashMap<Chat, Chat>>,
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
        Self { file: SafeFile::new(path, Rows), changed: watch::Sender::new(()), owners_afar: Mutex::default() }
    }

    pub fn about(&self) -> Result<About> {
        self.file.with(|database| about(database))
    }

    /// Hears of each change from now on.
    pub fn follow(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }

    /// Everything that changed after this number, or the whole list.
    pub fn read(&self, after: i64) -> Result<Snapshot> {
        self.file.with(|database| {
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

    /// The chats of this computer that the list has.
    pub fn chats(&self) -> Result<HashSet<Chat>> {
        self.file.with(|database| {
            let mut query = database.prepare_cached("SELECT identity FROM rows WHERE identity IS NOT NULL")?;
            let identities = query.query_map([], |row| row.get::<_, String>(0))?;
            Ok(identities
                .collect::<rusqlite::Result<Vec<_>>>()?
                .iter()
                .filter_map(|text| Chat::of_identity(text))
                .collect())
        })
    }

    /// The chats of this computer that the operation removed for good. One that is in the list again is none of them.
    pub fn removed_by(&self, answer: &Answer) -> Result<Vec<Chat>> {
        let results = answer.result["results"].as_array().into_iter().flatten();
        let ids: Vec<_> = results.filter_map(|result| result["removed"].as_array()).flatten().collect();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.file.with(|database| {
            let mut query = database.prepare_cached(
                "SELECT identity FROM removed
                WHERE id = ? AND identity IS NOT NULL AND identity NOT IN (
                    SELECT identity FROM rows WHERE identity IS NOT NULL
                )",
            )?;
            let mut chats = Vec::new();
            for id in ids {
                let identity: Option<String> = query.query_row([id.as_str()], |row| row.get(0)).optional()?;
                chats.extend(identity.and_then(|text| Chat::of_identity(&text)));
            }
            Ok(chats)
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
        self.file.with(|database| {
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
            self.changed.send_replace(());
            self.file.back_up_daily(database);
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
