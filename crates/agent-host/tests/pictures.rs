//! The pictures of steps leave the history when the user closes the chat.

mod common;

use std::{fs, net::SocketAddr, path::Path, sync::Arc};

use agent_host::{
    history::{About, Conversation, Item, Recorder, Store},
    journal::{AgentLog, Journal},
    list::List,
    server::{self, service},
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use common::{
    ask,
    hosts::{Folder, until},
};

const DATA: &str = "iVBORw0KGgo=";

fn chat(session: &str) -> Conversation<'_> {
    Conversation { agent: "fake", session }
}

fn picture(data: &str) -> Value {
    json!({ "type": "image", "mimeType": "image/png", "data": data })
}

/// A message of the user with a picture, and a call with a picture in its arguments, its content and its raw output.
fn turn(data: &str) -> [Value; 2] {
    let text = json!({ "type": "text", "text": "Look" });
    let request = json!({ "sessionUpdate": "user_message", "messageId": "u1", "content": [text, picture(data)] });
    [request, call("t1", data)]
}

fn call(id: &str, data: &str) -> Value {
    json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": id,
        "status": "completed",
        "rawInput": { "path": "a.png", "image": picture(data) },
        "content": [
            { "type": "content", "content": { "type": "text", "text": "A lamp" } },
            { "type": "content", "content": picture(data) },
        ],
        "rawOutput": picture(data),
    })
}

fn items(updates: &[Value]) -> Vec<Item> {
    let key = |update: &Value| match update["toolCallId"].as_str() {
        Some(id) => format!("toolCallId/{id}"),
        None => format!("messageId/{}", update["messageId"].as_str().unwrap()),
    };
    updates.iter().map(|update| Item::new(key(update), update, None)).collect()
}

fn open(folder: &Folder) -> Arc<Store> {
    Arc::new(Store::open(&folder.0.join("history.sqlite")).unwrap())
}

fn stored(store: &Store, session: &str) -> Vec<Item> {
    store.since(chat(session), None).unwrap()
}

/// Whether the call still has its pictures.
fn has_pictures(store: &Store, session: &str) -> bool {
    store.find(chat(session), "toolCallId/t1").unwrap().unwrap().update.to_string().contains(DATA)
}

fn close(store: &Store, session: &str) {
    store.close(chat(session), &About::default()).unwrap();
    store.empty_pictures().unwrap();
}

async fn windows(folder: &Folder, store: &Arc<Store>) -> SocketAddr {
    let journal = Arc::new(Journal::create(&folder.0.join("journal")).unwrap());
    let list = Arc::new(List::new(folder.0.join("list.sqlite")));
    let router = server::list::router(list, journal, store.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, service(router)).await });
    address
}

async fn change(address: SocketAddr, id: &str, changes: Value) {
    let operation = json!({ "id": id, "name": "test", "changes": changes }).to_string();
    let answer = ask(address, "POST", "/list/changes", &operation).await;
    assert!(serde_json::from_str::<Value>(&answer).unwrap()["results"].is_array(), "{answer}");
}

#[tokio::test]
async fn a_chat_that_the_user_deletes_loses_only_the_pictures_of_its_steps() {
    let folder = Folder::new("pictures-delete");
    let store = open(&folder);
    let address = windows(&folder, &store).await;
    let row = |machine: &str, session: &str, parent: Option<&str>| {
        let identity = json!([machine, "fake", session]).to_string();
        json!({ "op": "add", "id": format!("{machine}{session}"), "kind": "chat", "parent": parent, "identity": identity })
    };
    let rows = json!([
        row("", "gone", None),
        row("", "under", Some("gone")),
        row("", "archived", None),
        row("other", "far", None)
    ]);
    change(address, "1", rows).await;
    for session in ["gone", "under", "archived", "far"] {
        store.save(chat(session), &items(&turn(DATA))).unwrap();
    }

    let archive = json!({ "op": "set", "id": "archived", "fields": { "parked": true } });
    let remove = |id: &str| json!({ "op": "remove", "id": id });
    change(address, "2", json!([archive, remove("gone"), remove("otherfar")])).await;
    until("the pictures go", || !has_pictures(&store, "gone") && !has_pictures(&store, "under")).await;

    let [request, _] = turn(DATA);
    assert_eq!(stored(&store, "gone"), items(&[request, call("t1", "")]));
    // The chat of another computer only has the same name here.
    assert!(has_pictures(&store, "archived") && has_pictures(&store, "far"));

    // The agent can still tell something while it ends.
    store.save(chat("gone"), &items(&[call("t2", DATA)])).unwrap();
    assert_eq!(stored(&store, "gone")[2..], items(&[call("t2", "")]));
}

