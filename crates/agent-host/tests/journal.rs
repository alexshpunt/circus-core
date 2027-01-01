//! What a window gets that connects while the host works.

use std::{
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::Duration,
};

use agent_host::journal::{Direction, Entry, Journal, Limits, Line, Reader};
use serde_json::{Value, json};
use tokio::time::timeout;

const PATIENCE: Duration = Duration::from_secs(15);
/// More than the reader takes from the file at once.
const LONG_MESSAGE: usize = 1024 * 1024;

fn journal(name: &str) -> Arc<Journal> {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    Arc::new(Journal::create(&folder).unwrap())
}

fn write(journal: &Journal, message: Value) {
    let entry = Entry { message: Some(message), ..Entry::new("fake", Direction::FromAgent) };
    journal.append(&entry).unwrap();
}

async fn next(reader: &mut Reader) -> (usize, Value) {
    let line = timeout(PATIENCE, reader.next()).await;
    parse(line.expect("the line arrives").unwrap().unwrap())
}

fn parse(line: Line) -> (usize, Value) {
    let mut record: Value = serde_json::from_str(&line.json).unwrap();
    assert_eq!(record["seq"], line.seq);
    (line.seq, record["message"].take())
}

#[tokio::test]
async fn reader_continues_after_any_line_and_gets_the_new_ones() {
    let journal = journal("journal-late");
    let last = 3000;
    for seq in 1..=last {
        write(&journal, json!(seq));
    }

    for last_seen in [0, 1, 1023, 1024, 1025, 2048, 2999] {
        let mut reader = journal.read_after(last_seen);
        for seq in last_seen + 1..=last {
            assert_eq!(next(&mut reader).await, (seq, json!(seq)));
        }
    }

    let mut waiting = journal.read_after(last);
    let mut of_another_journal = journal.read_after(last + 100);
    write(&journal, json!("new"));
    assert_eq!(next(&mut waiting).await, (last + 1, json!("new")));
    assert_eq!(next(&mut of_another_journal).await, (last + 1, json!("new")));
}

