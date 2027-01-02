//! What the agents find in the history of all chats, through the requests of `circus history`.

mod common;

use std::{net::SocketAddr, sync::Arc};

use agent_host::{
    agents::Protocol,
    clowns::{CLOWNS, Clowns},
    extensions::Extensions,
    history::{About, Conversation, Item, Store},
    journal::Journal,
    list::{List, Reads},
    routines::ROUTINES,
    schema::Schema,
    server::{self, Host},
    summaries::{Settings, SettingsFile},
    work::Work,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use common::{ask, hosts::Hosts};

const BUSY: &str = "Error: address already in use 127.0.0.1:5432";

fn message(kind: &str, id: &str, text: &str, time: &str) -> Item {
    let update = json!({ "sessionUpdate": kind, "messageId": id, "content": [{ "type": "text", "text": text }] });
    Item::new(format!("messageId/{id}"), &update, Some(time))
}

fn call(id: &str, command: &str, status: &str, output: &str, time: &str) -> Item {
    let update = json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": id,
        "title": format!("Ran {command}"),
        "status": status,
        "rawInput": { "command": command },
        "content": [{ "type": "content", "content": { "type": "text", "text": output } }],
    });
    Item::new(format!("toolCallId/{id}"), &update, Some(time))
}

/// A core with an agent in the project `shop`. Other chats are in `shop`, in `garden` and in the private `diary`, and none
/// of their agents runs.
struct Core {
    hosts: Hosts,
    settings: Arc<SettingsFile>,
    store: Arc<Store>,
    list: Arc<List>,
    address: SocketAddr,
    own: String,
    terminal: String,
}

impl Core {
    async fn start(name: &'static str) -> Self {
        let hosts = Hosts::new(name, Protocol::PiRpc, "fake-pi.mjs");
        let folder = hosts.folder().join("host");
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let settings = Arc::new(SettingsFile::open(&folder.join("settings.json")).unwrap());
        let store = Arc::new(Store::open(&folder.join("history.sqlite")).unwrap());
        let list = Arc::new(List::new(folder.join("list.sqlite")));
        let address = serve(&hosts, &settings, &store, &list).await;
        let wanted = json!({ "folder": folder, "agent": "fake" }).to_string();
        let chat: Value = serde_json::from_str(&ask(address, "POST", "/helpers", &wanted).await).unwrap();
        let text = |name: &str| chat[name].as_str().unwrap().to_owned();
        let core = Self { hosts, settings, store, list, address, own: text("session"), terminal: text("terminal") };
        core.fill();
        core
    }

    fn fill(&self) {
        for (project, is_private) in [("shop", false), ("garden", false), ("diary", true)] {
            let fields = json!({ "name": project, "private": is_private });
            self.change(&json!({ "op": "add", "id": project, "kind": "project", "fields": fields }));
        }
        self.add_chat(&self.own, "shop", "Checkout tests");
        self.add_chat("payments", "shop", "Payment tests");
        self.add_chat("roses", "garden", "Roses");
        self.add_chat("secrets", "diary", "Secrets");
        self.save(
            &self.own,
            &[
                message("user_message", "u1", "Run the checkout tests", "2026-12-20T10:00:00.000Z"),
                call("c1", "npm test", "failed", BUSY, "2026-12-20T10:00:01.000Z"),
                call("c2", "docker stop old", "completed", "port 5432 is free", "2026-12-20T10:00:02.000Z"),
                compaction("k1", "The database starts now", "2026-12-20T10:00:03.000Z"),
                message("agent_message", "a1", "The tests pass", "2026-12-20T10:00:04.000Z"),
            ],
        );
        self.save("payments", &[call("p1", "npm test", "failed", BUSY, "2026-12-12T10:00:00.000Z")]);
        self.save("roses", &[message("agent_message", "r1", "The pump uses port 5432", "2026-12-14T10:00:00.000Z")]);
        self.save("secrets", &[message("user_message", "s1", "My code is 5432", "2026-12-15T10:00:00.000Z")]);
    }

    fn save(&self, session: &str, items: &[Item]) {
        self.store.save(Conversation { agent: "fake", session }, items).unwrap();
    }

