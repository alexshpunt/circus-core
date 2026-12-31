//! The memory in the file `work.sqlite`.

use anyhow::{Context, Result};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Params, Row, params, types::Type};
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::{Catalog, Content, Place, Record, Step, What, word};
use crate::{
    list::Chat,
    work::{Change, New, Topic},
};

pub const MEMORY: Topic = Topic {
    name: "memory",
    steps: &[
        "
        CREATE TABLE memory_catalogs (
            id TEXT PRIMARY KEY,
            version INTEGER NOT NULL,
            project TEXT,
            name TEXT NOT NULL,
            description TEXT NOT NULL
        ) STRICT;
        CREATE TABLE memory_records (
            number INTEGER PRIMARY KEY,
            id TEXT NOT NULL UNIQUE,
            version INTEGER NOT NULL,
            catalog TEXT NOT NULL,
            name TEXT NOT NULL,
            summary TEXT NOT NULL,
            kind TEXT NOT NULL,
            date TEXT NOT NULL,
            text TEXT NOT NULL,
            is_deleted INTEGER NOT NULL,
            agent TEXT,
            session TEXT,
            added TEXT NOT NULL
        ) STRICT;
        CREATE INDEX memory_records_of_catalog ON memory_records (catalog);
        CREATE TABLE memory_versions (
            record TEXT NOT NULL,
            version INTEGER NOT NULL,
            time TEXT NOT NULL,
            what TEXT NOT NULL,
            agent TEXT,
            session TEXT,
            catalog TEXT NOT NULL,
            name TEXT NOT NULL,
            summary TEXT NOT NULL,
            kind TEXT NOT NULL,
            date TEXT NOT NULL,
            text TEXT NOT NULL,
            is_deleted INTEGER NOT NULL,
            PRIMARY KEY (record, version)
        ) STRICT;
        CREATE INDEX memory_versions_by_time ON memory_versions (version);
        CREATE TABLE memory_links (source TEXT NOT NULL, target TEXT NOT NULL, PRIMARY KEY (source, target)) STRICT;
        CREATE INDEX memory_links_to ON memory_links (target);
        CREATE VIRTUAL TABLE memory_words USING fts5 (name, summary, text);
    ",
        "ALTER TABLE memory_catalogs ADD COLUMN clown TEXT;",
        "CREATE TABLE memory_meanings (number INTEGER PRIMARY KEY, version INTEGER NOT NULL, meaning BLOB NOT NULL) STRICT;",
    ],
};

const CONTENT: &str = "catalog, name, summary, kind, date, text, is_deleted";

/// A word or a time that is stored as text.
fn parsed<T: DeserializeOwned>(row: &Row, column: &str) -> rusqlite::Result<T> {
    let index = row.as_ref().column_index(column)?;
    let text: String = row.get(index)?;
    serde_json::from_value(Value::String(text))
        .map_err(|error| rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(error)))
}

fn chat(row: &Row) -> rusqlite::Result<Option<Chat>> {
    let (agent, session): (Option<String>, Option<String>) = (row.get("agent")?, row.get("session")?);
    Ok(agent.zip(session).map(|(agent, session)| Chat { agent, session }))
}

fn content(row: &Row) -> rusqlite::Result<Content> {
    Ok(Content {
        catalog: row.get("catalog")?,
        name: row.get("name")?,
        summary: row.get("summary")?,
        kind: parsed(row, "kind")?,
        date: parsed(row, "date")?,
        text: row.get("text")?,
        is_deleted: row.get("is_deleted")?,
    })
}

/// The catalog of a clown has the ID of the clown as its project too. An older host knows only projects, so it takes the
/// catalog for one of an unknown project and shows it to no agent.
pub fn place(row: &Row) -> rusqlite::Result<Place> {
    let clown: Option<String> = row.get("clown")?;
    let project: Option<String> = row.get("project")?;
    Ok(clown.map(Place::Clown).or(project.map(Place::Project)).unwrap_or(Place::Personal))
}

