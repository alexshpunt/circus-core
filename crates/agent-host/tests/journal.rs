//! What a window gets that connects while the host works.

use std::{net::TcpListener, path::Path, process::Command, sync::Arc, time::Duration};

use circus_host::journal::{Direction, Entry, Journal, Reader};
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
    let entry = Entry {
        message: Some(message),
        ..Entry::new("fake", Direction::FromAgent)
    };
    journal.append(&entry).unwrap();
}

async fn next(reader: &mut Reader) -> (usize, Value) {
    let line = timeout(PATIENCE, reader.next()).await;
    let line = line.expect("the line arrives").unwrap().unwrap();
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
    assert_eq!(
        next(&mut of_another_journal).await,
        (last + 1, json!("new"))
    );
}

#[tokio::test]
async fn long_message_arrives_whole_between_the_short_ones() {
    let journal = journal("journal-long");
    let messages = [
        json!("before"),
        json!("ж".repeat(LONG_MESSAGE)),
        json!("after"),
    ];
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
    let running = TcpListener::bind("127.0.0.1:0").unwrap();
    let name = format!("journal-second-host-{}", uuid::Uuid::now_v7());
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);

    let second = Command::new(env!("CARGO_BIN_EXE_circus-host"))
        .env(
            "CIRCUS_HOST_ADDRESS",
            running.local_addr().unwrap().to_string(),
        )
        .env("CIRCUS_JOURNAL", folder.join("journal"))
        .env("CIRCUS_HISTORY", folder.join("history.sqlite"))
        .env("CIRCUS_SETTINGS", folder.join("settings.json"))
        .output()
        .unwrap();

    let error = String::from_utf8(second.stderr).unwrap();
    assert!(error.contains("listen on"), "{error}");
    assert!(!folder.exists());
}
