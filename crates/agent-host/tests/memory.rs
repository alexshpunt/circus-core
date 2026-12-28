//! Alone in its file: the tests of one file share a process, and this one measures the process.
#![cfg(unix)]
#![cfg(target_os = "linux")]

mod common;

use std::{fs, path::Path};

use agent_host::journal::{Direction, Entry, Journal};
use common::resident_bytes;

const LINES: usize = 2000;
const LINE_BYTES: usize = 100_000;

#[tokio::test]
async fn long_run_with_a_late_window_does_not_stay_in_memory() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("memory");
    let journal = Journal::create(&folder).unwrap();
    let entry = Entry { text: Some("x".repeat(LINE_BYTES)), ..Entry::new("fake", Direction::FromAgent) };
    let before = resident_bytes();

    for _ in 0..LINES {
        journal.append(&entry).unwrap();
    }
    let mut window = journal.read_after(0);
    for _ in 0..LINES {
        window.next().await.unwrap().unwrap();
    }

    let grown = resident_bytes().saturating_sub(before);
    let written = LINES * LINE_BYTES;
    assert!(grown < written / 4, "{grown} of {written} bytes stay");
    fs::remove_dir_all(folder).unwrap();
}
