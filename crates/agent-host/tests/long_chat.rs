//! Alone in its file: the tests of one file share a process, and this one measures the process.
#![cfg(target_os = "linux")]

mod common;

use std::{env, fs, sync::Arc, time::Duration};

use agent_host::{
    agents::Protocol,
    history::{Conversation, Store},
};
use common::{Run, hosts::Hosts, resident_bytes, status_bytes};
use serde_json::{Value, json};

const MESSAGES: usize = 4000;
const MESSAGE_BYTES: usize = 20_000;
/// The whole history has 80 MB. Without a limit the host takes several times as much.
const LIMIT: usize = MESSAGES * MESSAGE_BYTES / 2;
/// A build for tests goes through the whole history slowly.
const PATIENCE: Duration = Duration::from_secs(60);
/// A slow disk makes the host keep the history in memory. This test is about a disk that works, however busy it is.
const DISK_LIMIT_MS: &str = "60000";

/// Forgets the highest use of memory until now.
fn forget_peak() {
    fs::write("/proc/self/clear_refs", "5").unwrap();
}

async fn open(run: &Run, session: &str) {
    let params = json!({ "sessionId": session, "cwd": env::temp_dir(), "replayFrom": { "type": "start" } });
    run.send(1, "session/resume", params);
    let is_answer = |record: &Value| record["message"]["id"] == 1 && record["message"]["method"].is_null();
    let answer = run.wait_within(PATIENCE, is_answer).await;
    assert!(answer["message"]["error"].is_null(), "{answer}");
}

async fn prompt(run: &Run, id: u64, session: &str, text: &str) {
    let prompt = json!([{ "type": "text", "text": text }]);
    run.request(id, "session/prompt", json!({ "sessionId": session, "prompt": prompt })).await;
}

/// The updates of the kind that the store has, without the text of the old messages. Each of these must be whole.
fn stored(store: &Store, session: &str, kind: &str) -> Vec<Value> {
    let of = Conversation { agent: "fake", session };
    let mut found = Vec::new();
    let mut before = None;
    loop {
        let page = store.page(of, before.as_deref()).unwrap();
        for mut update in page.updates.into_iter().filter(|update| update["sessionUpdate"] == kind) {
            let text = update["content"][0]["text"].as_str().unwrap_or_default();
            let is_old = text.starts_with(|first: char| first.is_ascii_digit());
            assert!(!is_old || text.len() > MESSAGE_BYTES);
            if is_old {
                update["content"] = Value::Null;
            }
            found.push(update);
        }
        before = page.before;
        if before.is_none() {
            return found;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn history_of_a_long_chat_is_whole_and_not_in_memory() {
    // SAFETY: nextest gives each test a process of its own, and no other thread reads the environment now.
    unsafe {
        env::set_var("HC_SPOOL_DISK_MS", DISK_LIMIT_MS);
        env::set_var("HC_KEEPER_WRITE_MS", DISK_LIMIT_MS);
    }
    let hosts = Hosts::new("long", Protocol::PiRpc, "fake-pi.mjs");
    let file = hosts.folder().with_file_name(format!("circus-long-{}.sqlite", std::process::id()));
    let store = Arc::new(Store::open(&file).unwrap());
    let first = hosts.start_with_history(1, store.clone()).await;
    let opened = first.request(1, "session/new", json!({ "cwd": env::temp_dir() })).await;
    let session = opened["sessionId"].as_str().unwrap();
    prompt(&first, 2, session, &format!("just past {MESSAGES} {MESSAGE_BYTES}")).await;
    first.wait_for(|record| record["native"]["type"] == "agent_settled").await;
    first.agent.leave().await;

    forget_peak();
    let before = resident_bytes();
    let second = hosts.start_with_history(2, store.clone()).await;
    open(&second, session).await;
    let grown = status_bytes("VmHWM").saturating_sub(before);
    println!("The replay takes {grown} bytes");
    assert!(grown < LIMIT, "the replay takes {grown} bytes");
    assert_eq!(stored(&store, session, "user_message").len(), MESSAGES + 1);

    // After a compaction the host asks for all entries again.
    forget_peak();
    second.work_on(session, "Go and compact").await;
    second
        .wait_within(PATIENCE, |record| {
            let entries = &record["native"]["data"]["entries"];
            record["native"]["command"] == "get_entries" && entries.as_u64() > Some(MESSAGES as u64 + 1)
        })
        .await;
    let grown = status_bytes("VmHWM").saturating_sub(before);
    println!("The compaction takes {grown} bytes");
    assert!(grown < LIMIT, "the compaction takes {grown} bytes");
    second.agent.leave().await;

    let third = hosts.start_with_history(3, store.clone()).await;
    open(&third, session).await;
    assert_eq!(stored(&store, session, "user_message").len(), MESSAGES + 2);
    let compactions = stored(&store, session, "compaction_update");
    assert_eq!(compactions.len(), 1, "{compactions:#?}");
    assert!(third.problems().is_empty(), "{:?}", third.problems());
    third.agent.leave().await;
    drop(third);
    for end in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(format!("{}{end}", file.display()));
    }
}
