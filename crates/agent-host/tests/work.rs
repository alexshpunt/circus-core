//! The file `work.sqlite`, as a topic with its own tables uses it.

mod common;

use std::{
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Barrier},
    thread,
    time::Duration,
};

use agent_host::{
    extensions::Extensions,
    history::Store,
    journal::Journal,
    schema::Schema,
    server::Host,
    summaries::SettingsFile,
    work::{New, Stale, Topic, Work},
};
use anyhow::Result;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    net::TcpStream,
    time::timeout,
};

use common::{empty_history, hosts::Folder, records, serve};

const PATIENCE: Duration = Duration::from_secs(20);
const TABLE: &str = "CREATE TABLE notes (id TEXT PRIMARY KEY, version INTEGER NOT NULL, text TEXT NOT NULL) STRICT;";
const NOTES: &[Topic] = &[Topic { name: "notes", steps: &[TABLE] }];
/// The same topics in a newer host.
const NEWER: &[Topic] = &[
    Topic { name: "notes", steps: &[TABLE, "ALTER TABLE notes ADD COLUMN color TEXT NOT NULL DEFAULT 'white';"] },
    Topic { name: "plans", steps: &["CREATE TABLE plans (id TEXT PRIMARY KEY, version INTEGER NOT NULL) STRICT;"] },
];

struct Core {
    folder: Folder,
    journal: Arc<Journal>,
    work: Work,
}

impl Core {
    fn new(name: &str) -> Self {
        let folder = Folder::new(&format!("work-{name}"));
        let journal = Arc::new(Journal::create(&folder.0.join("journal")).unwrap());
        let work = Work::new(folder.0.join("work.sqlite"), NOTES, journal.clone());
        Self { folder, journal, work }
    }

    fn file(&self) -> PathBuf {
        self.folder.0.join("work.sqlite")
    }

    /// The host ends, and one with these topics starts.
    fn restart(&mut self, topics: &'static [Topic]) {
        self.work = Work::new(self.file(), topics, self.journal.clone());
    }

    fn add(&self, text: &str) -> New {
        let add = self.work.change(&NOTES[0], |change| {
            let new = change.add();
            change.execute(
                "INSERT INTO notes (id, version, text) VALUES (?, ?, ?)",
                params![new.id, new.version, text],
            )?;
            Ok(new)
        });
        add.unwrap()
    }

    fn save(&self, id: &str, from: i64, text: &str) -> Result<i64> {
        save(&self.work, id, from, text)
    }

    /// The texts with their versions, the oldest first.
    fn notes(&self) -> Vec<(String, i64)> {
        let read = self.work.read(|database| {
            let mut notes = database.prepare("SELECT text, version FROM notes ORDER BY id")?;
            let notes = notes.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(notes.collect::<rusqlite::Result<_>>()?)
        });
        read.unwrap()
    }

    fn texts(&self) -> Vec<String> {
        self.notes().into_iter().map(|(text, _)| text).collect()
    }

    fn backups(&self) -> Vec<PathBuf> {
        let files = fs::read_dir(self.folder.0.join("work-backups")).unwrap();
        let files = files.map(|file| file.unwrap().path());
        let mut files: Vec<_> = files.filter(|file| file.extension().is_some_and(|end| end == "sqlite")).collect();
        files.sort();
        files
    }

    /// The only backup becomes one of an earlier day.
    fn next_day(&self) -> PathBuf {
        let backups = self.backups();
        let [today] = &backups[..] else { panic!("one for each day") };
        let former = today.with_file_name("2020-01-01T00-00-00.000000Z.sqlite");
        fs::rename(today, &former).unwrap();
        former
    }

    fn told(&self) -> Vec<Value> {
        let notes = records(&self.journal).into_iter().map(|note| note["message"].clone());
        notes.filter(|note| note["method"] == "_circus/work_changed").map(|note| note["params"].clone()).collect()
    }
}

