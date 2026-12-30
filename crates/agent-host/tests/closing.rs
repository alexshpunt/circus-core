//! An agent closes the helpers that it needs no more.

mod common;

use std::{fs, net::SocketAddr, path::Path, process::Command, sync::Arc, time::Duration};

use agent_host::{
    agents::Protocol,
    extensions::Extensions,
    history::{Conversation, Store},
    journal::Journal,
    schema::Schema,
    server::Host,
    summaries::SettingsFile,
};
use serde_json::{Value, json};
use tokio::time::timeout;

use common::{
    Run, ask, empty_history,
    hosts::{Folder, Hosts, until},
    records, serve,
};

/// A host with one agent, and the chats that it starts.
struct Chats {
    hosts: Hosts,
    folder: Folder,
    journal: Arc<Journal>,
    store: Arc<Store>,
    host: Arc<Host>,
    address: SocketAddr,
}

impl Chats {
    async fn new(name: &'static str) -> Self {
        let chats = Self::without_relations(name).await;
        chats.follow_relations();
        chats
    }

    /// The host just started and did not hear from the core yet.
    async fn without_relations(name: &'static str) -> Self {
        let hosts = Hosts::new(name, Protocol::PiRpc, "fake-pi.mjs");
        let folder = Folder::new(name);
        let journal = Arc::new(Journal::create(&folder.0.join("journal")).unwrap());
        let settings = Arc::new(SettingsFile::open(&folder.0.join("settings.json")).unwrap());
        let (schema, store) = (Arc::new(Schema::pinned()), empty_history());
        let agents = vec![hosts.agent()];
        let host = Host::new(agents, Extensions::default(), journal.clone(), schema, store.clone(), settings);
        let host = Arc::new(host);
        Self { hosts, folder, journal, store, host: host.clone(), address: serve(host).await }
    }

    fn follow_relations(&self) {
        let listens = self.host.clone();
        tokio::spawn(async move { listens.follow_helpers().await });
    }

    async fn post(&self, path: &str, body: &Value) -> String {
        ask(self.address, "POST", path, &body.to_string()).await
    }

    async fn start(&self, owner: Option<&Value>) -> Value {
        let owner = owner.map(|owner| &owner["terminal"]);
        let answer = self.post("/helpers", &json!({ "folder": self.folder.0, "agent": "fake", "owner": owner })).await;
        serde_json::from_str(&answer).unwrap_or_else(|_| panic!("{answer}"))
    }

    async fn close(&self, helper: &Value, asks: &Value) -> String {
        self.post("/helpers/closed", &json!({ "terminal": helper["terminal"], "owner": asks["terminal"] })).await
    }

    /// The sessions in one of the lists.
    async fn listed(&self, path: &str) -> Vec<Value> {
        let list: Vec<Value> = serde_json::from_str(&ask(self.address, "GET", path, "").await).unwrap();
        list.into_iter().map(|chat| chat["session"].clone()).collect()
    }

    fn follow(&self, chat: &Value, parent: &Value, with_user: bool) {
        let data = json!({ "parent": parent["terminal"], "followed": true, "with_user": with_user });
        let event = json!({ "terminal": chat["terminal"], "type": "follow", "data": data });
        self.hosts.tell(&json!({ "method": "event", "params": event }));
    }

    fn news(&self) -> usize {
        let is_news = |record: &Value| record["message"]["method"] == "_circus/helpers_changed";
        records(&self.journal).iter().filter(|record| is_news(record)).count()
    }

    async fn stop(&self) {
        ask(self.address, "POST", "/agents/fake/stop", "").await;
    }
}

fn is_there(chat: &Value) -> bool {
    Path::new(chat["terminal"].as_str().unwrap()).exists()
}

fn closed(answer: &str) -> Vec<Value> {
    let closed: Vec<Value> = serde_json::from_str(answer).unwrap_or_else(|_| panic!("{answer}"));
    closed.into_iter().map(|chat| chat["session"].clone()).collect()
}

