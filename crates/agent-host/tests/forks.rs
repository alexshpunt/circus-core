//! A fork has only its own part in the history, and it still reads as one conversation.

mod common;

use std::{cell::Cell, fs, net::SocketAddr, path::Path, sync::Arc};

use agent_host::{
    agents::Protocol,
    extensions::Extensions,
    forks::{FORKS, Forks},
    history::{Recorder, Store},
    journal::{AgentLog, Journal},
    list::List,
    schema::Schema,
    server::Host,
    summaries::SettingsFile,
    work::Work,
};
use rusqlite::Connection;
use serde_json::{Value, json};

use common::{
    ask, fake_agent,
    hosts::{Folder, until},
    records, serve,
};

/// How many messages and steps each session has itself, in the order of the sessions.
fn stored(history: &Path) -> Vec<(String, i64)> {
    let database = Connection::open(history).unwrap();
    let mut query = database
        .prepare(
            "SELECT session, COUNT(*) FROM items WHERE key NOT GLOB 'cursorId/*' GROUP BY session ORDER BY session",
        )
        .unwrap();
    let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
    rows.map(Result::unwrap).collect()
}

/// A host with a fake Pi that keeps its sessions.
struct Chats {
    folder: Folder,
    journal: Arc<Journal>,
    list: Arc<List>,
    address: SocketAddr,
    requests: Cell<u64>,
}

impl Chats {
    async fn new(name: &str) -> Self {
        let folder = Folder::new(name);
        folder.write("keeps-sessions");
        let journal = Arc::new(Journal::create(&folder.0.join("journal")).unwrap());
        let settings = Arc::new(SettingsFile::open(&folder.0.join("settings.json")).unwrap());
        let store = Arc::new(Store::open(&folder.0.join("history.sqlite")).unwrap());
        let work = Arc::new(Work::new(folder.0.join("work.sqlite"), &[FORKS], journal.clone()));
        let list = Arc::new(List::new(folder.0.join("list.sqlite")));
        let agents =
            vec![fake_agent(Protocol::PiRpc, "fake-pi.mjs").with_forks(Arc::new(Forks::new(work, list.clone())))];
        let schema = Arc::new(Schema::pinned());
        let address = serve(Host::new(agents, Extensions::default(), journal.clone(), schema, store, settings)).await;
        Self { folder, journal, list, address, requests: Cell::new(0) }
    }

    fn told(&self, matches: impl Fn(&Value) -> bool) -> Option<Value> {
        records(&self.journal).into_iter().map(|record| record["message"].clone()).find(matches)
    }

    async fn send(&self, message: Value) {
        ask(self.address, "POST", "/agents/fake/messages", &message.to_string()).await;
    }

    async fn request(&self, method: &str, session: Option<&str>, more: Value) -> Value {
        self.requests.set(self.requests.get() + 1);
        let id = json!(self.requests.get());
        let mut params = json!({ "sessionId": session, "cwd": self.folder.0, "mcpServers": [] });
        params.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).await;
        let answer = || self.told(|message| message["id"] == id && message["method"].is_null());
        until(method, || answer().is_some()).await;
        let answer = answer().unwrap();
        assert!(answer["result"].is_object(), "{answer}");
        answer["result"].clone()
    }

    async fn fork(&self, source: &str) -> String {
        self.request("session/fork", Some(source), json!({})).await["sessionId"].as_str().unwrap().to_owned()
    }

    /// As a window that shows the chat for the first time.
    async fn open(&self, session: &str) {
        self.request("session/resume", Some(session), json!({ "replayFrom": { "type": "start" } })).await;
    }

    async fn say(&self, session: &str, text: &str) {
        let prompt = json!([{ "type": "text", "text": text }]);
        self.request("session/prompt", Some(session), json!({ "prompt": prompt })).await;
        until(text, || {
            self.told(|message| {
                message["params"]["sessionId"] == session && message["params"]["update"].to_string().contains(text)
            })
            .is_some()
        })
        .await;
    }

    async fn texts(&self, session: &str) -> Vec<String> {
        let page = ask(self.address, "POST", "/agents/fake/history", &json!({ "session": session }).to_string()).await;
        let page: Value = serde_json::from_str(&page).unwrap();
        let updates = page["updates"].as_array().unwrap().iter();
        let updates = updates.filter(|update| update["sessionUpdate"] != "cursor_update");
        updates
            .map(|update| update["content"][0]["text"].as_str().or(update["toolCallId"].as_str()).unwrap().to_owned())
            .collect()
    }

    /// The sessions where the search finds the words, with the number of the places.
    async fn search(&self, word: &str, sessions: &[String]) -> Vec<(String, u64)> {
        let sessions: Vec<_> = sessions.iter().map(|session| json!({ "agent": "fake", "session": session })).collect();
        let wanted = json!({ "words": [word], "messages": true, "steps": false, "sessions": sessions, "limit": 99 });
        let found = ask(self.address, "POST", "/search", &wanted.to_string()).await;
        let found: Vec<Value> = serde_json::from_str(&found).unwrap_or_else(|_| panic!("{found}"));
        let found = found.iter();
        found.map(|chat| (chat["session"].as_str().unwrap().to_owned(), chat["count"].as_u64().unwrap())).collect()
    }
}

