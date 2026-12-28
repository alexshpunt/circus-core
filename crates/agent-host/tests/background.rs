//! The terminals that Pi runs in the background, with a fake Pi process and a fake Herdr Core.
#![cfg(unix)]

mod common;

use std::{net::SocketAddr, sync::Arc};

use agent_host::{
    agents::Protocol, extensions::Extensions, journal::Journal, schema::Schema, server::Host, summaries::SettingsFile,
};
use serde_json::{Value, json};

use common::{
    ask, empty_history, exchange,
    hosts::{Folder, Hosts, until},
    records, serve, update,
};

const BACKGROUND: &str = "app.circus/background";

// The fake Core tells every host of this test program about all terminals, so their names differ between the tests.
struct Chat<'a> {
    hosts: &'a Hosts,
    journal: Arc<Journal>,
    address: SocketAddr,
    session: String,
}

impl<'a> Chat<'a> {
    async fn open(hosts: &'a Hosts, folder: &Folder) -> Self {
        let journal = Arc::new(Journal::create(&folder.0.join("journal")).unwrap());
        let settings = Arc::new(SettingsFile::open(&folder.0.join("settings.json")).unwrap());
        let schema = Arc::new(Schema::pinned());
        let agents = vec![hosts.agent()];
        let host =
            Arc::new(Host::new(agents, Extensions::default(), journal.clone(), schema, empty_history(), settings));
        let listens = host.clone();
        tokio::spawn(async move { listens.follow_helpers().await });
        let address = serve(host).await;
        let wanted = json!({ "folder": folder.0, "agent": "fake" });
        let opened = ask(address, "POST", "/helpers", &wanted.to_string()).await;
        let opened: Value = serde_json::from_str(&opened).unwrap();
        Self { hosts, journal, address, session: opened["session"].as_str().unwrap().to_owned() }
    }

    fn label(&self, id: &str, background: bool) -> Value {
        let label = json!({
            "version": 1, "session": id, "agent": self.session, "tool": "bash", "background": background,
            "started": format!("2026-01-01T00:00:0{}.000Z", id.len()), "command": "npm run dev", "name": "server",
            "toolCallId": "call-1", "parentToolCallId": null,
        });
        json!({ "pi.shell": label.to_string() })
    }

    fn tell(&self, terminal: &str, kind: &str, data: Value) {
        self.hosts.tell(&json!({
            "method": "event", "params": { "terminal": terminal, "type": kind, "data": data },
        }));
    }

    fn create(&self, address: &str, id: &str, background: bool) {
        let labels = self.label(id, background);
        self.tell(address, "created", json!({ "address": address, "labels": labels, "state": "live" }));
    }

    async fn send(&self, id: u64, method: &str, params: Value) -> Value {
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        ask(self.address, "POST", "/agents/fake/messages", &message.to_string()).await;
        let is_answer = |record: &Value| record["message"]["id"] == id && record["message"]["method"].is_null();
        until("the answer", || records(&self.journal).iter().any(is_answer)).await;
        records(&self.journal).into_iter().find(is_answer).unwrap()["message"].clone()
    }

    async fn stop(&self, request: u64, terminal: &str) -> Value {
        self.send(request, "terminal/cancel", json!({ "sessionId": self.session, "terminalId": terminal })).await
    }

    fn updates(&self) -> Vec<Value> {
        records(&self.journal).iter().map(update).filter(|update| update.is_object()).cloned().collect()
    }

    /// The IDs in the last list.
    fn listed(&self) -> Vec<String> {
        let updates = self.updates();
        let state = updates.iter().rfind(|update| update["sessionUpdate"] == "state_update").unwrap();
        let list = state["background"].as_array().unwrap().iter();
        list.map(|entry| entry["terminalId"].as_str().unwrap().to_owned()).collect()
    }

    fn terminal(&self, id: &str) -> Value {
        let is_it = |update: &&Value| update["terminalId"] == id;
        self.updates().iter().rfind(is_it).cloned().unwrap_or_default()
    }

    async fn end(&self) {
        ask(self.address, "POST", "/agents/fake/stop", "").await;
    }
}

