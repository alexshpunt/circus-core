//! The user deletes the history of a closed chat for good. Its forks go with it, because they read its part. SQLite
//! writes zeros over the rows that it deletes, and the log becomes empty. Pieces can stay in unused parts of the pages.

use std::{
    collections::HashSet,
    error::Error,
    fmt::{self, Display, Formatter},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use rusqlite::{Connection, ErrorCode, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::Value;

use super::{
    prompts,
    search::MESSAGES_INDEX,
    store::{About, Conversation, Store},
};
use crate::pi::Recordings;

/// A deleted conversation. Without this row, the last words of its agent would begin a new history. It goes away when
/// the user opens the session again.
const DELETED_TABLE: &str = "
    CREATE TABLE IF NOT EXISTS deleted (
        agent TEXT NOT NULL,
        session TEXT NOT NULL,
        time TEXT NOT NULL,
        PRIMARY KEY (agent, session)
    ) STRICT;
    CREATE TRIGGER IF NOT EXISTS begin_again AFTER DELETE ON closed BEGIN
        DELETE FROM deleted WHERE agent = OLD.agent AND session = OLD.session;
    END;
";
/// Each other table with a session has text of the user or belongs to such a text. Also the ones of older and newer
/// hosts. These two have only names and times: the windows must still take a deleted chat away.
const TABLES_TO_CLEAR: &str = "
    SELECT tables.name FROM sqlite_schema AS tables, pragma_table_info(tables.name) AS columns
    WHERE tables.type = 'table' AND columns.name = 'session' AND tables.name NOT IN ('closed', 'deleted')
";
/// The search reads the file for some seconds, and SQLite cannot empty the log meanwhile.
const WAIT_FOR_READERS: Duration = Duration::from_secs(20);
const LOOK_AGAIN: Duration = Duration::from_millis(50);

/// A chat that reads a part of its messages from another one.
#[derive(Debug, PartialEq, Serialize)]
pub struct Fork {
    pub agent: String,
    pub session: String,
    /// Nothing if the chat is open. The windows know its title.
    pub title: Option<String>,
    pub closed: bool,
}

/// How much text a closed chat has in the file.
#[derive(Debug, PartialEq, Serialize)]
pub struct Size {
    pub agent: String,
    pub session: String,
    pub bytes: i64,
}

/// Why a history stays as it is.
#[derive(Debug, PartialEq)]
pub enum Kept {
    Open {
        session: String,
    },
    /// The user did not agree to delete these forks.
    OtherForks,
}

impl Display for Kept {
    fn fmt(&self, to: &mut Formatter) -> fmt::Result {
        match self {
            Self::Open { session } => write!(to, "The chat {session} is not closed"),
            Self::OtherForks => write!(to, "The forks of the chat changed meanwhile"),
        }
    }
}

impl Error for Kept {}

impl Store {
    /// All forks of the conversation, also the forks of its forks.
    pub fn forks(&self, of: Conversation) -> Result<Vec<Fork>> {
        forks(&self.database(), of)
    }

    pub fn closed_sizes(&self) -> Result<Vec<Size>> {
        // It can read for seconds, so the chats do not wait for it.
        let database = self.reader()?;
        let mut query = database.prepare(
            "SELECT agent, session, (
                SELECT COALESCE(SUM(octet_length(item)), 0) FROM items
                WHERE items.agent = closed.agent AND items.session = closed.session
            )
            FROM closed WHERE (agent, session) NOT IN (SELECT agent, session FROM deleted)",
        )?;
        let rows =
            query.query_map([], |row| Ok(Size { agent: row.get(0)?, session: row.get(1)?, bytes: row.get(2)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The sessions that go with this one. Fails with [`Kept`] if they must stay. `agreed` has the forks that the user saw.
    pub fn to_delete(&self, of: Conversation, agreed: &[String]) -> Result<Vec<String>> {
        to_delete(&self.database(), of, agreed)
    }

    /// Deletes the conversation and its forks, with the recordings that no other conversation has.
    pub fn delete(&self, of: Conversation, agreed: &[String], recordings: Option<&Recordings>) -> Result<()> {
        {
            let mut database = self.database();
            // A search makes it too. Without it, each recording needs a look into the whole file.
            database.execute_batch(MESSAGES_INDEX)?;
            let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let sessions = to_delete(&change, of, agreed)?;
            let mut named = HashSet::new();
            for session in &sessions {
                named.extend(recordings_of(&change, Conversation { session, ..of })?);
            }
            for table in tables_to_clear(&change)? {
                let mut query = change.prepare(&format!(r#"DELETE FROM "{table}" WHERE agent = ? AND session = ?"#))?;
                for session in &sessions {
                    query.execute(params![of.agent, session])?;
                }
            }
            prompts::drop_unused(&change)?;
            for session in &sessions {
                change.execute(
                    "INSERT OR REPLACE INTO deleted (agent, session, time) VALUES (?, ?, datetime('now'))",
                    params![of.agent, session],
                )?;
            }
            if let Some(recordings) = recordings {
                for path in named {
                    if !is_named(&change, &path)? {
                        // If this fails, the chat stays, and the user can delete it again.
                        recordings.remove(&path).with_context(|| format!("remove {}", path.display()))?;
                    }
                }
            }
            change.commit()?;
        }
        if !self.empty_log()? {
            println!("The log of the history still has a deleted chat. The next start of the host empties it");
        }
        Ok(())
    }

    /// The log keeps the former pages until SQLite writes over them.
    fn empty_log(&self) -> Result<bool> {
        let end = Instant::now() + WAIT_FOR_READERS;
        while !empty_log(self.path())? {
            if Instant::now() > end {
                return Ok(false);
            }
            thread::sleep(LOOK_AGAIN);
        }
        Ok(true)
    }
}

/// After all other tables, because it stops what a deleted conversation would write into them.
pub(super) fn prepare(database: &Connection) -> Result<()> {
    database.pragma_update(None, "secure_delete", "ON")?;
    database.execute_batch(DELETED_TABLE)?;
    for table in tables_to_clear(database)? {
        database.execute_batch(&format!(
            r#"CREATE TRIGGER IF NOT EXISTS "{table}_after_deletion" BEFORE INSERT ON "{table}"
            WHEN EXISTS (SELECT 1 FROM deleted WHERE agent = NEW.agent AND session = NEW.session)
            BEGIN SELECT RAISE(IGNORE); END"#
        ))?;
    }
    Ok(())
}

/// Does not wait for others, so that the chats go on. Returns whether the log is empty now.
pub(super) fn empty_log(path: &Path) -> Result<bool> {
    let database = Connection::open(path)?;
    database.busy_timeout(Duration::ZERO)?;
    match database.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get::<_, bool>(0)) {
        Ok(is_busy) => Ok(!is_busy),
        // Another process holds the whole file, such as a host that ends. Then there is no row.
        Err(error) if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn tables_to_clear(database: &Connection) -> Result<Vec<String>> {
    let mut query = database.prepare(TABLES_TO_CLEAR)?;
    let names = query.query_map([], |row| row.get(0))?;
    Ok(names.collect::<rusqlite::Result<_>>()?)
}

fn forks(database: &Connection, of: Conversation) -> Result<Vec<Fork>> {
    let mut query = database.prepare_cached(
        "WITH RECURSIVE family (session) AS (
            SELECT session FROM forks WHERE agent = ?1 AND source = ?2
            UNION
            SELECT forks.session FROM forks JOIN family ON forks.agent = ?1 AND forks.source = family.session
        )
        SELECT family.session, about, closed.session IS NOT NULL FROM family
            LEFT JOIN closed ON closed.agent = ?1 AND closed.session = family.session
            LEFT JOIN closed_chats ON closed_chats.agent = ?1 AND closed_chats.session = closed.session",
    )?;
    let rows = query.query_map(params![of.agent, of.session], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    rows.map(|row| {
        let (session, about, closed): (_, Option<String>, _) = row?;
        let about: About = about.map(|about| serde_json::from_str(&about)).transpose()?.unwrap_or_default();
        Ok(Fork { agent: of.agent.to_owned(), session, title: about.title, closed })
    })
    .collect()
}

fn to_delete(database: &Connection, of: Conversation, agreed: &[String]) -> Result<Vec<String>> {
    let forks = forks(database, of)?;
    let now: HashSet<_> = forks.iter().map(|fork| &fork.session).collect();
    if now != agreed.iter().collect() {
        return Err(Kept::OtherForks.into());
    }
    let is_closed = database
        .prepare_cached("SELECT 1 FROM closed WHERE agent = ? AND session = ?")?
        .exists(params![of.agent, of.session])?;
    let open =
        if is_closed { forks.iter().find(|fork| !fork.closed).map(|fork| &*fork.session) } else { Some(of.session) };
    if let Some(session) = open {
        return Err(Kept::Open { session: session.to_owned() }.into());
    }
    Ok(forks.into_iter().map(|fork| fork.session).chain([of.session.to_owned()]).collect())
}

/// The files that the messages and the transcripts of this session name.
fn recordings_of(change: &Transaction, of: Conversation) -> Result<HashSet<PathBuf>> {
    let mut query = change.prepare_cached("SELECT recording FROM transcripts WHERE agent = ? AND session = ?")?;
    let paths = query.query_map(params![of.agent, of.session], |row| row.get::<_, String>(0))?;
    let mut named = paths.map(|path| Ok(path?.into())).collect::<Result<HashSet<PathBuf>>>()?;
    let mut query = change.prepare_cached(
        "SELECT item FROM items
        WHERE agent = ? AND session = ? AND key GLOB 'messageId/*' AND instr(item, 'resource_link') > 0",
    )?;
    let texts = query.query_map(params![of.agent, of.session], |row| row.get::<_, String>(0))?;
    for text in texts {
        let item: Value = serde_json::from_str(&text?)?;
        let blocks = item["content"].as_array().into_iter().flatten();
        named.extend(blocks.filter_map(|block| block["uri"].as_str()?.strip_prefix("file://")).map(PathBuf::from));
    }
    Ok(named)
}

/// Whether a conversation still has the recording. The name of the file is enough: the host gives each one its own.
fn is_named(change: &Transaction, recording: &Path) -> Result<bool> {
    let name = recording.file_name().unwrap_or_default().to_string_lossy();
    let mut query = change.prepare_cached(
        "SELECT 1 FROM items WHERE key GLOB 'messageId/*' AND instr(item, ?1) > 0
        UNION ALL SELECT 1 FROM transcripts WHERE instr(recording, ?1) > 0",
    )?;
    Ok(query.exists([name])?)
}