fn save(work: &Work, id: &str, from: i64, text: &str) -> Result<i64> {
    work.change(&NOTES[0], |change| {
        // Before the check on purpose: a refused save must take this back too.
        change.execute("UPDATE notes SET text = ? WHERE id = ?", [text, id])?;
        let version = change.replace("notes", id, from)?;
        change.execute("UPDATE notes SET version = ? WHERE id = ?", params![version, id])?;
        Ok(version)
    })
}

#[test]
fn a_save_from_an_old_version_changes_nothing() {
    let core = Core::new("stale");
    let New { id, version } = core.add("One");
    let second = core.save(&id, version, "Two").unwrap();
    let told = core.told();

    let error = core.save(&id, version, "Three").unwrap_err();
    assert_eq!(error.downcast_ref::<Stale>().unwrap().current, Some(second));
    assert_eq!(core.notes(), [("Two".to_owned(), second)]);
    assert_eq!(core.told(), told, "the windows hear only of what is stored");

    let remove = core.work.change(&NOTES[0], |change| {
        change.replace("notes", &id, second)?;
        Ok(change.execute("DELETE FROM notes WHERE id = ?", [&id])?)
    });
    assert_eq!(remove.unwrap(), 1);
    let error = core.save(&id, second, "Four").unwrap_err();
    assert_eq!(error.downcast_ref::<Stale>().unwrap().current, None);
}

/// Each writer has the file open for itself, so the lock of the file has to hold, too.
#[test]
fn only_one_of_two_writers_at_the_same_time_wins() {
    let core = Core::new("writers");
    let New { id, mut version } = core.add("Begin");
    let writers = ["one", "two"].map(|name| (name, Work::new(core.file(), NOTES, core.journal.clone())));
    for _ in 0..20 {
        let start = Barrier::new(writers.len());
        let results = thread::scope(|scope| {
            let run = |(name, work)| {
                let (start, id) = (&start, &id);
                scope.spawn(move || {
                    start.wait();
                    (name, save(work, id, version, name))
                })
            };
            let threads: Vec<_> = writers.iter().map(|(name, work)| run((*name, work))).collect();
            threads.into_iter().map(|thread| thread.join().unwrap()).collect::<Vec<_>>()
        });
        let (won, lost): (Vec<_>, Vec<_>) = results.into_iter().partition(|(_, result)| result.is_ok());
        assert_eq!((won.len(), lost.len()), (1, 1));
        assert!(lost[0].1.as_ref().unwrap_err().is::<Stale>());
        version = *won[0].1.as_ref().unwrap();
        assert_eq!(core.notes(), [(won[0].0.to_owned(), version)]);
    }
}

#[test]
fn a_damaged_file_comes_back_from_the_newest_good_backup() {
    let mut core = Core::new("damage");
    let New { id, version } = core.add("Kept");
    let lost = core.save(&id, version, "Lost").unwrap();
    let backups = core.backups();
    let [backup] = &backups[..] else { panic!("the first change of a day makes one") };
    let day = &backup.file_name().unwrap().to_str().unwrap()[.."2026-12-30".len()];
    fs::write(backup.with_file_name(format!("{day}T23-59-59.999999Z.sqlite")), "damaged too").unwrap();
    let told = core.told().len();

    // While the host runs.
    let length = fs::metadata(core.file()).unwrap().len();
    fs::write(core.file(), vec![b'x'; length as usize]).unwrap();
    assert!(core.work.read(|database| Ok(database.query_row("SELECT count(*) FROM notes", [], |_| Ok(()))?)).is_err());
    assert_eq!(core.notes(), [("Kept".to_owned(), version)]);
    assert_eq!(core.told()[told..], [json!({})], "the windows read everything again");
    assert!(core.save(&id, lost, "From the lost version").is_err());
    let next = core.save(&id, version, "Next").unwrap();
    assert!(next > lost, "a lost version does not come again");

    // Between two hosts.
    core.restart(&[]);
    fs::write(core.file(), "").unwrap();
    core.restart(NOTES);
    assert_eq!(core.texts(), ["Kept"]);
    let files = fs::read_dir(&core.folder.0).unwrap().map(|file| file.unwrap().file_name().into_string().unwrap());
    assert_eq!(files.filter(|file| file.starts_with("work.sqlite.damaged-")).count(), 2, "a person can look into it");
}