#[tokio::test]
async fn ten_opened_forks_store_the_shared_part_once() {
    let chats = Chats::new("forks-ten").await;
    let source = chats.request("session/new", None, json!({})).await["sessionId"].as_str().unwrap().to_owned();
    let prompt = json!([{ "type": "text", "text": "Go" }]);
    chats.request("session/prompt", Some(&source), json!({ "prompt": prompt })).await;
    let question = || chats.told(|message| message["method"] == "elicitation/create");
    until("the question", || question().is_some()).await;
    let accept = json!({ "action": "accept", "content": { "answer": true } });
    chats.send(json!({ "jsonrpc": "2.0", "id": question().unwrap()["id"], "result": accept })).await;
    until("the end", || chats.told(|message| message["params"]["update"]["stopReason"].is_string()).is_some()).await;
    let shared = chats.texts(&source).await;
    assert_eq!(shared.len(), 4, "{shared:?}");

    let mut sessions = vec![source.clone()];
    for number in 0..10 {
        let fork = chats.fork(&source).await;
        chats.open(&fork).await;
        assert_eq!(chats.texts(&fork).await, shared);
        let own = format!("just {number}");
        chats.say(&fork, &own).await;
        // The replay has the own part too now.
        chats.open(&fork).await;
        assert_eq!(chats.texts(&fork).await, [&shared[..], &[own]].concat());
        sessions.push(fork);
    }

    let mut expected: Vec<_> = sessions.iter().map(|session| (session.clone(), 1)).collect();
    expected[0].1 = 4;
    expected.sort();
    assert_eq!(stored(&chats.folder.0.join("history.sqlite")), expected);

    assert_eq!(chats.search("done", &sessions).await, [(source, 1)]);
    assert_eq!(chats.search("done", &sessions[3..4]).await, [(sessions[3].clone(), 1)], "without its source");
    assert_eq!(chats.search("just", &sessions).await.len(), 10);
    let family = [sessions[3].clone(), chats.fork(&sessions[3]).await];
    assert_eq!(chats.search("done", &family).await, [(sessions[3].clone(), 1)], "a fork and its fork");
    ask(chats.address, "POST", "/agents/fake/stop", "").await;
}

#[tokio::test]
async fn the_agent_of_a_fork_hears_that_it_is_one_and_no_window_shows_it() {
    let chats = Chats::new("forks-note").await;
    let source = chats.request("session/new", None, json!({})).await["sessionId"].as_str().unwrap().to_owned();
    let add = json!({
        "op": "add", "id": "row", "kind": "chat", "parent": null, "identity": json!(["", "fake", source]).to_string(),
        "fields": { "name": "Keep the cart" },
    });
    let operation = json!({ "id": "add", "name": "add", "changes": [add] });
    chats.list.change(serde_json::from_value(operation).unwrap()).unwrap();
    chats.say(&source, "just the source").await;
    let fork = chats.fork(&source).await;
    chats.open(&fork).await;
    chats.say(&fork, "just one").await;
    chats.say(&fork, "just two").await;

    // The lines that Pi got.
    let records = records(&chats.journal);
    let got = |text: &str| {
        let mut messages = records.iter().filter_map(|record| record["native"]["message"].as_str());
        messages.find(|message| message.starts_with(text)).unwrap_or_else(|| panic!("Pi did not get {text}")).to_owned()
    };
    let first = got("just one");
    assert!(first.contains("<circus from=\"Fork\">"), "{first}");
    assert!(first.contains(&format!("“Keep the cart” (fake/{source})")), "{first}");
    assert_eq!(got("just two"), "just two");
    assert_eq!(got("just the source"), "just the source");
    assert_eq!(chats.texts(&fork).await, ["just the source", "just one", "just two"]);
    ask(chats.address, "POST", "/agents/fake/stop", "").await;
}