#[tokio::test]
async fn a_window_sees_only_what_the_chat_runs_in_the_background() {
    let hosts = Hosts::new("background", Protocol::PiRpc, "fake-pi.mjs");
    let folder = Folder::new("background");
    let chat = Chat::open(&hosts, &folder).await;

    chat.create("t1", "a", false);
    chat.create("other/t2", "bb", true);
    until("the first one", || chat.listed() == ["bb"]).await;
    let shown = chat.terminal("bb");
    assert_eq!(shown["command"], "npm run dev");
    assert_eq!(shown["capabilities"], json!({ "cancel": {} }));
    let about = &shown["_meta"][BACKGROUND];
    assert_eq!((&about["name"], &about["machine"]), (&json!("server"), &json!("other")));
    assert_eq!((&about["toolCallId"], &about["program"]), (&json!("call-1"), &Value::Null));
    assert_eq!(chat.terminal("a"), Value::Null);

    // A command that takes too long moves to the background.
    chat.tell("t1", "labels", json!({ "labels": chat.label("a", true) }));
    until("both", || chat.listed() == ["a", "bb"]).await;
    chat.tell("t1", "foreground", json!({ "name": "node", "argv": ["node", "server.js"] }));
    until("the program", || chat.terminal("a")["_meta"][BACKGROUND]["program"] == "node server.js").await;

    chat.tell("other/t2", "finished", json!({ "exit_code": 3, "finished_ms": 1_000 }));
    until("the end", || chat.listed() == ["a"]).await;
    let ended = chat.terminal("bb");
    assert_eq!((&ended["exitStatus"]["exitCode"], &ended["capabilities"]), (&json!(3), &Value::Null));
    assert_eq!(ended["_meta"][BACKGROUND]["endedAt"], "1970-01-01T00:00:01Z");
    // ACP: the end of a terminal comes before the list without it.
    let updates = chat.updates();
    let end = updates.iter().position(|update| *update == ended).unwrap();
    let list = json!([{ "type": "terminal", "terminalId": "a" }]);
    assert!(end < updates.iter().rposition(|update| update["background"] == list).unwrap());
    let problems = records(&chat.journal).into_iter().filter(|record| record["problems"][0].is_string());
    assert_eq!(problems.collect::<Vec<_>>(), Vec::<Value>::new());
    chat.end().await;
}

#[tokio::test]
async fn the_next_host_and_the_next_window_get_the_same_list() {
    let hosts = Hosts::new("background-again", Protocol::PiRpc, "fake-pi.mjs");
    let folder = Folder::new("background-again");
    let chat = Chat::open(&hosts, &folder).await;
    chat.create("t3", "c", true);
    chat.create("t4", "dd", true);
    chat.tell("t4", "finished", json!({ "exit_code": 0, "finished_ms": 1_000 }));
    until("the list", || chat.listed() == ["c"] && chat.terminal("dd")["exitStatus"].is_object()).await;

    let before = chat.updates().len();
    let from_start = json!({ "sessionId": chat.session, "cwd": folder.0, "replayFrom": { "type": "start" } });
    chat.send(1, "session/resume", from_start).await;
    let again = &chat.updates()[before..];
    let place = |is_it: &dyn Fn(&Value) -> bool| again.iter().position(is_it).unwrap();
    let replayed = place(&|update| update["sessionUpdate"] == "replay_complete");
    let told = [place(&|update| update["terminalId"] == "c"), place(&|update| update["terminalId"] == "dd")];
    let state = place(&|update| update["sessionUpdate"] == "state_update");
    assert!(replayed < told[0] && told[0] < state && told[1] < state);
    assert_eq!(again[state]["background"], json!([{ "type": "terminal", "terminalId": "c" }]));
    // The list is not a part of the conversation.
    let page = ask(chat.address, "POST", "/agents/fake/history", &json!({ "session": chat.session }).to_string()).await;
    assert!(!page.contains("npm run dev"));
    chat.end().await;
}

#[tokio::test]
async fn the_user_reads_and_stops_one_terminal() {
    let hosts = Hosts::new("background-stop", Protocol::PiRpc, "fake-pi.mjs");
    let folder = Folder::new("background-stop");
    let chat = Chat::open(&hosts, &folder).await;
    let good = hosts.add_terminal("good", &json!({ "output": "Ready" }));
    let bad = hosts.add_terminal("bad", &json!({ "output": "Ready", "refusal": "no line to the machine" }));
    chat.create(&good, "e", true);
    chat.create(&bad, "ff", true);
    until("both", || chat.listed() == ["e", "ff"]).await;

    assert_eq!(ask(chat.address, "GET", "/terminals/e/output", "").await, "Ready");
    let unknown = exchange(chat.address, "GET", "/terminals/none/output", "", "").await;
    assert!(unknown.starts_with("HTTP/1.1 404"));

    let refused = chat.stop(1, "ff").await;
    assert!(refused["error"]["message"].as_str().unwrap().contains("no line to the machine"));
    assert_eq!(chat.stop(2, "e").await["result"], json!({}));
    until("the end", || chat.listed() == ["ff"]).await;
    assert_eq!(chat.terminal("e")["exitStatus"], json!({ "exitCode": null }));
    for (request, terminal) in [(3, "e"), (4, "none")] {
        assert_eq!(chat.stop(request, terminal).await["error"]["code"], -32602);
    }
    chat.end().await;
}