#[test]
fn each_day_has_one_backup_and_seven_stay() {
    let core = Core::new("backups");
    core.add("Today");
    core.add("Also today");
    let first = core.backups();
    let [today] = &first[..] else { panic!("one for each day") };
    for day in 1..=8 {
        fs::copy(today, today.with_file_name(format!("2020-01-0{day}T00-00-00.000000Z.sqlite"))).unwrap();
    }
    fs::remove_file(today).unwrap();
    core.add("Tomorrow");
    let backups = core.backups();
    assert_eq!(backups.len(), 7);
    assert!(backups[0].ends_with("2020-01-03T00-00-00.000000Z.sqlite"), "the newest stay: {backups:?}");
}

#[test]
fn a_day_without_a_change_keeps_the_last_changes() {
    let mut core = Core::new("quiet-day");
    core.work.back_up().unwrap();
    let New { id, version } = core.add("First");
    core.next_day();
    core.work.back_up().unwrap();
    assert_eq!(core.backups().len(), 1, "nothing new to keep");

    // The times of some disks are coarse.
    thread::sleep(Duration::from_millis(50));
    core.save(&id, version, "Last").unwrap();
    for backup in core.backups().iter().filter(|backup| !backup.ends_with("2020-01-01T00-00-00.000000Z.sqlite")) {
        fs::remove_file(backup).unwrap();
    }
    core.work.back_up().unwrap();
    assert_eq!(core.backups().len(), 2);
    core.restart(&[]);
    fs::write(core.file(), "damaged").unwrap();
    core.restart(NOTES);
    assert_eq!(core.texts(), ["Last"]);
}

#[test]
fn a_damaged_file_makes_no_backup() {
    let mut core = Core::new("bad-copy");
    core.restart(NEWER);
    core.add("Kept");
    let good = core.next_day();
    let page = "SELECT rootpage, page_size FROM sqlite_master, pragma_page_size WHERE name = 'plans'";
    let page = |database: &Connection| Ok(database.query_row(page, [], |row| Ok((row.get(0)?, row.get(1)?)))?);
    let (number, size): (u32, u32) = core.work.read(page).unwrap();
    let (number, size) = (number as usize, size as usize);
    core.restart(NEWER);
    let mut bytes = fs::read(core.file()).unwrap();
    bytes[(number - 1) * size..number * size].fill(b'x');

    // Only the table of the plans is damaged, so the notes do not see it.
    core.work.read(|_| Ok(())).unwrap();
    fs::write(core.file(), bytes).unwrap();
    // A real change from outside, or SQLite goes on with the good pages in its memory.
    Connection::open(core.file()).unwrap().execute("UPDATE about SET file = 'other'", []).unwrap();
    core.add("Lost");
    assert_eq!(core.backups(), std::slice::from_ref(&good));

    assert!(core.work.back_up().is_err());
    assert_eq!(core.texts(), ["Kept"], "the next use takes the good backup");
    assert_eq!(core.backups(), [good]);
}

#[test]
fn an_older_host_loses_nothing_of_a_newer_one() {
    let mut core = Core::new("newer");
    core.add("Old");
    core.restart(NEWER);
    let fill = core.work.change(&NEWER[1], |change| {
        let New { id, version } = change.add();
        change.execute("INSERT INTO plans (id, version) VALUES (?, ?)", params![id, version])?;
        Ok(change.execute("UPDATE notes SET color = 'red'", [])?)
    });
    assert_eq!(fill.unwrap(), 1);

    core.restart(NOTES);
    core.add("From the older host");
    core.restart(NEWER);
    let read = |sql: &str| core.work.read(|database| Ok(database.query_row(sql, [], |row| row.get::<_, String>(0))?));
    assert_eq!(read("SELECT group_concat(color, ' ' ORDER BY id) FROM notes").unwrap(), "red white");
    assert_eq!(read("SELECT CAST(count(*) AS TEXT) FROM plans").unwrap(), "1");
}

