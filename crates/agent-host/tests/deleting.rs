//! The user deletes the history of closed chats for good.

mod common;

use std::{
    collections::BTreeMap,
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};

use agent_host::{
    agents::Protocol,
    extensions::Extensions,
    history::{Conversation, Item, Recorder, Store},
    journal::{AgentLog, Journal},
    schema::Schema,
    server::Host,
    summaries::SettingsFile,
};
use rusqlite::{Connection, types::Value as Cell};
use serde_json::{Value, json};

use common::{ask, exchange, fake_agent, hosts::Folder, serve};

const TIME: &str = "2026-01-01T00:00:00Z";

/// Each table with sessions, and its rows by their sessions.
type Tables = BTreeMap<String, BTreeMap<String, Vec<String>>>;

/// A host whose agent tells what the test says. The IDs of its messages are their texts.
struct Chats {
    folder: Folder,
    store: Arc<Store>,
    recorder: Arc<Recorder>,
    address: SocketAddr,
}

fn of(session: &str) -> Conversation<'_> {
    Conversation { agent: "fake", session }
}

fn message(id: &str) -> Value {
    let kind = if id.starts_with('u') { "user_message" } else { "agent_message" };
    said(kind, id, &json!([{ "type": "text", "text": id }]))
}

fn said(kind: &str, id: &str, content: &Value) -> Value {
    json!({ "sessionUpdate": kind, "messageId": id, "content": content, "_meta": { "app.circus/time": TIME } })
}

fn cursor(name: &str, id: &str) -> Value {
    json!({
        "sessionUpdate": "cursor_update",
        "cursorId": name,
        "anchor": { "type": "user_message", "messageId": id, "position": "before" },
        "capabilities": { "fork": {}, "rewind": {} },
        "_meta": { "app.circus/time": TIME },
    })
}

impl Chats {
    async fn new(name: &str) -> Self {
        let folder = Folder::new(name);
        fs::create_dir_all(folder.0.join("recordings")).unwrap();
        let journal = Arc::new(Journal::create(&folder.0.join("journal")).unwrap());
        let settings = Arc::new(SettingsFile::open(&folder.0.join("settings.json")).unwrap());
        let store = Arc::new(Store::open(&folder.0.join("history.sqlite")).unwrap());
        let recorder = Arc::new(Recorder::new("fake", store.clone(), AgentLog::new("fake", journal.clone()), true));
        let agent = fake_agent(Protocol::PiRpc, "fake-pi.mjs").recording_to(folder.0.join("recordings"));
        let schema = Arc::new(Schema::pinned());
        let host = Host::new(vec![agent], Extensions::default(), journal, schema, store.clone(), settings);
        Self { folder, store, recorder, address: serve(host).await }
    }

    fn history(&self) -> PathBuf {
        self.folder.0.join("history.sqlite")
    }

    fn tell(&self, session: &str, updates: &[Value]) {
        for update in updates {
            let params = json!({ "sessionId": session, "update": update });
            self.recorder.take(&json!({ "method": "session/update", "params": params }));
        }
        self.recorder.save();
    }

    fn replay(&self, session: &str, updates: &[Value]) {
        let params = json!({ "sessionId": session, "replayFrom": { "type": "start" } });
        self.recorder.sent(&json!({ "id": "open", "method": "session/resume", "params": params }));
        self.tell(session, updates);
        self.recorder.take(&json!({ "id": "open", "result": {} }));
    }

    fn fork(&self, source: &str, fork: &str) {
        self.recorder.sent(&json!({ "id": "fork", "method": "session/fork", "params": { "sessionId": source } }));
        self.recorder.take(&json!({ "id": "fork", "result": { "sessionId": fork } }));
    }

    /// Everything that the history can know of a chat. The word is in each text.
    fn fill(&self, session: &str, word: &str) {
        let (user, answer) = (format!("u {word}"), format!("a {word}"));
        let turn = [message(&user), cursor(&format!("c {word}"), &user), message(&answer)];
        self.replay(session, &turn);
        let core =
            json!({ "sessionId": session, "prompt": [{ "text": word }], "_meta": { "app.circus/fromCore": true } });
        self.recorder.sent(&json!({ "id": "core", "method": "session/prompt", "params": core }));
        self.recorder.save();
        self.keep_facts(session, word);
    }

