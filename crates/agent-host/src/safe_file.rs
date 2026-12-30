//! A database with backups, for small data that nobody may lose. A damaged file is replaced by the newest good backup.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use anyhow::{Context, Error, Result};
use jiff::Timestamp;
use rusqlite::{Connection, ErrorCode, OptionalExtension, Transaction, backup::Backup, ffi};

const WAIT_FOR_LOCK: Duration = Duration::from_secs(5);
const KEPT_BACKUPS: usize = 7;
const DATE_LENGTH: usize = "2026-12-29".len();

/// What one kind of file has in it.
pub trait Content {
    /// For the folder of the backups and for the messages, such as `list`.
    const NAME: &'static str;

    /// Fills a new file. It must have the table `about` with a row: without them, a file counts as damaged.
    fn create(&self, change: &Transaction) -> Result<()>;

    /// Changes the copy of a backup before it takes the place of the file.
    fn restore(&self, copy: &Connection) -> Result<()>;

    /// Runs each time that the file opens, also for a new and a restored one.
    fn open(&self, _database: &mut Connection) -> Result<()> {
        Ok(())
    }

    /// An empty file must not push out the backups of a full one.
    fn is_empty(&self, _database: &Connection) -> Result<bool> {
        Ok(false)
    }
}

pub struct SafeFile<C> {
    path: PathBuf,
    content: C,
    /// Opened at the first use, and again after damage. A file that does not open must not stop the agents.
    database: Mutex<Option<Connection>>,
}

enum State {
    Missing,
    Damaged,
    Good(Connection),
}

impl<C: Content> SafeFile<C> {
    pub fn new(path: PathBuf, content: C) -> Self {
        Self { path, content, database: Mutex::default() }
    }

    /// Runs the work with the open file. Only one work runs at a time.
    pub fn with<T>(&self, work: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut place = self.database.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut database = match place.take() {
            Some(database) => database,
            None => self.open()?,
        };
        let result = work(&mut database);
        // The next use looks for a backup.
        if !result.as_ref().is_err_and(is_damage) {
            *place = Some(database);
        }
        result
    }

    pub fn content(&self) -> &C {
        &self.content
    }

    fn open(&self) -> Result<Connection> {
        let mut database = self.find()?;
        self.content.open(&mut database)?;
        Ok(database)
    }

    /// Without a good file it takes the newest good backup, or it begins an empty file.
    fn find(&self) -> Result<Connection> {
        match examine(&self.path)? {
            State::Good(database) => return Ok(database),
            State::Damaged => self.set_aside()?,
            State::Missing => {}
        }
        for backup in self.backups()?.iter().rev() {
            if let State::Good(database) = examine(backup)? {
                drop(database);
                println!("The file {} comes back from {}", self.path.display(), backup.display());
                return self.restore(backup);
            }
        }
        let mut database = connect(&self.path)?;
        let change = database.transaction()?;
        self.content.create(&change)?;
        change.commit()?;
        Ok(database)
    }

    /// Nothing is deleted: a person can still look into it.
    fn set_aside(&self) -> Result<()> {
        let path = self.path.display();
        let time = now();
        // SQLite would put its journal into the next file.
        for end in ["", "-journal"] {
            let damaged = PathBuf::from(format!("{path}{end}"));
            let aside = PathBuf::from(format!("{path}.damaged-{time}{end}"));
            match fs::rename(&damaged, &aside) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(error).with_context(|| format!("keep the damaged file {path}"));
                }
                _ => {}
            }
        }
        println!("The file {path} is damaged and stays beside the new one");
        Ok(())
    }

    fn restore(&self, backup: &Path) -> Result<Connection> {
        let new = self.path.with_extension("new");
        fs::copy(backup, &new)?;
        let copy = connect(&new)?;
        self.content.restore(&copy)?;
        drop(copy);
        fs::rename(&new, &self.path)?;
        connect(&self.path)
    }

    /// The backups, the oldest first.
    fn backups(&self) -> Result<Vec<PathBuf>> {
        let entries = match fs::read_dir(self.backup_folder()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            entries => entries?,
        };
        let files = entries.map(|entry| Ok(entry?.path())).collect::<io::Result<Vec<_>>>()?;
        let mut backups: Vec<_> =
            files.into_iter().filter(|file| file.extension().is_some_and(|end| end == "sqlite")).collect();
        backups.sort();
        Ok(backups)
    }

    fn backup_folder(&self) -> PathBuf {
        self.path.with_file_name(format!("{}-backups", C::NAME))
    }

    /// Makes the backup of this day, if it is not there. Call it after a change is stored: a full disk can stop only
    /// the backup.
    pub fn back_up_daily(&self, database: &Connection) {
        let result = self.has_backup_of_today().and_then(|has| if has { Ok(()) } else { self.back_up(database) });
        if let Err(error) = result {
            println!("The file {} has no new backup: {error:#}", self.path.display());
        }
    }

    /// Keeps the changes that came after the backup of an earlier day, also if no change follows them. A file without a
    /// backup has nothing to keep yet, because its first change makes one.
    pub fn back_up_former_day(&self) -> Result<()> {
        self.with(|database| {
            let backups = self.backups()?;
            let Some(last) = backups.last() else { return Ok(()) };
            let has_news = fs::metadata(&self.path)?.modified()? > fs::metadata(last)?.modified()?;
            if has_news && !self.has_backup_of_today()? { self.back_up(database) } else { Ok(()) }
        })
    }

    fn has_backup_of_today(&self) -> Result<bool> {
        let today = &now()[..DATE_LENGTH];
        let backups = self.backups()?;
        let last = backups.last().and_then(|last| last.file_name()?.to_str());
        Ok(last.is_some_and(|name| name.starts_with(today)))
    }

    /// Fails if the file is damaged, so that bad copies do not push out the good ones.
    pub fn back_up(&self, database: &Connection) -> Result<()> {
        if self.content.is_empty(database)? {
            return Ok(());
        }
        let folder = self.backup_folder();
        fs::create_dir_all(&folder)?;
        let (new, name) = (folder.join("new"), format!("{}.sqlite", now()));
        // A crash can leave half of one.
        let _ = fs::remove_file(&new);
        let mut copy = Connection::open(&new)?;
        Backup::new(database, &mut copy)?.run_to_completion(i32::MAX, Duration::ZERO, None)?;
        if !is_whole(&copy)? {
            let damage = ffi::Error::new(ffi::SQLITE_CORRUPT);
            return Err(rusqlite::Error::SqliteFailure(damage, None).into());
        }
        drop(copy);
        fs::rename(&new, folder.join(name))?;
        let all = self.backups()?;
        for old in &all[..all.len().saturating_sub(KEPT_BACKUPS)] {
            fs::remove_file(old)?;
        }
        Ok(())
    }
}

/// Whether the file itself is the reason.
fn is_damage(error: &Error) -> bool {
    let code = error.downcast_ref::<rusqlite::Error>().and_then(rusqlite::Error::sqlite_error_code);
    matches!(code, Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase))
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

fn now() -> String {
    Timestamp::now().strftime("%Y-%m-%dT%H-%M-%S%.6fZ").to_string()
}
