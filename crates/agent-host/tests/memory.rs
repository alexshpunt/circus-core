//! Alone in its file: the tests of one file share a process, and this one measures the process.
#![cfg(target_os = "linux")]

use std::{fs, path::Path};

use circus_host::journal::{Direction, Entry, Journal};

const LINES: usize = 2000;
const LINE_BYTES: usize = 100_000;

fn resident_bytes() -> usize {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|line| line.starts_with("VmRSS:"));
    let kilobytes = line.unwrap().split_whitespace().nth(1).unwrap();
    kilobytes.parse::<usize>().unwrap() * 1024
}

#[tokio::test]
async fn long_run_with_a_late_window_does_not_stay_in_memory() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("memory");
    let journal = Journal::create(&folder).unwrap();
    let entry = Entry {
        text: Some("x".repeat(LINE_BYTES)),
        ..Entry::new("fake", Direction::FromAgent)
    };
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