#[test]
fn one_query_reads_the_history_too() {
    let core = Core::new("history");
    core.add("Note");
    let history = core.folder.0.join("history.sqlite");
    let _running = Store::open(&history).unwrap();
    let database = Connection::open_with_flags(history, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    database.execute("ATTACH ? AS work", [core.file().to_str().unwrap()]).unwrap();
    let both = "SELECT (SELECT text FROM work.notes), (SELECT count(*) FROM main.sqlite_master) > 0";
    let row = database.query_row(both, [], |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))).unwrap();
    assert_eq!(row, ("Note".to_owned(), true));
    assert!(database.execute("DELETE FROM work.notes", []).is_err());
}

/// The live journal of one window, after everything that was there before.
async fn open_window(address: SocketAddr) -> Lines<BufReader<TcpStream>> {
    let mut connection = TcpStream::connect(address).await.unwrap();
    connection.write_all(b"GET /journal HTTP/1.1\r\nhost: circus\r\n\r\n").await.unwrap();
    let mut lines = BufReader::new(connection).lines();
    until_line(&mut lines, "caught up").await;
    lines
}

async fn until_line(lines: &mut Lines<BufReader<TcpStream>>, text: &str) -> String {
    let find = async {
        loop {
            let line = lines.next_line().await.unwrap().expect("the journal goes on");
            if line.contains(text) {
                return line;
            }
        }
    };
    timeout(PATIENCE, find).await.unwrap_or_else(|_| panic!("no line with {text}"))
}

#[tokio::test]
async fn each_open_window_hears_of_a_change() {
    let core = Core::new("windows");
    core.work.read(|_| Ok(())).unwrap();
    let settings = Arc::new(SettingsFile::open(&core.folder.0.join("settings.json")).unwrap());
    let schema = Arc::new(Schema::pinned());
    let host = Host::new(Vec::new(), Extensions::default(), core.journal.clone(), schema, empty_history(), settings);
    let address = serve(host).await;
    let mut windows = [open_window(address).await, open_window(address).await];

    let id = core.add("Secret").id;
    for window in &mut windows {
        let line = until_line(window, "_circus/work_changed").await;
        let note: Value = serde_json::from_str(line.strip_prefix("data: ").unwrap()).unwrap();
        assert_eq!(note["message"]["params"], json!({ "topic": "notes", "ids": [id] }));
        assert!(!line.contains("Secret"));
    }
}

/// Runs the real program without a window.
fn run_host(folder: &Path) -> String {
    let program = Path::new(env!("CARGO_BIN_EXE_agent-host"));
    // On Windows, the host makes a link to the program of the core, so it needs one that is there.
    let mut host = Command::new(program)
        .arg("host")
        .args([&folder.join("host.sock"), folder, program])
        .env("HOME", folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let file = folder.join("work.sqlite");
    let read = || -> rusqlite::Result<String> {
        Connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_ONLY)?.query_row(
            "SELECT file FROM about",
            [],
            |row| row.get(0),
        )
    };
    let id = (0..PATIENCE.as_millis() / 20).find_map(|_| {
        thread::sleep(Duration::from_millis(20));
        read().ok()
    });
    drop(host.stdin.take());
    assert!(host.wait().unwrap().success());
    id.expect("the host makes the file")
}

#[test]
fn the_host_keeps_the_file_over_a_restart() {
    let folder = Folder::new("work-host");
    let first = run_host(&folder.0);
    assert_eq!(run_host(&folder.0), first);
}