    fn keep_prompt(&self, session: &str, rules: &str, time: &str) {
        let parts = json!([
            { "kind": "prompt", "name": "rules", "text": rules },
            { "kind": "tools", "name": "bash", "text": "Runs a command" },
        ]);
        let prompt =
            serde_json::from_value(json!({ "parts": parts, "missing": [{ "kind": "skills", "name": "Skills" }] }))
                .unwrap();
        self.store.keep_prompt(Conversation { agent: "fake", session }, &prompt, &[time.parse().unwrap()]).unwrap();
    }

    fn change(&self, change: &Value) {
        let operation = json!({ "id": uuid::Uuid::now_v7().to_string(), "name": "test", "changes": [change] });
        self.list.change(serde_json::from_value(operation).unwrap()).unwrap();
    }

    fn add_chat(&self, session: &str, project: &str, name: &str) {
        let identity = json!(["", "fake", session]).to_string();
        let fields = json!({ "name": name });
        self.change(&json!({
            "op": "add", "id": format!("row-{session}"), "kind": "chat", "parent": project, "identity": identity,
            "fields": fields,
        }));
    }

    async fn post(&self, path: &str, mut request: Value) -> Result<Value, String> {
        request["terminal"] = json!(self.terminal);
        let answer = ask(self.address, "POST", path, &request.to_string()).await;
        serde_json::from_str(&answer).map_err(|_| answer)
    }

    async fn search(&self, words: &[&str], filters: Value) -> Value {
        let mut request = filters;
        request["words"] = json!(words);
        self.post("/history/search", request).await.unwrap()
    }

    /// The found steps without the start of their IDs. The own chat is `own`.
    async fn find(&self, words: &[&str], filters: Value) -> Vec<String> {
        let found = self.search(words, filters).await;
        let ids = found["hits"].as_array().unwrap().iter().map(|hit| hit["id"].as_str().unwrap());
        ids.map(|id| id.replace("fake/", "").replace(&self.own, "own")).collect()
    }

    fn let_read(&self, agents_read: Reads) {
        self.settings.set(Settings { agents_read, ..self.settings.get() }).unwrap();
    }

    async fn stop(&self) {
        ask(self.address, "POST", "/agents/fake/stop", "").await;
    }
}

fn compaction(id: &str, summary: &str, time: &str) -> Item {
    let update = json!({
        "sessionUpdate": "compaction_update", "compactionId": id, "status": "completed",
        "summary": [{ "type": "text", "text": summary }],
    });
    Item::new(format!("compactionId/{id}"), &update, Some(time))
}

async fn serve(hosts: &Hosts, settings: &Arc<SettingsFile>, store: &Arc<Store>, list: &Arc<List>) -> SocketAddr {
    let journal = Arc::new(Journal::create(&hosts.folder().join("host/journal")).unwrap());
    let schema = Arc::new(Schema::pinned());
    let work = Work::new(hosts.folder().join("host/work.sqlite"), &[CLOWNS, ROUTINES], journal.clone());
    let clowns = Arc::new(Clowns::new(Arc::new(work), hosts.folder().join("host/clowns")));
    let host = Host::new(vec![hosts.agent()], Extensions::default(), journal, schema, store.clone(), settings.clone());
    let host = Arc::new(host);
    let router = server::router(host.clone()).merge(server::history::router(server::history::Shared {
        host,
        list: list.clone(),
        clowns,
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, server::service(router)).await });
    address
}