/// An agent that tells what the test says. The IDs of its messages are their texts.
struct Agent {
    recorder: Arc<Recorder>,
    history: std::path::PathBuf,
}

const TIME: &str = "2026-01-01T00:00:00Z";

fn message(id: &str) -> Value {
    let kind = if id.contains('u') { "user_message" } else { "agent_message" };
    named(kind, id, id)
}

fn named(kind: &str, id: &str, text: &str) -> Value {
    let content = json!([{ "type": "text", "text": text }]);
    json!({ "sessionUpdate": kind, "messageId": id, "content": content, "_meta": { "app.circus/time": TIME } })
}

/// The cursor `<name>` before the message of the user with this ID.
fn cursor(name: &str, id: &str) -> Value {
    json!({
        "sessionUpdate": "cursor_update",
        "cursorId": name,
        "anchor": { "type": "user_message", "messageId": id, "position": "before" },
        "capabilities": { "fork": {}, "rewind": {} },
        "_meta": { "app.circus/time": TIME },
    })
}

fn call(id: &str, status: &str) -> Value {
    json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "status": status, "_meta": { "app.circus/time": TIME } })
}

/// The agent of most tests: two turns, with a cursor before each one.
fn two_turns() -> Vec<Value> {
    vec![message("u1"), cursor("c1", "u1"), message("a1"), message("u2"), cursor("c2", "u2"), message("a2")]
}

impl Agent {
    fn new(name: &str, has_dated_replays: bool) -> Self {
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&folder);
        let log = AgentLog::new("fake", Arc::new(Journal::create(&folder).unwrap()));
        let history = folder.join("history.sqlite");
        let recorder = Recorder::new("fake", Arc::new(Store::open(&history).unwrap()), log, has_dated_replays);
        Self { recorder: Arc::new(recorder), history }
    }

    fn tell(&self, session: &str, updates: &[Value]) {
        for update in updates {
            let params = json!({ "sessionId": session, "update": update });
            self.recorder.take(&json!({ "method": "session/update", "params": params }));
        }
    }

    fn fork(&self, source: &str, at: Option<&str>, fork: &str) {
        let params = json!({ "sessionId": source, "cursorId": at });
        self.recorder.sent(&json!({ "id": "fork", "method": "session/fork", "params": params }));
        self.recorder.take(&json!({ "id": "fork", "result": { "sessionId": fork } }));
    }

    fn replay(&self, session: &str, updates: &[Value]) {
        let params = json!({ "sessionId": session, "replayFrom": { "type": "start" } });
        self.recorder.sent(&json!({ "id": "open", "method": "session/resume", "params": params }));
        self.tell(session, updates);
        self.recorder.take(&json!({ "id": "open", "result": {} }));
    }

    fn rewind(&self, session: &str, cursor: &str) {
        self.tell(session, &[json!({ "sessionUpdate": "session_rewound", "cursorId": cursor })]);
    }

    /// The IDs of the messages, the calls and the cursors, as a window gets them.
    fn ids(&self, session: &str) -> String {
        let updates = self.recorder.page(session, None).unwrap().updates;
        let id = |update: &Value| {
            let ids = ["messageId", "toolCallId", "cursorId"].map(|name| update[name].as_str().map(str::to_owned));
            ids.into_iter().flatten().next().unwrap()
        };
        updates.iter().map(id).collect::<Vec<_>>().join(" ")
    }

    fn own(&self, session: &str) -> i64 {
        stored(&self.history).into_iter().find(|(name, _)| name == session).map_or(0, |(_, count)| count)
    }
}

