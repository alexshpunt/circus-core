//! The instructions in the file `work.sqlite`.

use anyhow::Result;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Row, params, types::Type};
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::{GLOBAL, Origin, Share, Step, Text, What};
use crate::{
    list::Chat,
    told::told_table,
    work::{Change, Topic},
};

/// What each conversation knows of the texts, as the JSON of [`super::delivery::Known`].
pub(super) const TOLD: &str = "instruction_marks";
pub const INSTRUCTIONS: Topic = Topic {
    name: "instructions",
    steps: &[
        "
        CREATE TABLE instructions (id TEXT PRIMARY KEY, version INTEGER NOT NULL, text TEXT NOT NULL) STRICT;
        CREATE TABLE instruction_versions (
            place TEXT NOT NULL,
            version INTEGER NOT NULL,
            time TEXT NOT NULL,
            what TEXT NOT NULL,
            agent TEXT,
            session TEXT,
            text TEXT NOT NULL,
            PRIMARY KEY (place, version)
        ) STRICT;
        CREATE TABLE instruction_chats (
            agent TEXT NOT NULL,
            session TEXT NOT NULL,
            project TEXT,
            folder TEXT,
            PRIMARY KEY (agent, session)
        ) STRICT;
    ",
        told_table!("instruction_marks"),
        "CREATE TABLE brought_instructions (list TEXT PRIMARY KEY, time TEXT NOT NULL, share TEXT NOT NULL) STRICT;",
    ],
};

pub fn text(database: &Connection, place: &str) -> Result<Text> {
    let find = "SELECT version, text FROM instructions WHERE id = ?";
    let found = database.query_row(find, [place], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
    let (version, text) = found.unwrap_or_default();
    Ok(Text { place: place.to_owned(), version, text })
}

pub fn texts(database: &Connection) -> Result<Vec<Text>> {
    let mut find =
        database.prepare_cached("SELECT id, version, text FROM instructions WHERE trim(text) != '' OR id = ?")?;
    let texts =
        find.query_map([GLOBAL], |row| Ok(Text { place: row.get(0)?, version: row.get(1)?, text: row.get(2)? }))?;
    Ok(texts.collect::<rusqlite::Result<_>>()?)
}

/// Stores the text as the present one and in the history.
pub fn save(change: &Change, Text { place, version, text }: &Text, what: What, by: Option<&Chat>) -> Result<()> {
    change.execute(
        "INSERT INTO instructions (id, version, text) VALUES (?, ?, ?)
         ON CONFLICT DO UPDATE SET version = excluded.version, text = excluded.text",
        params![place, version, text],
    )?;
    let what = serde_json::to_value(what)?;
    change.execute(
        "INSERT INTO instruction_versions (place, version, time, what, agent, session, text) VALUES (?, ?, ?, ?, ?, ?, ?)",
        params![
            place,
            version,
            Timestamp::now().to_string(),
            what.as_str(),
            by.map(|chat| &chat.agent),
            by.map(|chat| &chat.session),
            text
        ],
    )?;
    Ok(())
}

pub fn text_before(database: &Connection, place: &str, version: i64) -> Result<String> {
    let find = "SELECT text FROM instruction_versions WHERE place = ? AND version < ? ORDER BY version DESC LIMIT 1";
    Ok(database.query_row(find, params![place, version], |row| row.get(0)).optional()?.unwrap_or_default())
}

pub fn steps(database: &Connection, place: &str) -> Result<Vec<Step>> {
    let mut find = database.prepare_cached(
        "SELECT version, time, what, agent, session, text,
             coalesce(lag(text) OVER (ORDER BY version), '') AS before
         FROM instruction_versions WHERE place = ? ORDER BY version DESC",
    )?;
    let steps = find.query_map([place], |row| {
        let by: (Option<String>, Option<String>) = (row.get("agent")?, row.get("session")?);
        Ok(Step {
            version: row.get("version")?,
            time: parsed(row, "time")?,
            what: parsed(row, "what")?,
            by: by.0.zip(by.1).map(|(agent, session)| Chat { agent, session }),
            text: row.get("text")?,
            before: row.get("before")?,
        })
    })?;
    Ok(steps.collect::<rusqlite::Result<_>>()?)
}

/// A word or a time that is stored as text.
fn parsed<T: DeserializeOwned>(row: &Row, column: &str) -> rusqlite::Result<T> {
    let index = row.as_ref().column_index(column)?;
    serde_json::from_value(Value::String(row.get(index)?))
        .map_err(|error| rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(error)))
}

pub fn remove(change: &Change, place: &str) -> Result<()> {
    change.execute("DELETE FROM instructions WHERE id = ?", [place])?;
    change.execute("DELETE FROM instruction_versions WHERE place = ?", [place])?;
    change.execute("UPDATE instruction_chats SET project = NULL WHERE project = ?", [place])?;
    Ok(())
}

pub fn origin(database: &Connection, chat: &Chat) -> Result<Origin> {
    let find = "SELECT project, folder FROM instruction_chats WHERE agent = ? AND session = ?";
    let read = |row: &Row| Ok(Origin { project: row.get(0)?, folder: row.get(1)? });
    Ok(database.query_row(find, [&chat.agent, &chat.session], read).optional()?.unwrap_or_default())
}

/// What is not known now stays as it was.
pub fn keep_origin(change: &Change, chat: &Chat, Origin { project, folder }: &Origin) -> Result<()> {
    change.execute(
        "INSERT INTO instruction_chats (agent, session, project, folder) VALUES (?, ?, ?, ?)
         ON CONFLICT DO UPDATE SET project = coalesce(excluded.project, project), folder = coalesce(excluded.folder, folder)",
        params![chat.agent, chat.session, project, folder],
    )?;
    Ok(())
}

pub fn forget_origin(change: &Change, agent: &str, session: &str) -> Result<()> {
    change.execute("DELETE FROM instruction_chats WHERE agent = ? AND session = ?", [agent, session])?;
    Ok(())
}

/// The newest first.
pub fn brought(database: &Connection) -> Result<Vec<Share>> {
    let mut find = database.prepare_cached("SELECT share FROM brought_instructions ORDER BY time DESC, list")?;
    let shares = find.query_map([], |row| row.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(shares.iter().map(|share| serde_json::from_str(share)).collect::<Result<_, _>>()?)
}

pub fn bring(change: &Change, share: &Share) -> Result<()> {
    change.execute(
        "INSERT INTO brought_instructions (list, time, share) VALUES (?, ?, ?)
         ON CONFLICT DO UPDATE SET time = excluded.time, share = excluded.share",
        params![share.list, Timestamp::now().to_string(), serde_json::to_string(share)?],
    )?;
    Ok(())
}