#[tokio::test]
async fn an_agent_finds_steps_of_all_usual_chats_and_of_its_own_from_before_a_compaction() {
    let core = Core::start("agent-search").await;
    assert_eq!(core.find(&["5432"], json!({})).await, ["own/c2", "own/c1", "roses/r1", "payments/p1"]);
    assert_eq!(core.find(&["address", "5432"], json!({})).await, ["own/c1", "payments/p1"]);

    let found = core.search(&["address"], json!({ "limit": 1 })).await;
    assert_eq!((&found["count"], &found["chats"]), (&json!(2), &json!(2)), "the numbers count what is left out");
    let hit = &found["hits"][0];
    assert_eq!(hit["chat"]["name"], "Checkout tests");
    assert_eq!(hit["chat"]["project"], "shop");
    assert_eq!((&hit["title"], &hit["failed"]), (&json!("Ran npm test"), &json!(true)));
    assert_eq!(hit["time"], "2026-12-20T10:00:01.000Z");
    assert!(hit["quote"].as_str().unwrap().contains(BUSY));

    let filters = [
        (json!({ "own": true }), vec!["own/c2", "own/c1"]),
        (json!({ "failed": true }), vec!["own/c1", "payments/p1"]),
        (json!({ "messages": true }), vec!["roses/r1"]),
        (json!({ "project": "Gard" }), vec!["roses/r1"]),
        (json!({ "chat": "payment" }), vec!["payments/p1"]),
        (json!({ "chat": "fake/roses" }), vec!["roses/r1"]),
        (json!({ "since": "2026-12-13T00:00:00Z", "until": "2026-12-20T10:00:02Z" }), vec!["own/c1", "roses/r1"]),
        (json!({ "agent": "fake", "limit": 1 }), vec!["own/c2"]),
    ];
    for (filter, expected) in filters {
        assert_eq!(core.find(&["5432"], filter.clone()).await, expected, "{filter}");
    }
    core.post("/history/search", json!({ "words": ["5432"], "agent": "nobody" })).await.unwrap_err();
    core.post("/history/search", json!({ "words": [" "] })).await.unwrap_err();
    core.stop().await;
}

#[tokio::test]
async fn an_agent_does_not_find_its_searches_but_the_output_of_a_terminal() {
    let core = Core::start("agent-terminal").await;
    let time = "2026-12-21T10:00:00.000Z";
    let mut in_terminal = call("t1", "docker ps", "completed", "", time);
    in_terminal.update["content"] = json!([{ "type": "terminal", "terminalId": "x1" }]);
    let output = json!({
        "sessionUpdate": "terminal_update", "terminalId": "x1", "output": { "data": "cG9ydCA1NDMy" }, // port 5432
    });
    let search = call("h1", "circus history search 5432", "in_progress", "", time);
    core.save(&core.own, &[in_terminal, Item::new("terminalId/x1".to_owned(), &output, Some(time)), search]);
    assert_eq!(core.find(&["port", "5432"], json!({ "own": true })).await, ["own/t1", "own/c2"]);
    let shown = core.post("/history/show", json!({ "id": format!("fake/{}/t1", core.own) })).await.unwrap();
    assert!(shown["step"]["text"].as_str().unwrap().ends_with("port 5432"));
    core.stop().await;
}

#[tokio::test]
async fn an_id_with_a_pipe_is_safe_in_a_shell() {
    let core = Core::start("agent-pipe").await;
    core.save(&core.own, &[call("call_1|fc_1/2", "lsof", "completed", "lamp", "2026-12-21T10:00:00.000Z")]);
    assert_eq!(core.find(&["lamp"], json!({})).await, ["own/call_1%7Cfc_1/2"]);
    let id = format!("fake/{}/call_1%7Cfc_1/2", core.own);
    let shown = core.post("/history/show", json!({ "id": id })).await.unwrap();
    assert_eq!(shown["step"]["id"], id);
    core.stop().await;
}

#[tokio::test]
async fn a_search_tells_of_chats_without_a_known_project() {
    let core = Core::start("agent-unknown").await;
    let notes = |found: Value| found["notes"].as_array().unwrap().len();
    let before = notes(core.search(&["lamp"], json!({})).await);
    core.save("lost", &[message("user_message", "l1", "A lamp", "2026-12-21T10:00:00.000Z")]);
    let found = core.search(&["lamp"], json!({})).await;
    assert_eq!(found["count"], 0);
    assert_eq!(notes(found), before + 1);
    core.stop().await;
}