#[tokio::test]
async fn chat_gets_no_native_records_and_learns_where_the_past_ends() {
    let journal = journal("journal-chat");
    let add = |message: Option<&str>, native: Option<&str>| {
        let [message, native] = [message, native].map(|value| value.map(Value::from));
        journal.append(&Entry { message, native, ..Entry::new("fake", Direction::FromAgent) }).unwrap();
    };
    add(None, Some("raw"));
    add(Some(r#"","native":""#), None);
    add(Some("made"), Some("raw"));
    add(None, Some(&"long".repeat(LONG_MESSAGE)));

    let mut chat = journal.read_after(0).without_native();
    add(Some("new"), None);
    let mut past = Vec::new();
    while let Some(line) = timeout(PATIENCE, chat.next_past()).await.expect("the past ends").unwrap() {
        past.push(parse(line));
    }
    assert_eq!(past, [(2, json!(r#"","native":""#)), (3, json!("made"))]);
    assert_eq!(next(&mut chat).await, (5, json!("new")));
}

#[tokio::test]
async fn long_message_arrives_whole_between_the_short_ones() {
    let journal = journal("journal-long");
    let messages = [json!("before"), json!("ж".repeat(LONG_MESSAGE)), json!("after")];
    for message in &messages {
        write(&journal, message.clone());
    }

    let mut reader = journal.read_after(0);
    for (seq, message) in (1..).zip(messages) {
        assert_eq!(next(&mut reader).await, (seq, message));
    }
}

#[tokio::test]
async fn reader_gets_everything_when_the_file_is_removed_and_the_journal_ends() {
    let journal = journal("journal-end");
    write(&journal, json!("last"));
    std::fs::remove_file(journal.path()).unwrap();
    let mut reader = journal.read_after(0);
    drop(journal);

    assert_eq!(next(&mut reader).await, (1, json!("last")));
    let end = timeout(PATIENCE, reader.next()).await.expect("it ends");
    assert!(end.unwrap().is_none());
}

const SMALL: Limits = Limits { file: 300_000, all_files: 3_000_000 };
/// Together more than the limit. The limit is more than the journal keeps in memory after it is written.
const FILLER_LINES: usize = 5000;
const FILLER_BYTES: usize = 1000;

fn small_journal(name: &str) -> (Arc<Journal>, PathBuf) {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", uuid::Uuid::now_v7()));
    (Arc::new(Journal::with_limits(&folder, SMALL).unwrap()), folder)
}

/// Waits for the disk after each line, or the writer takes many at once.
fn fill(journal: &Journal) {
    let entry = Entry { text: Some("x".repeat(FILLER_BYTES)), ..Entry::new("fake", Direction::Stderr) };
    for _ in 0..FILLER_LINES {
        journal.append(&entry).unwrap();
        assert!(journal.flush(PATIENCE));
    }
}

fn sizes(folder: &Path) -> Vec<u64> {
    fs::read_dir(folder).unwrap().map(|file| fs::metadata(file.unwrap().path()).unwrap().len()).collect()
}

#[tokio::test]
async fn files_of_a_long_run_stay_below_the_limit() {
    let (journal, folder) = small_journal("journal-limit");
    let mut slow = journal.read_after(0);
    write(&journal, json!("first"));
    assert_eq!(next(&mut slow).await, (1, json!("first")));
    fill(&journal);

    let sizes = sizes(&folder);
    let line = FILLER_BYTES as u64 + 100;
    assert!(sizes.iter().all(|size| *size <= SMALL.file + line), "{sizes:?}");
    let all: u64 = sizes.iter().sum();
    assert!(all <= SMALL.all_files + line, "{sizes:?}");
    assert!(all > SMALL.all_files / 2, "{sizes:?}");

    let first = journal.read_after(0).first();
    // Each of them has a place in a file that is gone, or at the end of one.
    let last = FILLER_LINES + 1;
    for last_seen in [0, 1, last / 2, first - 2, first - 1, first, last - 1] {
        let mut reader = journal.read_after(last_seen);
        for seq in first.max(last_seen + 1)..=last {
            assert_eq!(next(&mut reader).await.0, seq);
        }
    }
    // It would not know that it missed lines.
    assert!(slow.next().await.is_err());
    fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn late_window_learns_what_still_counts() {
    let (journal, folder) = small_journal("journal-lasting");
    let in_session = |fields: Value| {
        let mut message = json!({ "params": { "sessionId": "s" } });
        for (name, value) in fields.as_object().unwrap() {
            message[name] = value.clone();
        }
        message
    };
    let answered = in_session(json!({ "id": "a", "method": "elicitation/create" }));
    let open = in_session(json!({ "id": "b", "method": "elicitation/create" }));
    write(&journal, answered);
    write(&journal, open.clone());
    let answer = Entry { message: Some(json!({ "id": "a" })), ..Entry::new("fake", Direction::ToAgent) };
    journal.append(&answer).unwrap();
    fill(&journal);
    write(&journal, json!("last"));

    let mut window = journal.read_after(0).without_native();
    let first = window.first();
    assert!(first > 3);
    assert_eq!(next(&mut window).await, (2, open));
    let mut seen = 0;
    while let Some(line) = window.next_past().await.unwrap() {
        if seen == 0 {
            assert_eq!(line.seq, first);
        }
        seen = line.seq;
    }
    assert_eq!(seen, FILLER_LINES + 4);
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn second_host_leaves_the_journals_alone() {
    let name = format!("journal-second-host-{}", uuid::Uuid::now_v7());
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::create_dir_all(&folder).unwrap();
    let running = File::create(folder.join("lock")).unwrap();
    running.lock().unwrap();

    let mut second = Command::new(env!("CARGO_BIN_EXE_agent-host"))
        .arg("host")
        .args([&folder.join("host.sock"), &folder, Path::new("circus")])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = String::new();
    BufReader::new(second.stderr.take().unwrap()).read_line(&mut said).unwrap();
    assert!(said.contains("Another host"), "{said}");

    // Its Herdr Core ends while it still waits.
    drop(second.stdin.take());
    assert!(second.wait().unwrap().success());
    let files: Vec<_> = fs::read_dir(&folder).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(files, ["lock"]);
}