#[tokio::test]
async fn fork_of_a_fork_reads_through_both_sources() {
    let agent = Agent::new("forks-of-forks", true);
    agent.tell("s", &two_turns());
    agent.fork("s", None, "f");
    agent.tell("f", &[message("u3"), message("a3")]);
    agent.fork("f", None, "g");
    agent.tell("g", &[message("u4")]);
    agent.tell("s", &[message("u5"), message("a5")]);

    let replay = [&two_turns()[..], &["u3", "a3", "u4"].map(message)].concat();
    for _ in 0..2 {
        agent.replay("g", &replay);
        assert_eq!(agent.ids("g"), "u1 c1 a1 u2 c2 a2 u3 a3 u4");
        assert_eq!(["s", "f", "g"].map(|session| agent.own(session)), [6, 2, 1]);
    }
    assert_eq!(agent.ids("s"), "u1 c1 a1 u2 c2 a2 u5 a5");

    // A fork that did not say anything has no items, and it can be a source too.
    agent.fork("s", None, "quiet");
    agent.fork("quiet", None, "h");
    assert_eq!(agent.ids("h"), "u1 a1 u2 a2 u5 a5");
}

#[tokio::test]
async fn fork_at_a_cursor_shares_only_what_is_before_it() {
    let agent = Agent::new("forks-at-a-cursor", true);
    agent.tell("s", &two_turns());
    agent.fork("s", Some("c2"), "f");
    agent.fork("s", Some("c1"), "from the start");
    agent.tell("f", &[message("u3")]);
    assert_eq!((agent.ids("f").as_str(), agent.own("f")), ("u1 a1 u3", 1));
    assert_eq!(agent.ids("from the start"), "");

    // Its own cursor in the shared part.
    agent.replay("f", &[message("u1"), cursor("c1", "u1"), message("a1"), message("u3")]);
    agent.fork("f", Some("c1"), "g");
    assert_eq!(agent.ids("g"), "");
}

#[tokio::test]
async fn fork_keeps_what_its_source_goes_back_from() {
    let agent = Agent::new("forks-source-rewinds", true);
    agent.tell("s", &two_turns());
    agent.fork("s", None, "f");
    agent.replay("f", &two_turns());
    agent.fork("f", None, "g");
    agent.tell("g", &[message("u3")]);
    agent.fork("s", Some("c2"), "early");

    agent.rewind("s", "c2");
    agent.tell("s", &[message("u9")]);
    assert_eq!(agent.ids("s"), "u1 c1 a1 u9");
    assert_eq!(agent.ids("f"), "u1 c1 a1 u2 c2 a2");
    assert_eq!(agent.ids("g"), "u1 a1 u2 a2 u3");
    assert_eq!(agent.ids("early"), "u1 a1");
    // The first turn is still only in the source.
    assert_eq!(["s", "f", "early"].map(|session| agent.own(session)), [3, 2, 0]);

    agent.replay("f", &two_turns());
    assert_eq!((agent.ids("f").as_str(), agent.own("f")), ("u1 c1 a1 u2 c2 a2", 2));
    agent.rewind("s", "c1");
    assert_eq!(agent.ids("s"), "");
    assert_eq!(agent.ids("f"), "u1 c1 a1 u2 c2 a2");
    assert_eq!(agent.ids("early"), "u1 a1");
}

#[tokio::test]
async fn fork_goes_back_into_the_shared_part() {
    let agent = Agent::new("forks-rewind", true);
    agent.tell("s", &two_turns());
    agent.fork("s", None, "f");
    agent.replay("f", &two_turns());
    agent.tell("f", &[message("u3"), cursor("c3", "u3"), message("a3")]);
    agent.fork("f", None, "g");

    agent.rewind("f", "c3");
    assert_eq!(agent.ids("f"), "u1 c1 a1 u2 c2 a2");
    agent.rewind("f", "c2");
    agent.tell("f", &[message("u4")]);
    assert_eq!((agent.ids("f").as_str(), agent.own("f")), ("u1 c1 a1 u4", 1));
    assert_eq!(agent.ids("g"), "u1 a1 u2 a2 u3 a3");
    assert_eq!(agent.ids("s"), "u1 c1 a1 u2 c2 a2");
}

