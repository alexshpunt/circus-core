//! What the file of the list has in it. The whole list of the user depends on this file.

use anyhow::Result;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use uuid::Uuid;

use crate::safe_file::Content;

/// An older host can use the file too, so a new version only adds tables and columns.
const TABLES: &str = "
    CREATE TABLE about (list TEXT NOT NULL, generation TEXT NOT NULL, rev INTEGER NOT NULL) STRICT;
    CREATE TABLE rows (
        id TEXT PRIMARY KEY,
        kind TEXT NOT NULL,
        parent TEXT,
        position REAL NOT NULL,
        fields TEXT NOT NULL,
        identity TEXT UNIQUE,
        rev INTEGER NOT NULL,
        old_rev INTEGER
    ) STRICT;
    CREATE TABLE parts (
        row TEXT NOT NULL,
        key TEXT NOT NULL,
        value TEXT,
        rev INTEGER NOT NULL,
        old_rev INTEGER,
        expires TEXT,
        PRIMARY KEY (row, key)
    ) STRICT;
    CREATE TABLE removed (id TEXT PRIMARY KEY, rev INTEGER NOT NULL) STRICT;
    CREATE TABLE operations (
        seq INTEGER PRIMARY KEY,
        id TEXT NOT NULL,
        time TEXT NOT NULL,
        window TEXT,
        name TEXT NOT NULL
    ) STRICT;
    CREATE TABLE changes (operation INTEGER NOT NULL, row TEXT NOT NULL, change TEXT NOT NULL) STRICT;
    CREATE INDEX changes_of_operation ON changes (operation);
    CREATE TABLE applied (id TEXT PRIMARY KEY, time TEXT NOT NULL, answer TEXT NOT NULL) STRICT;
    CREATE TABLE imports (id TEXT PRIMARY KEY, rev INTEGER NOT NULL) STRICT;
    CREATE TABLE imported (
        import TEXT NOT NULL,
        old TEXT NOT NULL,
        row TEXT NOT NULL,
        rev INTEGER NOT NULL,
        PRIMARY KEY (import, old)
    ) STRICT;
";
/// The lost changes after a backup had numbers too. The next ones are at least so much higher.
const LOST_CHANGES: i64 = 1_000_000;

pub struct Rows;

impl Content for Rows {
    const NAME: &'static str = "list";

    fn create(&self, change: &Transaction) -> Result<()> {
        change.execute_batch(TABLES)?;
        // The numbers begin with the time, so that those of a lost list are lower.
        let about = params![Uuid::now_v7().to_string(), Uuid::now_v7().to_string(), Timestamp::now().as_microsecond()];
        change.execute("INSERT INTO about (list, generation, rev) VALUES (?, ?, ?)", about)?;
        Ok(())
    }

    fn restore(&self, copy: &Connection) -> Result<()> {
        copy.execute_batch("UPDATE rows SET old_rev = rev; UPDATE parts SET old_rev = rev;")?;
        let next = params![Uuid::now_v7().to_string(), LOST_CHANGES, Timestamp::now().as_microsecond()];
        copy.execute("UPDATE about SET generation = ?, rev = max(rev + ?, ?)", next)?;
        Ok(())
    }

    fn is_empty(&self, database: &Connection) -> Result<bool> {
        Ok(database.query_row("SELECT 1 FROM rows", [], |_| Ok(())).optional()?.is_none())
    }
}