#[tokio::test]
async fn a_helper_closes_with_all_helpers_under_it() {
    let chats = Chats::new("closing").await;
    let owner = chats.start(None).await;
    let helper = chats.start(Some(&owner)).await;
    let under = chats.start(Some(&helper)).await;
    let other = chats.start(Some(&owner)).await;
    let session = helper["session"].as_str().unwrap();
    let of = Conversation { agent: "fake", session };
    let page = || chats.store.page(of, None).unwrap();
    let entry = json!({ "id": "e1", "customType": "note" });
    chats.store.keep_entries(of, std::slice::from_ref(&entry)).unwrap();
    assert_eq!(page().entries, std::slice::from_ref(&entry));

    let news = chats.news();
    assert_eq!(closed(&chats.close(&helper, &owner).await), [helper["session"].clone(), under["session"].clone()]);
    assert_eq!([&owner, &helper, &under, &other].map(is_there), [true, false, false, true]);
    let mut left = chats.listed("/helpers").await;
    left.sort_by_key(Value::to_string);
    let mut expected = vec![owner["session"].clone(), other["session"].clone()];
    expected.sort_by_key(Value::to_string);
    assert_eq!(left, expected);
    let gone = chats.listed("/helpers/closed").await;
    assert_eq!(gone.len(), 2);
    assert!(gone.contains(&helper["session"]) && gone.contains(&under["session"]), "{gone:?}");
    assert_eq!(chats.news(), news + 2, "the windows ask for the lists again");

    // What the agent still told arrives late.
    assert!(page().entries.is_empty());
    chats.store.keep_entries(of, std::slice::from_ref(&entry)).unwrap();
    let new = json!({ "agent": "fake", "session": session, "type": "note", "data": 1 });
    assert_eq!(chats.post("/entries", &new).await, "The chat is closed");
    assert!(page().entries.is_empty(), "nothing of the conversation comes back");

    // The user finds the session at its agent and opens it again.
    let params = json!({ "sessionId": session, "cwd": chats.folder.0, "mcpServers": [] });
    let resume = json!({ "jsonrpc": "2.0", "id": "again", "method": "session/resume", "params": params });
    chats.post("/agents/fake/messages", &resume).await;
    assert_eq!(chats.listed("/helpers/closed").await, [under["session"].clone()]);
    // Its terminal starts meanwhile. The end of the test removes the files that this start waits for.
    let answer = || {
        let is_answer = |record: &Value| record["message"]["id"] == "again" && record["direction"] == "from_agent";
        records(&chats.journal).into_iter().find(is_answer)
    };
    until("the session opens again", || answer().is_some()).await;
    let answer = answer().unwrap();
    assert!(answer["message"]["error"].is_null(), "{answer}");
    chats.stop().await;
}

#[tokio::test]
async fn a_helper_that_was_killed_can_still_be_closed() {
    let chats = Chats::new("closing-killed").await;
    let owner = chats.start(None).await;
    let helper = chats.start(Some(&owner)).await;
    kill_in_core(&helper);
    assert!(chats.listed("/helpers").await.contains(&helper["session"]), "its chat stays");
    assert_eq!(closed(&chats.close(&helper, &owner).await), [helper["session"].clone()]);
    assert!(!chats.listed("/helpers").await.contains(&helper["session"]));
    chats.stop().await;
}

#[tokio::test]
async fn a_close_waits_until_the_host_knows_who_talks_with_the_user() {
    let chats = Chats::without_relations("closing-early").await;
    let owner = chats.start(None).await;
    let helper = chats.start(Some(&owner)).await;
    let mut close = std::pin::pin!(chats.close(&helper, &owner));
    assert!(timeout(Duration::from_millis(300), &mut close).await.is_err());
    assert!(is_there(&helper));
    chats.follow_relations();
    assert_eq!(closed(&close.await), [helper["session"].clone()]);
    chats.stop().await;
}