#[tokio::test]
async fn closed_and_deleted_chats_stay_in_the_history_also_after_a_restart() {
    let core = Core::start("agent-gone").await;
    core.change(&json!({ "op": "remove", "id": "row-payments" }));
    let about = About { title: Some("Rose helper".to_owned()), ..About::default() };
    core.store.close(Conversation { agent: "fake", session: "roses" }, &about).unwrap();
    core.stop().await;

    let folder = core.hosts.folder().join("host");
    let store = Arc::new(Store::open(&folder.join("history.sqlite")).unwrap());
    let list = Arc::new(List::new(folder.join("list.sqlite")));
    let address = serve(&core.hosts, &core.settings, &store, &list).await;
    // The terminal of the agent is gone with it, so this caller counts as an agent of another project.
    let found = ask(address, "POST", "/history/search", &json!({ "words": ["5432"] }).to_string()).await;
    let found: Value = serde_json::from_str(&found).unwrap();
    let chats: Vec<_> = found["hits"].as_array().unwrap().iter().map(|hit| &hit["chat"]).collect();
    assert_eq!(chats.len(), 4);
    assert_eq!((&chats[2]["session"], &chats[2]["gone"]), (&json!("roses"), &json!("closed")));
    assert_eq!((&chats[3]["session"], &chats[3]["gone"]), (&json!("payments"), &json!("deleted")));
}

/// It came out of the private project, so its row stands above the projects.
#[tokio::test]
async fn a_private_clown_and_what_is_under_it_stay_closed_to_other_agents() {
    let core = Core::start("private-clown").await;
    core.let_read(Reads::All);
    let step = |session: &str, id: &str| json!({ "id": format!("fake/{session}/{id}") });
    core.add_chat("aide", "row-secrets", "Aide");
    core.save("aide", &[message("user_message", "h1", "My code is 5432", "2026-12-16T10:00:00.000Z")]);
    // The same files as those of the server, which made none.
    let folder = core.hosts.folder().join("host");
    let journal = Arc::new(Journal::create(&folder.join("clown-journal")).unwrap());
    let work = Work::new(folder.join("work.sqlite"), &[CLOWNS, ROUTINES], journal);
    let clowns = Clowns::new(Arc::new(work), folder.join("clowns"));
    for (name, session, private) in [("Coco", "secrets", true), ("Bob", "roses", false)] {
        let wanted = json!({ "name": name, "agent": "fake", "session": session, "private": private });
        clowns.create(serde_json::from_value(wanted).unwrap()).unwrap();
    }
    for row in ["row-secrets", "row-roses"] {
        core.change(&json!({ "op": "move", "id": row, "parent": null }));
    }
    core.post("/history/show", step("roses", "r1")).await.unwrap();
    core.post("/history/show", step("secrets", "s1")).await.unwrap_err();
    core.post("/history/show", step("aide", "h1")).await.unwrap_err();

    // A bound clown counts as in its project, though its row stands above the projects.
    for (session, project) in [("vault", "diary"), ("till", "shop")] {
        core.add_chat(session, "garden", session);
        core.save(session, &[message("user_message", "m1", "5432", "2026-12-16T10:00:00.000Z")]);
        core.change(&json!({ "op": "move", "id": format!("row-{session}"), "parent": null }));
        let wanted =
            json!({ "name": session, "agent": "fake", "session": session, "project": project, "works_in": "/w" });
        clowns.create(serde_json::from_value(wanted).unwrap()).unwrap();
    }
    core.post("/history/show", step("vault", "m1")).await.unwrap_err();
    core.let_read(Reads::Project);
    core.post("/history/show", step("till", "m1")).await.unwrap();
}