    fn keep_facts(&self, session: &str, word: &str) {
        let of = of(session);
        self.store.keep_entries(of, &[json!({ "id": word, "customType": "note", "data": word })]).unwrap();
        self.store.keep_transcript(of, word, &json!({ "recording": word, "text": word })).unwrap();
        for (rules, time) in [("shared rules", "2026-01-01T00:00:00Z"), (word, "2026-01-01T00:00:01Z")] {
            let parts = json!([{ "kind": "prompt", "name": "rules", "text": rules }]);
            let prompt = serde_json::from_value(json!({ "parts": parts })).unwrap();
            self.store.keep_prompt(of, &prompt, &[time.parse().unwrap()]).unwrap();
        }
        self.store.keep_waiting(of, Some(&json!([{ "type": "text", "text": word }])), word).unwrap();
    }

    /// The system prompts, also those that no chat has.
    fn prompts(&self) -> Vec<String> {
        let database = Connection::open(self.history()).unwrap();
        let mut query = database.prepare("SELECT prompt FROM prompts").unwrap();
        query.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
    }

    fn page(&self, session: &str) -> Vec<Value> {
        self.recorder.page(session, None).unwrap().updates
    }

    fn tables(&self) -> Tables {
        let database = Connection::open(self.history()).unwrap();
        let names = "SELECT tables.name FROM sqlite_schema AS tables, pragma_table_info(tables.name) AS columns
            WHERE tables.type = 'table' AND columns.name = 'session'";
        let names: Vec<String> =
            database.prepare(names).unwrap().query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
        let rows_of = |name: &String| {
            let mut query = database.prepare(&format!("SELECT session, * FROM {name}")).unwrap();
            let width = query.column_count();
            let mut rows = query.query([]).unwrap();
            let mut sessions: BTreeMap<String, Vec<String>> = BTreeMap::new();
            while let Some(row) = rows.next().unwrap() {
                let cells: Vec<Cell> = (1..width).map(|at| row.get(at).unwrap()).collect();
                sessions.entry(row.get(0).unwrap()).or_default().push(format!("{cells:?}"));
            }
            sessions
        };
        names.iter().map(|name| (name.clone(), rows_of(name))).collect()
    }

    /// The names of the tables that know the chat.
    fn tables_with(&self, session: &str) -> Vec<String> {
        self.tables().into_iter().filter(|(_, rows)| rows.contains_key(session)).map(|(name, _)| name).collect()
    }

    async fn close(&self, sessions: &[&str]) {
        let chats: Vec<_> = sessions
            .iter()
            .map(|session| json!({ "agent": "fake", "session": session, "title": format!("About {session}"), "folder": "/srv" }))
            .collect();
        let answer = ask(self.address, "POST", "/chats/closed", &json!(chats).to_string()).await;
        assert_eq!(answer, "");
    }

    async fn delete(&self, session: &str, forks: &[&str]) -> u16 {
        let wanted = json!({ "agent": "fake", "session": session, "forks": forks }).to_string();
        let answer = exchange(self.address, "POST", "/chats/deleted", "", &wanted).await;
        answer.split(' ').nth(1).unwrap().parse().unwrap()
    }

    async fn get(&self, path: &str) -> Value {
        let answer = ask(self.address, "GET", path, "").await;
        serde_json::from_str(&answer).unwrap_or_else(|_| panic!("{answer}"))
    }

    async fn closed(&self) -> Vec<String> {
        sessions(&self.get("/chats/closed").await)
    }
}

fn sessions(chats: &Value) -> Vec<String> {
    let mut sessions: Vec<_> =
        chats.as_array().unwrap().iter().map(|chat| chat["session"].as_str().unwrap().to_owned()).collect();
    sessions.sort();
    sessions
}

fn is_in_file(path: &Path, word: &str) -> bool {
    fs::read(path).unwrap_or_default().windows(word.len()).any(|bytes| bytes == word.as_bytes())
}