fn to_catalog(row: &Row) -> rusqlite::Result<Catalog> {
    Ok(Catalog { id: row.get("id")?, place: place(row)?, name: row.get("name")?, description: row.get("description")? })
}

/// `rest` selects the records and orders them.
pub fn records(database: &Connection, rest: &str, values: impl Params) -> Result<Vec<Record>> {
    let find = format!(
        "SELECT *, (SELECT project FROM memory_catalogs WHERE memory_catalogs.id = catalog) AS project,
                (SELECT clown FROM memory_catalogs WHERE memory_catalogs.id = catalog) AS clown
            FROM memory_records WHERE {rest}"
    );
    let mut find = database.prepare_cached(&find)?;
    let found = find.query_map(values, |row| {
        Ok(Record {
            id: row.get("id")?,
            number: row.get("number")?,
            version: row.get("version")?,
            place: place(row)?,
            content: content(row)?,
            from: chat(row)?,
            added: parsed(row, "added")?,
        })
    })?;
    Ok(found.collect::<rusqlite::Result<_>>()?)
}

pub fn record(database: &Connection, number: i64) -> Result<Option<Record>> {
    Ok(records(database, "number = ?", [number])?.pop())
}

/// A deleted record keeps its number, because texts can still name it.
pub fn next_number(database: &Connection) -> Result<i64> {
    let find = "SELECT COALESCE(MAX(number), 0) + 1 FROM memory_records";
    Ok(database.query_row(find, [], |row| row.get(0))?)
}

/// The content comes with [save].
pub fn insert(change: &Change, record: &Record) -> Result<()> {
    let Record { number, id, version, from, added, .. } = record;
    let (agent, session) = names(from.as_ref());
    change.execute(
        "INSERT INTO memory_records (number, id, version, agent, session, added,
            catalog, name, summary, kind, date, text, is_deleted) VALUES (?, ?, ?, ?, ?, ?, '', '', '', '', '', '', 0)",
        params![number, id, version, agent, session, added.to_string()],
    )?;
    Ok(())
}

/// Without the history, see [save].
pub fn save_content(change: &Change, record: &Record) -> Result<()> {
    let Content { catalog, name, summary, kind, date, text, is_deleted } = &record.content;
    let (kind, date) = (word(kind)?, date.to_string());
    change.execute(
        "UPDATE memory_records SET version = ?, catalog = ?, name = ?, summary = ?, kind = ?, date = ?, text = ?,
            is_deleted = ? WHERE id = ?",
        params![record.version, catalog, name, summary, kind, date, text, is_deleted, record.id],
    )?;
    Ok(())
}

/// Stores the new version as the current one and in the history.
pub fn save(change: &Change, record: &Record, what: What, by: Option<&Chat>) -> Result<()> {
    save_content(change, record)?;
    let Content { catalog, name, summary, kind, date, text, is_deleted } = &record.content;
    let (kind, date) = (word(kind)?, date.to_string());
    let (agent, session) = names(by);
    change.execute(
        "INSERT INTO memory_versions (record, version, time, what, agent, session,
            catalog, name, summary, kind, date, text, is_deleted) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            record.id,
            record.version,
            Timestamp::now().to_string(),
            word(what)?,
            agent,
            session,
            catalog,
            name,
            summary,
            kind,
            date,
            text,
            is_deleted
        ],
    )?;
    Ok(())
}

fn names(chat: Option<&Chat>) -> (Option<&str>, Option<&str>) {
    (chat.map(|chat| chat.agent.as_str()), chat.map(|chat| chat.session.as_str()))
}

pub fn version_before(database: &Connection, id: &str, version: i64) -> Result<Option<Content>> {
    let find =
        format!("SELECT {CONTENT} FROM memory_versions WHERE record = ? AND version < ? ORDER BY version DESC LIMIT 1");
    Ok(database.query_row(&find, params![id, version], content).optional()?)
}