#[tokio::test]
async fn an_agent_closes_only_its_own_helpers() {
    let chats = Chats::new("closing-refused").await;
    let owner = chats.start(None).await;
    let stranger = chats.start(None).await;
    let helper = chats.start(Some(&owner)).await;
    let under = chats.start(Some(&helper)).await;
    let all = [&owner, &stranger, &helper, &under];
    let refused = async |chat: &Value, asks: &Value| {
        let answer = chats.close(chat, asks).await;
        assert!(serde_json::from_str::<Value>(&answer).is_err(), "{answer}");
        assert_eq!(all.map(is_there), [true; 4], "{answer}");
        assert!(chats.listed("/helpers/closed").await.is_empty(), "{answer}");
    };
    refused(&helper, &stranger).await;
    refused(&under, &owner).await;
    refused(&owner, &stranger).await;
    refused(&owner, &owner).await;
    refused(&json!({ "terminal": "/no/terminal" }), &owner).await;

    // The user talks with the lower one.
    let news = chats.news();
    chats.follow(&under, &helper, true);
    until("the talk", || chats.news() == news + 1).await;
    refused(&under, &helper).await;
    refused(&helper, &owner).await;
    chats.stop().await;
}

#[tokio::test]
async fn an_agent_does_not_close_a_chat_that_it_only_claimed() {
    let hosts = Chats::new("closing-claimed").await;
    let owner = hosts.start(None).await;
    // As a window does it for the user.
    let params = json!({ "cwd": hosts.folder.0, "mcpServers": [] });
    let new = json!({ "jsonrpc": "2.0", "id": "new", "method": "session/new", "params": params });
    hosts.post("/agents/fake/messages", &new).await;
    let session = || {
        let records = records(&hosts.journal);
        let answer =
            records.iter().find(|record| record["message"]["id"] == "new" && record["message"]["result"].is_object());
        answer.map(|record| record["message"]["result"]["sessionId"].as_str().unwrap().to_owned())
    };
    until("the chat of the user", || session().is_some()).await;
    let start = hosts.hosts.folder().join(format!("{}.start", session().unwrap()));
    let terminal = || {
        serde_json::from_str::<Value>(&fs::read_to_string(&start).ok()?).ok()?["terminal"].as_str().map(str::to_owned)
    };
    until("its terminal", || terminal().is_some()).await;
    let chat = json!({ "terminal": terminal() });

    let news = hosts.news();
    hosts.follow(&chat, &owner, false);
    until("the claim", || hosts.news() == news + 1).await;
    let answer = hosts.close(&chat, &owner).await;
    assert!(serde_json::from_str::<Value>(&answer).is_err(), "{answer}");
    assert!(is_there(&chat));
    hosts.stop().await;
}

/// The core kills a keeper that takes too long to end, so the keeper cannot say why it is gone.
#[tokio::test]
async fn a_killed_keeper_is_an_end_only_if_its_terminal_ended() {
    for (name, state, start) in [
        ("silent-killed", None, "Exited"),
        ("silent-asleep", Some("asleep"), "Exited"),
        ("silent-crashed", Some("live"), "Lost the connection"),
    ] {
        let hosts = Hosts::new(name, Protocol::PiRpc, "fake-pi.mjs");
        let run = hosts.start(1).await;
        let folder = Folder::new(name);
        run.request(1, "session/new", json!({ "cwd": folder.0, "mcpServers": [] })).await;
        assert!(said(&run, start).is_none());
        hosts.end_silently(state);
        run.wait_for(|record| {
            record["text"].as_str().is_some_and(|text| text.starts_with("Exited") || text.starts_with("Lost"))
        })
        .await;
        assert!(said(&run, start).is_some(), "{name}: {:#?}", run.records().last());
        run.agent.stop().await;
    }
}

fn said(run: &Run, start: &str) -> Option<Value> {
    run.records().into_iter().find(|record| record["text"].as_str().is_some_and(|text| text.starts_with(start)))
}

fn kill_in_core(chat: &Value) {
    let status = Command::new(common::hosts::CORE).args(["kill", chat["terminal"].as_str().unwrap()]).status().unwrap();
    assert!(status.success());
}
