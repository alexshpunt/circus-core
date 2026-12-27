//! What a window gets that connects while the host works.
#![cfg(unix)]

use std::{
    fs::{self, File},
    io::{BufRead, BufReader},
    path::Path,
    process::{Command, Stdio},
    sync::Arc,
    time::Duration,
};

use agent_host::journal::{Direction, Entry, Journal, Line, Reader};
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

#[test]
fn second_host_leaves_the_journals_alone() {
    let name = format!("journal-second-host-{}", uuid::Uuid::now_v7());
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::create_dir_all(&folder).unwrap();
    let running = File::create(folder.join("lock")).unwrap();
    running.lock().unwrap();

    let mut second = Command::new(env!("CARGO_BIN_EXE_agent-host"))
        .arg("host")
        .args([&folder.join("host.sock"), &folder, Path::new("hc")])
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