pub fn steps(database: &Connection, number: Option<i64>, limit: u32) -> Result<Vec<Step>> {
    let mut find = database.prepare_cached(
        "SELECT memory_versions.*, number FROM memory_versions JOIN memory_records ON memory_records.id = record
            WHERE ?1 IS NULL OR number = ?1 ORDER BY memory_versions.version DESC LIMIT ?2",
    )?;
    let mut rows = find.query(params![number, limit])?;
    let mut steps = Vec::new();
    while let Some(row) = rows.next()? {
        let (record, version): (String, i64) = (row.get("record")?, row.get("version")?);
        steps.push(Step {
            number: row.get("number")?,
            version,
            time: parsed(row, "time")?,
            what: parsed(row, "what")?,
            by: chat(row)?,
            now: content(row)?,
            before: version_before(database, &record, version)?,
        });
    }
    Ok(steps)
}

pub fn catalog(database: &Connection, id: &str) -> Result<Catalog> {
    let find = "SELECT * FROM memory_catalogs WHERE id = ?";
    database.query_row(find, [id], to_catalog).with_context(|| format!("find the catalog {id}"))
}

fn catalogs(database: &Connection) -> Result<Vec<Catalog>> {
    let mut find = database.prepare_cached("SELECT * FROM memory_catalogs ORDER BY name")?;
    Ok(find.query_map([], to_catalog)?.collect::<rusqlite::Result<_>>()?)
}

/// Capital letters do not matter, in each language.
pub fn catalog_with(database: &Connection, place: &Place, name: &str) -> Result<Option<Catalog>> {
    let name = name.trim().to_lowercase();
    let mut all = catalogs(database)?.into_iter();
    Ok(all.find(|catalog| catalog.place == *place && catalog.name.to_lowercase() == name))
}

pub fn filled_catalogs(database: &Connection) -> Result<Vec<(Catalog, i64)>> {
    let counted = catalogs(database)?.into_iter().map(|catalog| {
        let find = "SELECT COUNT(*) FROM memory_records WHERE catalog = ? AND NOT is_deleted";
        let count = database.query_row(find, [&catalog.id], |row| row.get(0))?;
        Ok((catalog, count))
    });
    let counted = counted.collect::<Result<Vec<_>>>()?.into_iter();
    Ok(counted.filter(|(_, count)| *count > 0).collect())
}

pub fn has_records(database: &Connection, catalog: &str) -> Result<bool> {
    let find = "SELECT 1 FROM memory_records WHERE catalog = ? AND NOT is_deleted LIMIT 1";
    Ok(database.query_row(find, [catalog], |_| Ok(())).optional()?.is_some())
}

pub fn catalog_names(database: &Connection, place: &Place) -> Result<Vec<String>> {
    let all = filled_catalogs(database)?.into_iter();
    Ok(all.filter(|(catalog, _)| catalog.place == *place).map(|(catalog, _)| catalog.name).collect())
}

pub fn add_catalog(change: &mut Change, place: &Place, name: String, description: String) -> Result<Catalog> {
    let New { id, version } = change.add();
    let (project, clown) = match place {
        Place::Personal => (None, None),
        Place::Project(id) => (Some(id), None),
        Place::Clown(id) => (Some(id), Some(id)),
    };
    let catalog = Catalog { id, place: place.clone(), name, description };
    change.execute(
        "INSERT INTO memory_catalogs (id, version, project, clown, name, description) VALUES (?, ?, ?, ?, ?, ?)",
        params![catalog.id, version, project, clown, catalog.name, catalog.description],
    )?;
    Ok(catalog)
}

pub fn save_catalog(change: &mut Change, Catalog { id, name, description, .. }: &Catalog) -> Result<()> {
    let from = change.query_row("SELECT version FROM memory_catalogs WHERE id = ?", [id], |row| row.get(0))?;
    let version = change.replace("memory_catalogs", id, from)?;
    change.execute(
        "UPDATE memory_catalogs SET version = ?, name = ?, description = ? WHERE id = ?",
        params![version, name, description, id],
    )?;
    Ok(())
}