#[tokio::test]
async fn nothing_of_a_deleted_chat_is_left() {
    let chats = Chats::new("deleting-all").await;
    let old_marks = "CREATE TABLE marks (agent TEXT NOT NULL, session TEXT NOT NULL, key TEXT NOT NULL) STRICT;
        INSERT INTO marks VALUES ('fake', 'gone', 'secretword'), ('fake', 'other', 'otherword');";
    Connection::open(chats.history()).unwrap().execute_batch(old_marks).unwrap();
    for (session, fork, word) in [("gone", "gone fork", "secretword"), ("other", "other fork", "otherword")] {
        chats.fill(session, word);
        chats.fork(session, fork);
        let turn = [message(&format!("u {word}")), cursor(&format!("f {word}"), &format!("u {word}"))];
        chats.replay(fork, &[&turn[..], &[message(&format!("a {word}")), message(&format!("u of {word}"))]].concat());
    }
    let long = |word: &str| said("agent_message", "a long", &json!([{ "type": "text", "text": word.repeat(2000) }]));
    chats.tell("gone", &[long("formerword")]);
    chats.tell("gone", &[long("secretword")]);
    let search = json!({
        "words": ["secretword"], "messages": true, "steps": true, "limit": 9,
        "sessions": [{ "agent": "fake", "session": "gone" }, { "agent": "fake", "session": "gone fork" }],
    });
    let search = || async { ask(chats.address, "POST", "/search", &search.to_string()).await };
    assert_ne!(search().await, "[]");
    chats.close(&["gone", "gone fork", "other", "other fork"]).await;
    for (session, word) in [("gone", "secretword"), ("other", "otherword")] {
        chats.store.mark_done(of(session)).unwrap();
        let call = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": word,
            "status": "completed",
            "content": [{ "type": "terminal", "terminalId": word }],
        });
        chats.store.save(of(session), &[Item::new(format!("toolCallId/{word}"), &call, None)]).unwrap();
    }
    chats.store.index_waiting().unwrap();
    // The close also started it in the background, and the tables must not change any more.
    chats.store.empty_pictures().unwrap();

    let before = chats.tables();
    for (name, rows) in before.iter().filter(|(name, _)| *name != "deleted") {
        assert!(rows.keys().any(|session| session.starts_with("gone")), "the test has nothing in {name}");
    }
    assert_eq!(chats.delete("gone", &["gone fork"]).await, 204);

    for session in ["gone", "gone fork"] {
        assert_eq!(chats.tables_with(session), ["closed", "deleted"]);
        assert!(chats.page(session).is_empty());
    }
    assert_eq!(search().await, "[]");
    let others = |tables: Tables| {
        let of_others = |rows: BTreeMap<String, Vec<String>>| -> Vec<_> {
            rows.into_iter().filter(|(session, _)| session.starts_with("other")).collect()
        };
        tables.into_iter().map(|(name, rows)| (name, of_others(rows))).collect::<Vec<_>>()
    };
    assert_eq!(others(chats.tables()), others(before));

    chats.store.clear_unused().unwrap();
    assert_eq!(chats.get("/chats/deleted").await, json!({ "clearing": false }));
    let history = chats.history();
    let log = history.with_extension("sqlite-wal");
    for word in ["secretword", "formerword", "About gone"] {
        assert!(!is_in_file(&history, word) && !is_in_file(&log, word), "{word}");
    }
    assert!(is_in_file(&history, "otherword"));
    assert_eq!(chats.prompts().len(), 2, "one of the other chat, and the one that both had");
    assert_eq!(chats.closed().await, ["other", "other fork"]);
    let gone = sessions(&chats.get("/helpers/closed").await);
    assert_eq!(gone, ["gone", "gone fork", "other", "other fork"], "each window still takes the chat away");
}

#[tokio::test]
async fn a_deletion_needs_the_consent_for_all_forks() {
    let chats = Chats::new("deleting-forks").await;
    chats.tell("s", &[message("u1"), message("a1")]);
    chats.fork("s", "f");
    chats.tell("f", &[message("u2")]);
    chats.fork("f", "g");
    chats.fork("s", "h");
    chats.close(&["s", "f", "g"]).await;

    let forks = chats.get("/chats/forks?agent=fake&session=s").await;
    assert_eq!(sessions(&forks), ["f", "g", "h"]);
    let fork = |session: &str| forks.as_array().unwrap().iter().find(|fork| fork["session"] == session).unwrap();
    assert_eq!(fork("g"), &json!({ "agent": "fake", "session": "g", "title": "About g", "closed": true }));
    assert_eq!(fork("h"), &json!({ "agent": "fake", "session": "h", "title": null, "closed": false }));
    assert_eq!(sessions(&chats.get("/chats/forks?agent=fake&session=f").await), ["g"]);

    let before = chats.tables();
    assert_eq!(chats.delete("s", &["f", "g", "h"]).await, 409, "one fork is open");
    chats.close(&["h"]).await;
    assert_eq!(chats.delete("s", &[]).await, 409);
    assert_eq!(chats.delete("s", &["f", "g"]).await, 409, "the user did not see one fork");
    assert_eq!(chats.delete("s", &["f", "g", "h", "x"]).await, 409);
    assert_eq!(chats.delete("unknown", &[]).await, 409, "it is not closed");
    let after = chats.tables();
    assert_eq!((&after["items"], &after["forks"]), (&before["items"], &before["forks"]));

    // A fork goes without its source.
    assert_eq!(chats.delete("f", &["g"]).await, 204);
    assert_eq!(chats.page("s").len(), 2);
    assert_eq!(chats.page("h").len(), 2);
    assert_eq!(chats.delete("s", &["h"]).await, 204);
    assert!(chats.tables()["items"].is_empty());
}