#[tokio::test]
async fn the_user_limits_what_agents_read_and_a_private_project_stays_closed() {
    let core = Core::start("agent-limits").await;
    let step = |session: &str, id: &str| json!({ "id": format!("fake/{session}/{id}") });
    let limits = [
        (Reads::All, vec!["own/c2", "own/c1", "roses/r1", "payments/p1"]),
        (Reads::Project, vec!["own/c2", "own/c1", "payments/p1"]),
        (Reads::Own, vec!["own/c2", "own/c1"]),
    ];
    for (reads, expected) in limits {
        core.let_read(reads);
        assert_eq!(core.find(&["5432"], json!({})).await, expected, "{reads:?}");
        let can_show = core.post("/history/show", step("roses", "r1")).await.is_ok();
        assert_eq!(can_show, reads == Reads::All, "{reads:?}");
        core.post("/history/show", step("secrets", "s1")).await.unwrap_err();
    }

    core.let_read(Reads::All);
    let closed = core.post("/history/show", step("secrets", "s1")).await.unwrap_err();
    let missing = core.post("/history/show", step("secrets", "s2")).await.unwrap_err();
    assert_eq!(closed.replace("s1", "s2"), missing, "the answer does not tell that the step is there");
    let without = core.search(&["nothing has this"], json!({})).await;
    let with = core.search(&["My code"], json!({})).await;
    assert_eq!(with, without, "the answer does not tell that a private chat has the words");
    core.post("/history/search", json!({ "words": ["code"], "chat": "Secrets" })).await.unwrap_err();

    core.change(&json!({ "op": "move", "id": format!("row-{}", core.own), "parent": "diary" }));
    let found = core.find(&["5432"], json!({})).await;
    assert_eq!(found, ["own/c2", "own/c1", "secrets/s1", "roses/r1", "payments/p1"], "inside, the project is open");
    core.stop().await;
}

#[tokio::test]
async fn a_step_comes_with_the_steps_around_it_and_a_long_one_in_parts() {
    let core = Core::start("agent-show").await;
    let long: String = (0..5000).map(|number| format!("{number} ")).collect();
    core.save(&core.own, &[call("c3", "seq", "completed", &long, "2026-12-20T10:00:05.000Z")]);
    let id = |step: &str| format!("fake/{}/{step}", core.own);
    let ids = |steps: &Value| -> Vec<String> {
        steps.as_array().unwrap().iter().map(|step| step["id"].as_str().unwrap().to_owned()).collect()
    };

    let shown = core.post("/history/show", json!({ "id": id("c2"), "around": 2 })).await.unwrap();
    assert_eq!(ids(&shown["before"]), [id("u1"), id("c1")]);
    assert_eq!(ids(&shown["after"]), [id("k1"), id("a1")]);
    assert_eq!(shown["after"][0]["text"], "The database starts now");
    assert_eq!(shown["step"]["text"], "command: docker stop old\n\nport 5432 is free");

    let mut whole = String::new();
    let mut part = 1;
    loop {
        let shown = core.post("/history/show", json!({ "id": id("c3"), "part": part })).await.unwrap();
        whole.push_str(shown["step"]["text"].as_str().unwrap());
        if shown["parts"] == part {
            break;
        }
        part += 1;
    }
    assert!(part > 1);
    assert_eq!(whole, format!("command: seq\n\n{long}"));
    core.post("/history/show", json!({ "id": id("c3"), "part": part + 1 })).await.unwrap_err();
    core.post("/history/show", json!({ "id": "c3" })).await.unwrap_err();
    core.stop().await;
}

#[tokio::test]
async fn a_fork_shows_the_steps_that_only_its_source_has() {
    let core = Core::start("agent-fork").await;
    let source = Conversation { agent: "fake", session: &core.own };
    let last = core.store.last_shared(source, None, false).unwrap().unwrap();
    core.save(&core.own, &[message("user_message", "u2", "Only in the source", "2026-12-20T11:00:00.000Z")]);
    core.store.link(Conversation { agent: "fake", session: "fork" }, &last).unwrap();
    core.add_chat("fork", "shop", "Fork");
    // The source has the shared steps, so the search does not show them twice.
    assert_eq!(core.find(&["port 5432 is free"], json!({})).await, ["own/c2"]);

    core.save("fork", &[message("user_message", "f1", "Only in the fork", "2026-12-20T12:00:00.000Z")]);
    let ids = |steps: &Value| -> Vec<String> {
        steps.as_array().unwrap().iter().map(|step| step["id"].as_str().unwrap().to_owned()).collect()
    };
    let shown = core.post("/history/show", json!({ "id": "fake/fork/a1", "around": 2 })).await.unwrap();
    assert_eq!(ids(&shown["before"]), ["fake/fork/c2", "fake/fork/k1"]);
    assert_eq!(ids(&shown["after"]), ["fake/fork/f1"]);
    let shown = core.post("/history/show", json!({ "id": "fake/fork/f1", "around": 1 })).await.unwrap();
    assert_eq!(ids(&shown["before"]), ["fake/fork/a1"]);
    core.post("/history/show", json!({ "id": "fake/fork/u2" })).await.unwrap_err();
    core.stop().await;
}