/// Claude names the messages of the user and the cursors again, OpenCode each message. Both tell no times.
#[tokio::test]
async fn agent_can_give_the_shared_messages_other_ids() {
    let agent = Agent::new("forks-other-ids", false);
    agent.tell("s", &two_turns());
    agent.fork("s", None, "f");
    let mut replay = vec![
        named("user_message", "x1", "u1"),
        cursor("y1", "x1"),
        named("agent_message", "x2", "a1"),
        named("user_message", "x3", "u2"),
        cursor("y2", "x3"),
        named("agent_message", "x4", "a2"),
    ];
    for update in &mut replay {
        update.as_object_mut().unwrap().remove("_meta");
    }
    agent.replay("f", &replay);
    assert_eq!((agent.ids("f").as_str(), agent.own("f")), ("u1 y1 a1 u2 y2 a2", 0));

    agent.tell("f", &[message("u3")]);
    replay.push(message("u3"));
    agent.replay("f", &replay);
    assert_eq!((agent.ids("f").as_str(), agent.own("f")), ("u1 y1 a1 u2 y2 a2 u3", 1));
    let anchors = agent.recorder.page("f", None).unwrap().updates;
    assert_eq!(anchors[1]["anchor"]["messageId"], "u1", "the window knows only this ID");

    // The agent can offer something else there at any time, and it still uses its own ID.
    agent.tell("f", &[cursor("y2", "x3")]);
    agent.fork("f", Some("y2"), "g");
    assert_eq!(agent.ids("g"), "u1 a1");
    agent.rewind("f", "y2");
    assert_eq!(agent.ids("f"), "u1 y1 a1");
    assert_eq!(agent.ids("s"), "u1 c1 a1 u2 c2 a2");
}

/// A helper starts as a fork in the middle of the call of its owner.
#[tokio::test]
async fn call_without_a_result_is_not_shared() {
    let agent = Agent::new("forks-open-call", true);
    agent.tell("s", &[message("u1"), call("t1", "completed"), call("t2", "in_progress")]);
    agent.fork("s", None, "f");
    agent.replay("f", &[message("u1"), call("t1", "completed"), call("t2", "failed"), message("u2")]);
    agent.tell("s", &[call("t2", "completed"), message("a1")]);

    let status = |session: &str| {
        let updates = agent.recorder.page(session, None).unwrap().updates;
        updates.iter().find(|update| update["toolCallId"] == "t2").unwrap()["status"].clone()
    };
    assert_eq!(["s", "f"].map(status), ["completed", "failed"]);
    assert_eq!((agent.ids("f").as_str(), agent.own("f")), ("u1 t1 t2 u2", 2));
}

/// An extension can have moved the part before a compaction out of the session.
#[tokio::test]
async fn compacted_replays_leave_the_shared_part_as_it_is() {
    let agent = Agent::new("forks-compacted", true);
    agent.tell("s", &two_turns());
    agent.fork("s", None, "f");
    agent.replay("s", &[message("a2"), message("u3")]);
    agent.replay("f", &[message("a2"), message("u4")]);
    assert_eq!(agent.ids("s"), "u1 c1 a1 u2 c2 a2 u3");
    assert_eq!((agent.ids("f").as_str(), agent.own("f")), ("u1 a1 u2 a2 u4", 1));
}

#[tokio::test]
async fn fork_with_something_between_the_shared_messages_gets_its_own_copy_from_there() {
    let agent = Agent::new("forks-gap", true);
    agent.tell("s", &two_turns());
    agent.fork("s", None, "f");
    let replay = ["u1", "a1", "a1b", "u2", "a2", "u3"].map(message);
    for _ in 0..2 {
        agent.replay("f", &replay);
        assert_eq!((agent.ids("f").as_str(), agent.own("f")), ("u1 a1 a1b u2 a2 u3", 4));
    }
    assert_eq!(agent.ids("s"), "u1 c1 a1 u2 c2 a2");
}