#[test]
fn a_closed_source_keeps_its_pictures_until_its_last_fork_closes() {
    let folder = Folder::new("pictures-forks");
    let store = open(&folder);
    store.save(chat("source"), &items(&turn(DATA))).unwrap();
    for (source, fork) in [("source", "fork"), ("fork", "deep")] {
        let last = store.last_shared(chat(source), None, false).unwrap().unwrap();
        store.link(chat(fork), &last).unwrap();
        let said = json!({ "sessionUpdate": "agent_message", "messageId": fork, "content": [] });
        store.save(chat(fork), &items(&[said])).unwrap();
    }
    close(&store, "source");
    assert!(has_pictures(&store, "deep"));
    // What comes to the shared step after the close does not take its pictures from the forks.
    let step = &items(&turn(DATA))[1..];
    store.save(chat("source"), step).unwrap();
    store.save_known(chat("deep"), &step[0]).unwrap();
    assert!(has_pictures(&store, "deep"));
    close(&store, "fork");
    assert!(has_pictures(&store, "deep"));
    close(&store, "deep");
    assert!(!has_pictures(&store, "source"));
    // A step that was read before the pictures went does not bring them back.
    store.save_known(chat("deep"), &step[0]).unwrap();
    assert!(!has_pictures(&store, "source"));
}

#[test]
fn a_chat_that_is_opened_again_gets_its_pictures_from_the_agent() {
    let folder = Folder::new("pictures-again");
    let store = open(&folder);
    let log = AgentLog::new("fake", Arc::new(Journal::create(&folder.0.join("journal")).unwrap()));
    let recorder = Arc::new(Recorder::new("fake", store.clone(), log, true));
    let mut updates = turn(DATA);
    for update in &mut updates {
        update["_meta"] = json!({ "app.circus/time": "2026-01-02T03:04:05.678Z" });
    }
    let replay = || {
        let params = json!({ "sessionId": "s", "replayFrom": { "type": "start" } });
        recorder.sent(&json!({ "id": "open", "method": "session/resume", "params": params }));
        for update in &updates {
            let params = json!({ "sessionId": "s", "update": update });
            recorder.take(&json!({ "method": "session/update", "params": params }));
        }
        recorder.take(&json!({ "id": "open", "result": {} }));
    };
    replay();
    close(&store, "s");
    assert!(!has_pictures(&store, "s"));
    assert!(store.reopen(chat("s")).unwrap());
    replay();
    assert_eq!(stored(&store, "s"), items(&updates));
    // They stay now.
    store.empty_pictures().unwrap();
    assert!(has_pictures(&store, "s"));
}

#[test]
fn the_next_host_goes_on_with_a_close_that_was_not_finished() {
    let folder = Folder::new("pictures-crash");
    let store = open(&folder);
    store.save(chat("s"), &items(&turn(DATA))).unwrap();
    store.close(chat("s"), &About::default()).unwrap();
    drop(store);
    let store = open(&folder);
    store.empty_pictures().unwrap();
    assert!(!has_pictures(&store, "s"));
}

#[test]
fn chats_that_were_closed_before_lose_their_pictures_once() {
    let folder = Folder::new("pictures-old");
    let store = open(&folder);
    for session in ["open", "old"] {
        store.save(chat(session), &items(&turn(DATA))).unwrap();
    }
    let clean = |store: &Store| {
        store.let_old_pictures_go(|of| of.session == "open").unwrap();
        store.empty_pictures().unwrap();
    };
    clean(&store);
    assert!(has_pictures(&store, "open") && !has_pictures(&store, "old"));

    store.save(chat("new"), &items(&turn(DATA))).unwrap();
    clean(&open(&folder));
    assert!(has_pictures(&store, "new"), "this happens only once");
}

#[test]
fn new_data_takes_the_place_of_the_pictures() {
    let folder = Folder::new("pictures-space");
    let file = folder.0.join("history.sqlite");
    let data = "A".repeat(400_000);
    let fill = |session: &str| {
        let calls: Vec<_> = (0..10).map(|number| call(&number.to_string(), &data)).collect();
        let store = Store::open(&file).unwrap();
        store.save(chat(session), &items(&calls)).unwrap();
        store
    };
    // The last connection moves everything into the file at its end.
    let size = |store: Store| {
        drop(store);
        size_of(&file)
    };
    let full = size(fill("first"));
    assert!(full > 10_000_000);
    let store = Store::open(&file).unwrap();
    close(&store, "first");
    assert_eq!(size(store), full);
    let again = size(fill("second"));
    assert!(again <= full + 100_000, "{again} is more than {full}");
}

fn size_of(file: &Path) -> u64 {
    fs::metadata(file).unwrap().len()
}
