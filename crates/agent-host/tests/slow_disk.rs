//! The disk stops or is full while agents work. This file replaces the write function of its process, so it is alone
//! in it.
#![cfg(target_os = "linux")]

mod common;

use std::{
    collections::HashMap,
    env,
    ffi::c_void,
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

use agent_host::{
    agents::Protocol,
    history::Store,
    journal::{Direction, Entry, Journal, Reader},
};
use common::{
    Run,
    hosts::{Folder, Hosts, PATIENCE},
    records, resident_bytes, update,
};
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

const SESSIONS: usize = 4;
/// How long a keeper waits for its host here, and how long a host without room waits, in milliseconds. The usual
/// times are 10 s and 5 s.
const KEEPER_LIMIT: &str = "3000";
const NO_ROOM_LIMIT: &str = "1500";
/// Longer than a keeper waits for its host.
const STOP: Duration = Duration::from_secs(5);
const NOISE_LINES: usize = 350;
/// Two of them are more than the 256 KB that an agent brings at once without room.
const NOISE_LINE_BYTES: usize = 140_000;

/// The tests share the disk.
static ONE_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static DISK: Mutex<Disk> = Mutex::new(Disk::Works);
static GOES_ON: Condvar = Condvar::new();

#[derive(Clone, Copy, PartialEq)]
enum Disk {
    Works,
    Stopped,
    /// Takes a part of each write and then no more.
    Full,
}

/// The journal and SQLite write with this function, and nothing else here does.
///
/// # Safety
/// The same as for the function of the C library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pwrite64(file: i32, bytes: *const c_void, length: usize, offset: i64) -> isize {
    let disk = GOES_ON.wait_while(DISK.lock().unwrap(), |disk| *disk == Disk::Stopped).unwrap();
    let length = if *disk == Disk::Full { length / 2 } else { length };
    drop(disk);
    if length == 0 {
        // SAFETY: the C library gives each thread its own error number.
        unsafe { *libc::__errno_location() = libc::ENOSPC };
        return -1;
    }
    // SAFETY: the caller keeps the promises.
    unsafe { libc::syscall(libc::SYS_pwrite64, file, bytes, length, offset) as isize }
}

/// The disk works again when this value drops, also after a failed test.
struct BrokenDisk;

impl BrokenDisk {
    fn new(disk: Disk) -> Self {
        *DISK.lock().unwrap() = disk;
        Self
    }
}

impl Drop for BrokenDisk {
    fn drop(&mut self) {
        *DISK.lock().unwrap() = Disk::Works;
        GOES_ON.notify_all();
    }
}

fn session(number: usize) -> String {
    format!("s{number}")
}

/// Each session gets the prompt.
async fn start(hosts: &Hosts, folder: &Folder, prompt: &str) -> Run {
    // SAFETY: nextest gives each test a process of its own, and no other thread reads the environment now.
    unsafe {
        env::set_var("HC_KEEPER_WRITE_MS", KEEPER_LIMIT);
        env::set_var("HC_KEEPER_NO_ROOM_MS", NO_ROOM_LIMIT);
    }
    let store = Store::open(&folder.0.join("history.sqlite")).unwrap();
    let run = hosts.start_with_history(1, Arc::new(store)).await;
    for number in 0..SESSIONS {
        let params = json!({ "sessionId": session(number), "cwd": env::temp_dir(), "replayFrom": { "type": "start" } });
        run.request(100 + number as u64, "session/resume", params).await;
    }
    for number in 0..SESSIONS {
        let prompt = json!([{ "type": "text", "text": prompt }]);
        run.send(200 + number as u64, "session/prompt", json!({ "sessionId": session(number), "prompt": prompt }));
    }
    run
}