#[tokio::test]
async fn late_words_of_a_deleted_chat_do_not_come_back() {
    let chats = Chats::new("deleting-late").await;
    chats.fill("s", "word");
    chats.tell("source", &[message("u1")]);
    chats.fork("source", "f");
    chats.close(&["s", "f"]).await;
    assert_eq!(chats.delete("s", &[]).await, 204);
    assert_eq!(chats.delete("f", &[]).await, 204);

    chats.fill("s", "word");
    chats.tell("s", &[message("u late")]);
    chats.fork("source", "f");
    assert_eq!(chats.tables_with("s"), ["closed", "deleted"]);
    assert_eq!(chats.tables_with("f"), ["closed", "deleted"]);
    assert_eq!(chats.prompts(), [""; 0]);

    // The user opens the session again that the agent kept.
    let params = json!({ "sessionId": "s", "cwd": chats.folder.0, "mcpServers": [] });
    let resume = json!({ "jsonrpc": "2.0", "id": "again", "method": "session/resume", "params": params });
    ask(chats.address, "POST", "/agents/fake/messages", &resume.to_string()).await;
    chats.replay("s", &[message("u1"), message("a1")]);
    assert_eq!(chats.page("s").len(), 2);
    assert_eq!(chats.closed().await, [""; 0]);
    ask(chats.address, "POST", "/agents/fake/stop", "").await;
}

#[tokio::test]
async fn recordings_go_with_the_last_chat_that_has_them() {
    let chats = Chats::new("deleting-recordings").await;
    let recordings = chats.folder.0.join("recordings");
    let keep = |path: &Path| {
        fs::write(path, "sound").unwrap();
        fs::write(path.with_extension("txt"), "words").unwrap();
    };
    let [own, transcribed, shared] =
        ["own", "transcribed", "shared"].map(|name| recordings.join(format!("{name}.wav")));
    let foreign = chats.folder.0.join("foreign.wav");
    for path in [&own, &transcribed, &shared, &foreign] {
        keep(path);
    }
    let voice = |id: &str, path: &Path| {
        let uri = format!("file://{}", path.display());
        said("user_message", id, &json!([{ "type": "resource_link", "uri": uri, "name": "Voice message" }]))
    };
    chats.tell("s", &[voice("u1", &own), voice("u2", &shared), voice("u3", &foreign)]);
    chats.store.keep_transcript(of("s"), transcribed.to_str().unwrap(), &json!({ "text": "words" })).unwrap();
    chats.tell("other", &[voice("u1", &shared)]);
    chats.close(&["s", "other"]).await;

    assert_eq!(chats.delete("s", &[]).await, 204);
    let is_there = |path: &PathBuf| [path.exists(), path.with_extension("txt").exists()];
    assert_eq!([&own, &transcribed].map(is_there), [[false; 2]; 2]);
    assert_eq!([&shared, &foreign].map(is_there), [[true; 2]; 2]);
    assert_eq!(chats.delete("other", &[]).await, 204);
    assert_eq!(is_there(&shared), [false; 2]);
}

#[tokio::test]
async fn the_user_sees_how_much_a_closed_chat_has() {
    let chats = Chats::new("deleting-sizes").await;
    let text = "x".repeat(5000);
    chats.tell("long", &[said("agent_message", "a1", &json!([{ "type": "text", "text": text }]))]);
    chats.tell("open", &[message("a1")]);
    chats.close(&["long", "empty"]).await;

    let sizes = chats.get("/chats/closed/sizes").await;
    assert_eq!(sessions(&sizes), ["empty", "long"]);
    let bytes = |session: &str| {
        sizes.as_array().unwrap().iter().find(|chat| chat["session"] == session).unwrap()["bytes"].as_u64().unwrap()
    };
    assert_eq!(bytes("empty"), 0);
    assert!((5000..6000).contains(&bytes("long")), "{sizes}");
    let closed = chats.get("/chats/closed").await;
    let long = closed.as_array().unwrap().iter().find(|chat| chat["session"] == "long").unwrap();
    assert_eq!((&long["title"], &long["folder"], &long["owner"]), (&json!("About long"), &json!("/srv"), &Value::Null));
}
