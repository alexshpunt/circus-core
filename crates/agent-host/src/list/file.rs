//! The file of the list and its backups. The whole list of the user depends on this file, so a damaged one is replaced
//! by the newest good backup.

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Error, Result};
use jiff::Timestamp;
use rusqlite::{Connection, ErrorCode, OptionalExtension, TransactionBehavior, backup::Backup, params};
use uuid::Uuid;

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
/// What a removed row was. An older host writes only its ID, and then these are empty.
const REMOVED_COLUMNS: &str = "
    ALTER TABLE removed ADD COLUMN parent TEXT;
    ALTER TABLE removed ADD COLUMN identity TEXT;
    ALTER TABLE removed ADD COLUMN private INTEGER;
";
const WAIT_FOR_LOCK: Duration = Duration::from_secs(5);
const KEPT_BACKUPS: usize = 7;
/// The lost changes after a backup had numbers too. The next ones are at least so much higher.
const LOST_CHANGES: i64 = 1_000_000;
const DATE_LENGTH: usize = "2026-12-29".len();

enum State {
    Missing,
    Damaged,
    Good(Connection),
}

/// Whether the file itself is the reason.
pub fn is_damage(error: &Error) -> bool {
    let code = error.downcast_ref::<rusqlite::Error>().and_then(rusqlite::Error::sqlite_error_code);
    matches!(code, Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase))
}

/// Opens the list. Without a good file it takes the newest good backup, or it begins an empty list.
pub fn open(path: &Path) -> Result<Connection> {
    let mut database = open_any(path)?;
    // Another host can do the same now.
    let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let find = "SELECT 1 FROM pragma_table_info('removed') WHERE name = 'private'";
    if change.query_row(find, [], |_| Ok(())).optional()?.is_none() {
        change.execute_batch(REMOVED_COLUMNS)?;
    }
    change.commit()?;
    Ok(database)
}

fn open_any(path: &Path) -> Result<Connection> {
    match examine(path)? {
        State::Good(database) => return Ok(database),
        State::Damaged => set_aside(path)?,
        State::Missing => {}
    }
    for backup in backups(path)?.iter().rev() {
        if let State::Good(database) = examine(backup)? {
            drop(database);
            println!("The list comes back from {}", backup.display());
            return restore(path, backup);
        }
    }
    let mut database = connect(path)?;
    let change = database.transaction()?;
    change.execute_batch(TABLES)?;
    // The numbers begin with the time, so that those of a lost list are lower.
    let about = params![Uuid::now_v7().to_string(), Uuid::now_v7().to_string(), Timestamp::now().as_microsecond()];
    change.execute("INSERT INTO about (list, generation, rev) VALUES (?, ?, ?)", about)?;
    change.commit()?;
    Ok(database)
}

fn connect(path: &Path) -> Result<Connection> {
    let database = Connection::open(path)?;
    database.busy_timeout(WAIT_FOR_LOCK)?;
    Ok(database)
}

fn examine(path: &Path) -> Result<State> {
    if !path.try_exists()? {
        return Ok(State::Missing);
    }
    let database = connect(path)?;
    match is_whole(&database) {
        Ok(true) => Ok(State::Good(database)),
        Ok(false) => Ok(State::Damaged),
        Err(error) if is_damage(&error) => Ok(State::Damaged),
        // Such as a lock. A good file must not go away because of it.
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

fn is_whole(database: &Connection) -> Result<bool> {
    let verdict: String = database.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    let find_table = "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'about'";
    let has_table = database.query_row(find_table, [], |_| Ok(())).optional()?.is_some();
    // An empty file is a good database without tables.
    Ok(verdict == "ok" && has_table && database.query_row("SELECT 1 FROM about", [], |_| Ok(())).optional()?.is_some())
}

/// Nothing is deleted: a person can still look into it.
fn set_aside(path: &Path) -> Result<()> {
    let time = now();
    // SQLite would put its journal into the next file.
    for end in ["", "-journal"] {
        let damaged = PathBuf::from(format!("{}{end}", path.display()));
        let aside = PathBuf::from(format!("{}.damaged-{time}{end}", path.display()));
        match fs::rename(&damaged, &aside) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(error).context("keep the damaged list");
            }
            _ => {}
        }
    }
    println!("The list {} is damaged and stays beside the new one", path.display());
    Ok(())
}

fn restore(path: &Path, backup: &Path) -> Result<Connection> {
    let new = path.with_extension("new");
    fs::copy(backup, &new)?;
    let database = connect(&new)?;
    database.execute_batch("UPDATE rows SET old_rev = rev; UPDATE parts SET old_rev = rev;")?;
    let next = params![Uuid::now_v7().to_string(), LOST_CHANGES, Timestamp::now().as_microsecond()];
    database.execute("UPDATE about SET generation = ?, rev = max(rev + ?, ?)", next)?;
    drop(database);
    fs::rename(&new, path)?;
    connect(path)
}

/// The backups, the oldest first.
fn backups(path: &Path) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(backup_folder(path)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let files = entries.map(|entry| Ok(entry?.path())).collect::<io::Result<Vec<_>>>()?;
    let mut backups: Vec<_> =
        files.into_iter().filter(|file| file.extension().is_some_and(|end| end == "sqlite")).collect();
    backups.sort();
    Ok(backups)
}

fn backup_folder(path: &Path) -> PathBuf {
    path.with_file_name("list-backups")
}

fn now() -> String {
    Timestamp::now().strftime("%Y-%m-%dT%H-%M-%S%.6fZ").to_string()
}

/// Makes the backup of this day, if it is not there.
pub fn back_up_daily(database: &Connection, path: &Path) -> Result<()> {
    let today = &now()[..DATE_LENGTH];
    let is_there =
        backups(path)?.last().and_then(|last| last.file_name()?.to_str()?.get(..DATE_LENGTH).map(|day| day == today));
    if is_there == Some(true) { Ok(()) } else { back_up(database, path) }
}

/// An empty list never takes the place of a backup.
pub fn back_up(database: &Connection, path: &Path) -> Result<()> {
    if database.query_row("SELECT 1 FROM rows", [], |_| Ok(())).optional()?.is_none() {
        return Ok(());
    }
    let folder = backup_folder(path);
    fs::create_dir_all(&folder)?;
    let (new, name) = (folder.join("new"), format!("{}.sqlite", now()));
    // A crash can leave half of one.
    let _ = fs::remove_file(&new);
    let mut copy = Connection::open(&new)?;
    Backup::new(database, &mut copy)?.run_to_completion(i32::MAX, Duration::ZERO, None)?;
    drop(copy);
    fs::rename(&new, folder.join(name))?;
    let all = backups(path)?;
    for old in &all[..all.len().saturating_sub(KEPT_BACKUPS)] {
        fs::remove_file(old)?;
    }
    Ok(())
}
