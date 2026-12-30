//! The search in the stored conversations, through the request of the interface.

mod common;

use std::{fs, net::SocketAddr, path::Path, sync::Arc};

use agent_host::{
    agents::Protocol,
    extensions::Extensions,
    history::{Conversation, Item, Store},
    journal::Journal,
    schema::Schema,
    server::Host,
    summaries::SettingsFile,
};
use serde_json::{Value, json};

use common::{ask, fake_agent, serve};

const CHAT: Conversation = Conversation { agent: "fake", session: "s1" };

fn message(kind: &str, id: &str, text: &str) -> Item {
    let update = json!({ "sessionUpdate": kind, "messageId": id, "content": [{ "type": "text", "text": text }] });
    Item::new(format!("messageId/{id}"), &update, Some("2026-12-01T10:00:00.000Z"))
}

fn call(id: &str, command: &str, output: &str) -> Item {
    let update = json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": id,
        "title": "Bash",
        "rawInput": { "command": command },
        "content": [{ "type": "content", "content": { "type": "text", "text": output } }],
    });
    Item::new(format!("toolCallId/{id}"), &update, Some("2026-12-01T10:00:01.000Z"))
}

/// A host whose agent does not run.
async fn start(name: &str, fill: impl FnOnce(&Store)) -> SocketAddr {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&folder);
    let store = Arc::new(Store::open(&folder.join("history.sqlite")).unwrap());
    fill(&store);
    let journal = Arc::new(Journal::create(&folder).unwrap());
    let settings = Arc::new(SettingsFile::open(&folder.join("settings.json")).unwrap());
    let agent = fake_agent(Protocol::PiRpc, "fake-pi.mjs");
    serve(Host::new(vec![agent], Extensions::default(), journal, Arc::new(Schema::pinned()), store, settings)).await
}

async fn search(address: SocketAddr, words: &[&str], changes: Value) -> Value {
    let sessions = json!([{ "agent": "fake", "session": "s2" }, { "agent": "fake", "session": "s1" }]);
    let mut request = json!({ "words": words, "messages": true, "steps": false, "sessions": sessions, "limit": 9 });
    request.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
    serde_json::from_str(&ask(address, "POST", "/search", &request.to_string()).await).unwrap()
}

fn ids(found: &Value) -> Vec<&str> {
    let hits = found.as_array().unwrap().iter().flat_map(|chat| chat["hits"].as_array().unwrap());
    hits.map(|hit| hit["id"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn words_are_found_in_messages_and_steps_of_many_chats() {
    let address = start("search-many", |store| {
        let items = [
            message("user_message", "u1", "Проверь **цен**у и Trial"),
            call("c1", "cat \"trial plan.md\"", "Fourteen days"),
            message("agent_thought", "t1", "The trial is short"),
            message("agent_message", "a1", "The [trial](plan.md) has a price. A trial is free."),
            message("user_message", "u2", "Core asks about the trial"),
        ];
        store.save(CHAT, &items).unwrap();
        store.keep_core_message(CHAT, "Core asks about the trial").unwrap();
        store.save(Conversation { session: "s2", ..CHAT }, &[message("user_message", "u3", "No trial here")]).unwrap();
    })
    .await;

    let found = search(address, &["TRIAL"], json!({})).await;
    assert_eq!(ids(&found), ["u3", "u2", "a1", "u1"], "the chats keep their order, and the newest hit is the first");
    let chat = &found[1];
    assert_eq!((&chat["session"], &chat["count"], &chat["places"]), (&json!("s1"), &json!(3), &json!(4)));
    let hits = json!([
        { "id": "u2", "from": "circus", "quote": "Core asks about the trial", "time": "2026-12-01T10:00:00.000Z" },
        { "id": "a1", "from": "agent", "quote": "The trial has a price. A trial is free.", "time": "2026-12-01T10:00:00.000Z" },
        { "id": "u1", "from": "user", "quote": "Проверь цену и Trial", "time": "2026-12-01T10:00:00.000Z" },
    ]);
    assert_eq!(chat["hits"], hits);

    assert_eq!(ids(&search(address, &["trial", "ЦЕНУ"], json!({})).await), ["u1"], "every word has to be there");
    assert_eq!(search(address, &["fourteen"], json!({})).await, json!([]), "a step is no message");
    let steps = json!({ "messages": false, "steps": true });
    assert_eq!(ids(&search(address, &["trial"], steps.clone()).await), ["t1", "c1"]);
    assert_eq!(ids(&search(address, &["\"trial plan.md\""], steps).await), ["c1"], "also with signs that JSON escapes");
}

/// The interface asks for the part of the open chat that it did not load.
#[tokio::test]
async fn numbers_count_all_places_before_the_loaded_part() {
    let address = start("search-before", |store| {
        let items: Vec<_> = (0..20).map(|n| message("agent_message", &format!("a{n}"), "one two one")).collect();
        store.save(CHAT, &items).unwrap();
    })
    .await;
    let sessions = json!([{ "agent": "fake", "session": "s1", "before": "messageId/a10" }]);
    let found = search(address, &["one"], json!({ "sessions": sessions, "limit": 1 })).await;
    assert_eq!((&found[0]["count"], &found[0]["places"]), (&json!(10), &json!(20)));
    assert_eq!(ids(&found), ["a9"]);
}

#[tokio::test]
async fn failed_steps_are_found_without_words() {
    let address = start("search-failed", |store| {
        let mut failed = call("c1", "npm test", "The port is busy");
        failed.update["status"] = "failed".into();
        store.save(CHAT, &[failed, call("c2", "npm test", "All passed")]).unwrap();
    })
    .await;
    let found = search(address, &[], json!({ "messages": false, "steps": true, "failed": true })).await;
    assert_eq!(ids(&found), ["c1"]);
    assert_eq!(found[0]["count"], 1);
}