#[tokio::test]
async fn an_agent_reads_the_system_prompt_of_a_moment_and_what_changed() {
    let core = Core::start("agent-prompt").await;
    core.keep_prompt(&core.own, "Be kind\nzebra", "2026-12-20T10:00:00.500Z");
    core.keep_prompt(&core.own, "Be short\nzebra", "2026-12-20T10:00:02.500Z");
    let show = async |request: Value| core.post("/history/prompt", request).await;

    let newest = show(json!({})).await.unwrap();
    assert_eq!(newest["parts"][0], json!({ "kind": "prompt", "name": "rules", "characters": 14 }));
    assert_eq!(newest["missing"], json!(["Skills"]));
    assert_eq!(newest["versions"][0]["changed"], json!([]), "the first version is no change");
    assert_eq!(newest["versions"][1]["changed"], json!([{ "kind": "prompt", "name": "rules" }]));

    let step = |id: &str| json!({ "step": format!("fake/{}/{id}", core.own) });
    let moments = [
        (json!("start"), "Be kind\nzebra"),
        (json!({ "time": "2026-12-20T10:00:02Z" }), "Be kind\nzebra"),
        (step("c2"), "Be kind\nzebra"),
        (step("k1"), "Be short\nzebra"),
    ];
    for (at, expected) in moments {
        let shown = show(json!({ "at": at, "part": "rules" })).await.unwrap();
        assert_eq!(shown["part"]["text"], expected, "{at}");
    }
    let changes = show(json!({ "since": "start", "part": "rules" })).await.unwrap();
    let diff = changes["part"]["text"].as_str().unwrap();
    assert!(diff.contains("-Be kind\n+Be short\n zebra"), "{diff}");
    show(json!({ "at": { "time": "2026-12-20T09:00:00Z" } })).await.unwrap_err();
    show(json!({ "part": "nothing" })).await.unwrap_err();

    assert!(core.find(&["zebra"], json!({})).await.is_empty(), "the search leaves the prompts out");

    let path = format!("/agents/fake/prompts?session={}", core.own);
    let listed: Value = serde_json::from_str(&ask(core.address, "GET", &path, "").await).unwrap();
    assert_eq!(listed["versions"], newest["versions"]);
    let since = listed["versions"][1]["since"].as_str().unwrap();
    let path = format!("/agents/fake/prompts/changes?session={}&since={since}", core.own);
    let changed: Value = serde_json::from_str(&ask(core.address, "GET", &path, "").await).unwrap();
    let rules = json!({ "kind": "prompt", "name": "rules", "before": "Be kind\nzebra", "after": "Be short\nzebra" });
    assert_eq!(changed, json!([rules]));
    core.stop().await;
}

#[tokio::test]
async fn the_system_prompt_of_a_chat_is_open_like_its_messages() {
    let core = Core::start("agent-prompt-limits").await;
    for session in [core.own.as_str(), "payments", "roses", "secrets"] {
        core.keep_prompt(session, "Be kind", "2026-12-20T10:00:00Z");
    }
    let limits = [
        (Reads::All, vec!["own", "payments", "roses"]),
        (Reads::Project, vec!["own", "payments"]),
        (Reads::Own, vec!["own"]),
    ];
    for (reads, expected) in limits {
        core.let_read(reads);
        let mut open = Vec::new();
        for (name, session) in
            [("own", core.own.as_str()), ("payments", "payments"), ("roses", "roses"), ("secrets", "secrets")]
        {
            // All of them have the same version, and only the chat decides.
            if core.post("/history/prompt", json!({ "chat": format!("fake/{session}") })).await.is_ok() {
                open.push(name);
            }
        }
        assert_eq!(open, expected, "{reads:?}");
    }
    core.stop().await;
}