async fn next(reader: &mut Reader) -> Value {
    let line = timeout(PATIENCE, reader.next()).await.expect("the line arrives");
    serde_json::from_str(&line.unwrap().unwrap().json).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_work_on_while_the_disk_stops() {
    // One each 10 ms, so the agents still write after the disk goes on.
    const PARTS: usize = 700;
    let _alone = ONE_TEST.lock().await;
    let (hosts, folder) = (Hosts::new("slow-disk", Protocol::PiRpc, "fake-pi.mjs"), Folder::new("slow-disk"));
    let run = start(&hosts, &folder, &format!("flood {PARTS}")).await;
    let disk = BrokenDisk::new(Disk::Stopped);
    sleep(STOP).await;
    drop(disk);

    let mut window = run.journal.read_after(0).without_native();
    let (mut texts, mut idle) = (HashMap::<String, String>::new(), 0);
    while idle < SESSIONS {
        let record = next(&mut window).await;
        let update = update(&record);
        if update["sessionUpdate"] == "agent_message_chunk" {
            let session = record["message"]["params"]["sessionId"].as_str().unwrap();
            texts.entry(session.to_owned()).or_default().push_str(update["content"]["text"].as_str().unwrap());
        }
        idle += usize::from(update["stopReason"].is_string());
    }

    for number in 0..SESSIONS {
        let parts = texts[&session(number)].lines().map(|part| part.split(' ').next().unwrap().parse().unwrap());
        assert_eq!(parts.collect::<Vec<usize>>(), (0..PARTS).collect::<Vec<_>>());
    }
    let numbers: Vec<_> = run.records().iter().map(|record| record["seq"].as_u64().unwrap()).collect();
    assert_eq!(numbers, (1..=numbers.len() as u64).collect::<Vec<_>>());
    run.agent.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_that_print_too_much_wait_for_the_disk() {
    let _alone = ONE_TEST.lock().await;
    let (hosts, folder) = (Hosts::new("full-room", Protocol::PiRpc, "fake-pi.mjs"), Folder::new("full-room"));
    let run = start(&hosts, &folder, "noise 0").await;
    let before = resident_bytes();
    let disk = BrokenDisk::new(Disk::Stopped);
    for number in 0..SESSIONS {
        let prompt = json!([{ "type": "text", "text": format!("noise {NOISE_LINES}") }]);
        run.send(300 + number as u64, "session/prompt", json!({ "sessionId": session(number), "prompt": prompt }));
    }
    sleep(STOP).await;
    let grown = resident_bytes().saturating_sub(before);
    drop(disk);

    let printed = SESSIONS * NOISE_LINES * NOISE_LINE_BYTES;
    assert!(grown < printed / 2, "{grown} of {printed} bytes wait in memory");
    let mut lines = run.journal.read_after(0);
    let mut noise = 0;
    while noise < SESSIONS * NOISE_LINES {
        noise +=
            usize::from(next(&mut lines).await["text"].as_str().is_some_and(|text| text.len() == NOISE_LINE_BYTES));
    }
    // A session that lost its keeper refuses this. The journal is too long to read it again for each answer.
    for number in 0..SESSIONS {
        let id = 400 + number as u64;
        run.send(id, "session/set_title", json!({ "sessionId": session(number), "title": "Quiet" }));
        let answer = loop {
            let record = next(&mut lines).await;
            if record["direction"] == "from_agent" && record["message"]["id"] == id {
                break record;
            }
        };
        assert_eq!(answer["message"]["result"]["title"], "Quiet");
    }
    run.agent.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn window_gets_new_lines_while_the_disk_stops() {
    let _alone = ONE_TEST.lock().await;
    let folder = Folder::new("stopped-journal");
    let journal = Journal::create(&folder.0).unwrap();
    let mut window = journal.read_after(0);
    let disk = BrokenDisk::new(Disk::Stopped);
    for number in 1..=3 {
        let text = Some(number.to_string());
        journal.append(&Entry { text, ..Entry::new("fake", Direction::Host) }).unwrap();
        assert_eq!(next(&mut window).await["seq"], number);
    }
    assert!(!journal.flush(Duration::from_millis(100)));

    drop(disk);
    assert_eq!(records(&journal).len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn journal_goes_on_after_a_full_disk() {
    let _alone = ONE_TEST.lock().await;
    let folder = Folder::new("full-disk");
    let journal = Journal::create(&folder.0).unwrap();
    let add = |bytes: usize| {
        let text = Some("x".repeat(bytes));
        journal.append(&Entry { text, ..Entry::new("fake", Direction::Host) }).unwrap();
        assert!(journal.flush(PATIENCE));
    };
    // Too long to stay in memory, so the windows read them from the file.
    let long = 2 * 1024 * 1024;

    add(long);
    let disk = BrokenDisk::new(Disk::Full);
    add(long);
    let mut late = journal.read_after(0);
    assert_eq!(late.next_past().await.unwrap().unwrap().seq, 1);
    assert!(late.next_past().await.unwrap().is_none());

    drop(disk);
    add(long);
    add(1);
    for last_seen in [0, 1, 2] {
        let mut window = journal.read_after(last_seen);
        for number in [1, 3, 4].into_iter().filter(|number| *number > last_seen) {
            assert_eq!(next(&mut window).await["seq"], number);
        }
    }
    assert_eq!(next(&mut late).await["seq"], 3);
    let numbers: Vec<_> = records(&journal).iter().map(|record| record["seq"].as_u64().unwrap()).collect();
    assert_eq!(numbers, [1, 3, 4]);
}
