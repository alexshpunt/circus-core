//! Alone in its file: the tests of one file share a process, and this one measures the process.
#![cfg(target_os = "linux")]

mod common;

use std::{fs, sync::Arc};

use agent_host::{
    agents::Protocol,
    history::{Conversation, Store},
};
use common::{Run, hosts::Hosts, resident_bytes, status_bytes};
use serde_json::json;

const MESSAGES: usize = 6000;
const MESSAGE_BYTES: usize = 20_000;
/// The whole history has 120 MB. Without a limit the host takes several times as much.
const LIMIT: usize = MESSAGES * MESSAGE_BYTES / 2;

/// Forgets the highest use of memory until now.
fn forget_peak() {
    fs::write("/proc/self/clear_refs", "5").unwrap();
}

async fn prompt(run: &Run, id: u64, session: &str, text: &str) {
    let prompt = json!([{ "type": "text", "text": text }]);
    run.request(id, "session/prompt", json!({ "sessionId": session, "prompt": prompt })).await;
}

/// How many updates of the kind the store has. Each of the old messages must have its whole text.
fn count(store: &Store, session: &str, kind: &str) -> usize {
    let of = Conversation { agent: "fake", session };
    let mut count = 0;
    let mut before = None;
    loop {
        let page = store.page(of, before.as_deref()).unwrap();
        for update in page.updates.iter().filter(|update| update["sessionUpdate"] == kind) {
            let text = update["content"][0]["text"].as_str().unwrap_or_default();
            let is_old = text.starts_with(|first: char| first.is_ascii_digit());
            assert!(!is_old || text.len() > MESSAGE_BYTES);
            count += 1;
        }
        before = page.before;
        if before.is_none() {
            return count;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn history_of_a_long_chat_is_whole_and_not_in_memory() {
    let hosts = Hosts::new("long", Protocol::PiRpc, "fake-pi.mjs");
    let file = hosts.folder().with_file_name(format!("circus-long-{}.sqlite", std::process::id()));
    let store = Arc::new(Store::open(&file).unwrap());
    let first = hosts.start_with_history(1, store.clone()).await;
    let opened = first.request(1, "session/new", json!({ "cwd": std::env::temp_dir() })).await;
    let session = opened["sessionId"].as_str().unwrap();
    prompt(&first, 2, session, &format!("just past {MESSAGES} {MESSAGE_BYTES}")).await;
    first.wait_for(|record| record["native"]["type"] == "agent_settled").await;
    first.agent.leave().await;

    forget_peak();
    let before = resident_bytes();
    let second = hosts.start_with_history(2, store.clone()).await;
    second.resume(session).await;
    let grown = status_bytes("VmHWM").saturating_sub(before);
    assert!(grown < LIMIT, "the replay takes {grown} bytes");
    assert_eq!(count(&store, session, "user_message"), MESSAGES + 1);

    // After a compaction the host asks for all entries again.
    forget_peak();
    second.work_on(session, "Go and compact").await;
    second
        .wait_for(|record| {
            let entries = &record["native"]["data"]["entries"];
            record["native"]["command"] == "get_entries" && entries.as_u64() > Some(MESSAGES as u64 + 1)
        })
        .await;
    let grown = status_bytes("VmHWM").saturating_sub(before);
    assert!(grown < LIMIT, "the compaction takes {grown} bytes");
    second.agent.leave().await;

    let third = hosts.start_with_history(3, store.clone()).await;
    third.resume(session).await;
    assert_eq!(count(&store, session, "user_message"), MESSAGES + 2);
    assert_eq!(count(&store, session, "compaction_update"), 1);
    assert!(third.problems().is_empty(), "{:?}", third.problems());
    third.agent.leave().await;
    drop(third);
    for end in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(format!("{}{end}", file.display()));
    }
}
