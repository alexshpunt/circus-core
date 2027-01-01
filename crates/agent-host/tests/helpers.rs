//! The chats that an agent starts for its own work.

mod common;

use std::{fs, path::Path, sync::Arc, time::Duration};

use agent_host::{
    agents::Protocol, extensions::Extensions, journal::Journal, schema::Schema, server::Host, summaries::SettingsFile,
};
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};

use common::{
    ask, empty_history, exchange,
    hosts::{Folder, Hosts, until},
    records, serve,
};

#[tokio::test]
async fn the_windows_hear_who_a_helper_works_for_and_who_talks_with_it() {
    let hosts = Hosts::new("relations", Protocol::PiRpc, "fake-pi.mjs");
    let folder = Folder::new("relations");
    let journal = Arc::new(Journal::create(&folder.0.join("journal")).unwrap());
    let settings = Arc::new(SettingsFile::open(&folder.0.join("settings.json")).unwrap());
    let schema = Arc::new(Schema::pinned());
    let agents = vec![hosts.agent()];
    let host = Arc::new(Host::new(agents, Extensions::default(), journal.clone(), schema, empty_history(), settings));
    let listens = host.clone();
    tokio::spawn(async move { listens.follow_helpers().await });
    let address = serve(host).await;
    let start = async |owner: &Value| {
        let wanted = json!({ "folder": folder.0, "agent": "fake", "owner": owner });
        serde_json::from_str::<Value>(&ask(address, "POST", "/helpers", &wanted.to_string()).await).unwrap()
    };
    let owner = start(&Value::Null).await;
    let helper = start(&owner["terminal"]).await;
    let other = start(&Value::Null).await;

    let news = || {
        let is_news = |record: &Value| record["message"]["method"] == "_circus/helpers_changed";
        records(&journal).iter().filter(|record| is_news(record)).count()
    };
    let follow = |parent: &Value, with_user: bool| {
        let data = json!({ "parent": parent, "followed": parent.is_string(), "with_user": with_user });
        hosts.tell(&json!({
            "method": "event", "params": { "terminal": helper["terminal"], "type": "follow", "data": data },
        }));
    };
    // Waits for the news and then for what the list says about the helper.
    let shown = async |count: usize, owner: Option<&Value>, with_user: bool| {
        until("the news", || news() == count).await;
        let listed: Vec<Value> = serde_json::from_str(&ask(address, "GET", "/helpers", "").await).unwrap();
        let found = listed.iter().find(|entry| entry["session"] == helper["session"]).unwrap();
        let owner = owner.map(|owner| json!({ "agent": "fake", "session": owner["session"] }));
        assert_eq!((&found["owner"], &found["with_user"]), (&json!(owner), &json!(with_user)));
    };
    shown(3, Some(&owner), false).await;

    follow(&owner["terminal"], true);
    shown(4, Some(&owner), true).await;
    let path = format!("/helpers/{}/give-back", helper["session"].as_str().unwrap());
    ask(address, "POST", &path, "").await;
    shown(5, Some(&owner), false).await;

    follow(&Value::Null, false);
    shown(6, None, false).await;
    follow(&other["terminal"], false);
    shown(7, Some(&other), false).await;
    // The same again is no news, and after a gap the core sends everything.
    follow(&other["terminal"], false);
    let known = |chat: &Value, parent: &Value, following: Value| {
        let address = &chat["terminal"];
        json!({ "address": address, "parent": parent, "following": following })
    };
    let terminals = [
        known(&owner, &Value::Null, Value::Null),
        known(&helper, &owner["terminal"], json!({ "with_user": true })),
        json!({ "address": "t99", "parent": "t98", "following": {} }),
    ];
    hosts.tell(&json!({ "method": "missed", "params": { "terminals": terminals } }));
    shown(8, Some(&owner), true).await;
    hosts.tell(&json!({ "method": "missed", "params": { "terminals": [known(&helper, &Value::Null, Value::Null)] } }));
    shown(9, None, false).await;

    // Another agent goes on with the chat of the owner.
    follow(&owner["terminal"], false);
    shown(10, Some(&owner), false).await;
    let params = json!({ "sessionId": owner["session"], "_meta": { "app.circus/goesOnIn": other["session"] } });
    let close = json!({ "jsonrpc": "2.0", "id": 1, "method": "session/close", "params": params });
    ask(address, "POST", "/agents/fake/messages", &close.to_string()).await;
    shown(11, Some(&other), false).await;
    ask(address, "POST", "/agents/fake/stop", "").await;
}

#[tokio::test]
async fn an_agent_renames_its_own_chat() {
    let hosts = Hosts::new("titles", Protocol::PiRpc, "fake-pi.mjs");
    let folder = Folder::new("titles");
    let journal = Arc::new(Journal::create(&folder.0.join("journal")).unwrap());
    let settings = Arc::new(SettingsFile::open(&folder.0.join("settings.json")).unwrap());
    let schema = Arc::new(Schema::pinned());
    let agents = vec![hosts.agent()];
    let host = Host::new(agents, Extensions::default(), journal.clone(), schema, empty_history(), settings);
    let address = serve(host).await;
    let post = async |path: &str, body: Value| ask(address, "POST", path, &body.to_string()).await;
    let start = async || {
        let answer = post("/helpers", json!({ "folder": folder.0, "agent": "fake" })).await;
        serde_json::from_str::<Value>(&answer).unwrap_or_else(|_| panic!("{answer}"))
    };
    let (chat, _other) = (start().await, start().await);

    let answer = post("/titles", json!({ "terminal": chat["terminal"], "title": " Fix the login " })).await;
    let renamed: Value = serde_json::from_str(&answer).unwrap_or_else(|_| panic!("{answer}"));
    assert_eq!(renamed, json!({ "agent": "fake", "session": chat["session"], "title": "Fix the login" }));

    // The windows hear it, and only about this chat.
    let told = || -> Vec<Value> {
        let records = records(&journal);
        let updates = records.iter().map(|record| &record["message"]["params"]);
        let titles = updates.filter(|params| params["update"]["sessionUpdate"] == "session_info_update");
        titles.map(|params| json!([params["sessionId"], params["update"]["title"]])).collect()
    };
    until("the title", || !told().is_empty()).await;
    assert_eq!(told(), [json!([chat["session"], "Fix the login"])]);

    // A message of this agent to another one has only the address of its terminal.
    let path = |terminal: &str| format!("/terminals/{}/chat", terminal.replace('/', "%2F"));
    let mut found = Value::Null;
    // The keeper stores the title just after the windows hear it.
    for _ in 0..100 {
        let answer = ask(address, "GET", &path(chat["terminal"].as_str().unwrap()), "").await;
        found = serde_json::from_str(&answer).unwrap_or_else(|_| panic!("{answer}"));
        if found["title"] == "Fix the login" {
            break;
        }
        sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(found, json!({ "agent": "fake", "session": chat["session"], "title": "Fix the login" }));
    let unknown = exchange(address, "GET", &path("none"), "", "").await;
    assert!(unknown.starts_with("HTTP/1.1 404"), "{unknown}");

    // The user copies the address of a chat for another agent.
    let path = |session: &str| format!("/sessions/{session}/terminal");
    let answer = ask(address, "GET", &path(chat["session"].as_str().unwrap()), "").await;
    assert_eq!(serde_json::from_str::<Value>(&answer).unwrap(), json!({ "terminal": chat["terminal"] }));
    let unknown = exchange(address, "GET", &path("none"), "", "").await;
    assert!(unknown.starts_with("HTTP/1.1 404"), "{unknown}");

    let before = records(&journal).len();
    for refused in
        [json!({ "terminal": "/no/terminal", "title": "A" }), json!({ "terminal": chat["terminal"], "title": " " })]
    {
        let answer = post("/titles", refused).await;
        assert!(serde_json::from_str::<Value>(&answer).is_err(), "{answer}");
    }
    assert_eq!(records(&journal).len(), before, "the agent hears nothing of a refused title");
    ask(address, "POST", "/agents/fake/stop", "").await;
}

/// Starts a helper with a title. Returns the answer and the titles of all helpers after it.
async fn start_with_title(
    name: &'static str,
    protocol: Protocol,
    script: &'static str,
    title: &str,
) -> (String, Value) {
    let hosts = Hosts::new(name, protocol, script);
    let folder = Folder::new(name);
    let journal = Arc::new(Journal::create(&folder.0.join("journal")).unwrap());
    let settings = Arc::new(SettingsFile::open(&folder.0.join("settings.json")).unwrap());
    let schema = Arc::new(Schema::pinned());
    let host = Host::new(vec![hosts.agent()], Extensions::default(), journal, schema, empty_history(), settings);
    let address = serve(host).await;
    let wanted = json!({ "folder": folder.0, "agent": "fake", "title": title });
    let answer = ask(address, "POST", "/helpers", &wanted.to_string()).await;
    let titles = async || {
        let listed: Vec<Value> = serde_json::from_str(&ask(address, "GET", "/helpers", "").await).unwrap();
        listed.into_iter().map(|mut helper| helper["title"].take()).collect::<Value>()
    };
    // The keeper stores the title just after the agent took it.
    let end = Instant::now() + Duration::from_secs(5);
    let mut found = titles().await;
    while found == json!([null]) && !answer.contains("untitled_because") && Instant::now() < end {
        sleep(Duration::from_millis(50)).await;
        found = titles().await;
    }
    ask(address, "POST", "/agents/fake/stop", "").await;
    (answer, found)
}

#[tokio::test]
async fn a_helper_has_the_title_of_its_owner_before_its_task() {
    let (answer, titles) = start_with_title("named", Protocol::PiRpc, "fake-pi.mjs", " Paint the shop ").await;
    assert_eq!(titles, json!(["Paint the shop"]), "{answer}");
    let helper: Value = serde_json::from_str(&answer).unwrap();
    assert!(helper.get("untitled_because").is_none(), "{answer}");
}

#[tokio::test]
async fn a_helper_that_takes_no_title_works_without_one() {
    let (answer, titles) = start_with_title("unnamed", Protocol::AcpV1, "fake-opencode.mjs", "Paint the shop").await;
    let helper: Value = serde_json::from_str(&answer).unwrap_or_else(|_| panic!("{answer}"));
    assert!(helper["terminal"].is_string() && helper["untitled_because"].is_string(), "{answer}");
    assert_eq!(titles, json!([null]));
}

#[tokio::test]
async fn an_empty_title_starts_no_helper() {
    let (answer, titles) = start_with_title("empty-title", Protocol::PiRpc, "fake-pi.mjs", " ").await;
    assert_eq!((answer.as_str(), titles), ("The title is empty", json!([])));
}

#[tokio::test]
async fn a_chat_is_done_until_the_next_message_of_the_user() {
    let hosts = Hosts::new("done", Protocol::PiRpc, "fake-pi.mjs");
    let folder = Folder::new("done");
    let journal = Arc::new(Journal::create(&folder.0.join("journal")).unwrap());
    let settings = Arc::new(SettingsFile::open(&folder.0.join("settings.json")).unwrap());
    let schema = Arc::new(Schema::pinned());
    let agents = vec![hosts.agent()];
    let host = Host::new(agents, Extensions::default(), journal.clone(), schema, empty_history(), settings);
    let address = serve(host).await;
    let post = async |path: &str, body: Value| ask(address, "POST", path, &body.to_string()).await;
    let list = async || serde_json::from_str::<Vec<Value>>(&ask(address, "GET", "/chats/done", "").await).unwrap();
    let news = || {
        let is_news = |record: &&Value| record["message"]["method"] == "_circus/done_changed";
        records(&journal).iter().filter(is_news).count()
    };
    let start = async || {
        let answer = post("/helpers", json!({ "folder": folder.0, "agent": "fake" })).await;
        serde_json::from_str::<Value>(&answer).unwrap_or_else(|_| panic!("{answer}"))
    };
    let (chat, other) = (start().await, start().await);
    let mark = async |chat: &Value| post("/chats/done", json!({ "terminal": chat["terminal"] })).await;
    assert!(list().await.is_empty());

    let answer: Value = serde_json::from_str(&mark(&chat).await).unwrap();
    assert_eq!(answer, json!({ "agent": "fake", "session": chat["session"] }));
    let first = list().await;
    assert_eq!(first.iter().map(|done| &done["session"]).collect::<Vec<_>>(), [&chat["session"]]);
    assert_eq!(news(), 1);

    // The end of another task looks new to a window that showed the first one.
    sleep(Duration::from_millis(5)).await;
    mark(&chat).await;
    assert_ne!(list().await[0]["time"], first[0]["time"]);

    mark(&other).await;
    let say = |chat: &Value| {
        let prompt = [json!({ "type": "text", "text": "Go on" })];
        let params = json!({ "sessionId": chat["session"], "prompt": prompt });
        json!({ "jsonrpc": "2.0", "id": "next", "method": "session/prompt", "params": params })
    };
    post("/agents/fake/messages", say(&chat)).await;
    until("the news", || news() == 4).await;
    let left = list().await;
    assert_eq!(left.iter().map(|done| &done["session"]).collect::<Vec<_>>(), [&other["session"]]);

    let refused = post("/chats/done", json!({ "terminal": "" })).await;
    assert!(refused.contains("not in a chat"), "{refused}");
    ask(address, "POST", "/agents/fake/stop", "").await;
}

#[tokio::test]
async fn an_agent_renames_its_chat_before_the_new_host_opened_it() {
    let hosts = Hosts::new("titles-restart", Protocol::PiRpc, "fake-pi.mjs");
    let folder = Folder::new("titles-restart");
    let journal = Arc::new(Journal::create(&folder.0.join("journal")).unwrap());
    let settings = Arc::new(SettingsFile::open(&folder.0.join("settings.json")).unwrap());
    let schema = Arc::new(Schema::pinned());
    let new_host = || {
        let (journal, settings) = (journal.clone(), settings.clone());
        let extensions = Extensions::default();
        Arc::new(Host::new(vec![hosts.agent()], extensions, journal, schema.clone(), empty_history(), settings))
    };
    let host = new_host();
    let wanted = json!({ "folder": folder.0, "agent": "fake" });
    let answer = ask(serve(host.clone()).await, "POST", "/helpers", &wanted.to_string()).await;
    let chat: Value = serde_json::from_str(&answer).unwrap_or_else(|_| panic!("{answer}"));
    host.leave_all().await;

    let address = serve(new_host()).await;
    let wanted = json!({ "terminal": chat["terminal"], "title": "Fix the login" });
    let answer = ask(address, "POST", "/titles", &wanted.to_string()).await;
    let renamed: Value = serde_json::from_str(&answer).unwrap_or_else(|_| panic!("{answer}"));
    assert_eq!(renamed["session"], chat["session"]);
    ask(address, "POST", "/agents/fake/stop", "").await;
}

#[tokio::test]
async fn an_agent_starts_a_helper_and_forks_itself() {
    let hosts = Hosts::new("helpers", Protocol::PiRpc, "fake-pi.mjs");
    let folder = Folder::new("helpers");
    let journal = Arc::new(Journal::create(&folder.0.join("journal")).unwrap());
    let settings = Arc::new(SettingsFile::open(&folder.0.join("settings.json")).unwrap());
    let schema = Arc::new(Schema::pinned());
    let agents = vec![hosts.agent()];
    let host = Host::new(agents, Extensions::default(), journal.clone(), schema, empty_history(), settings.clone());
    let address = serve(host).await;
    let start = async |wanted: Value| ask(address, "POST", "/helpers", &wanted.to_string()).await;
    let started = |answer: &str| serde_json::from_str::<Value>(answer).unwrap_or_else(|_| panic!("{answer}"));

    let refusal = start(json!({ "folder": folder.0, "owner": "/no/terminal" })).await;
    assert_eq!(refusal, "Name the agent: you are not in a chat of Circus");

    let owner = started(&start(json!({ "folder": folder.0, "agent": "fake" })).await);
    let terminal = owner["terminal"].as_str().unwrap();
    assert!(Path::new(terminal).exists(), "{owner}");

    // What the user chose for each new session. The agent refuses the follow-up mode, and the helper starts.
    let usual =
        json!({ "auto_compaction": false, "follow_up_mode": "one-at-a-time", "steering_mode": "one-at-a-time" });
    let chosen = json!({ "agent_options": { "fake": usual, "other": { "auto_compaction": true } } });
    settings.set(serde_json::from_value(chosen).unwrap()).unwrap();
    let wanted = json!({ "folder": folder.0, "owner": terminal, "model": "large", "options": { "effort": "low" } });
    let helper = started(&start(wanted).await);
    assert_eq!(helper["agent"], "fake", "the agent of the owner");
    assert_ne!(helper["terminal"], owner["terminal"]);
    let set = |record: &Value| {
        let message = &record["message"];
        (message["method"] == "session/set_config_option").then(|| message["params"]["value"].clone())
    };
    let values = || records(&journal).iter().filter_map(set).collect::<Value>();
    let expected = json!(["fake/large", false, "one-at-a-time", "one-at-a-time", "low"]);
    assert_eq!(values(), expected, "the model comes first, and the wishes of the owner come last");

    let other = Folder::new("helpers-other");
    let forked = started(&start(json!({ "folder": other.0, "owner": terminal, "fork": true })).await);
    assert_eq!(forked["session"], format!("{}-fork", owner["session"].as_str().unwrap()));
    assert_eq!(values(), expected, "a fork keeps the values of its owner");

    let broken = Folder::new("helpers-broken");
    fs::write(broken.0.join("crashes-in-fork"), "").unwrap();
    let refusal = start(json!({ "folder": broken.0, "owner": terminal, "fork": true })).await;
    // The message holds the error of Pi as JSON.
    assert!(refusal.contains(r": 3\nError: This extension ctx is stale\n    at tick (timer.ts:7:3)"), "{refusal}");

    // The windows learn about each helper, and which chat it belongs to.
    let news = |record: &Value| record["message"]["method"] == "_circus/helpers_changed";
    assert_eq!(records(&journal).iter().filter(|record| news(record)).count(), 3);
    let listed = started(&ask(address, "GET", "/helpers", "").await);
    let owner_of = |chat: &Value| {
        let mut entries = listed.as_array().unwrap().iter();
        let entry = entries.find(|entry| entry["session"] == chat["session"]).unwrap_or_else(|| panic!("{listed}"));
        assert_eq!(entry["agent"], "fake");
        (entry["owner"].clone(), entry["folder"].clone())
    };
    let expected = json!({ "agent": "fake", "session": owner["session"] });
    let (here, there) = (json!(folder.0), json!(other.0));
    let relations = [(Value::Null, here.clone()), (expected.clone(), here), (expected, there)];
    assert_eq!([&owner, &helper, &forked].map(owner_of), relations);

    // A helper that ended is in no list.
    let close = json!({ "id": 1, "method": "session/close", "params": { "sessionId": helper["session"] } });
    ask(address, "POST", "/agents/fake/messages", &close.to_string()).await;
    let end = Instant::now() + Duration::from_secs(10);
    while ask(address, "GET", "/helpers", "").await.contains(&format!("\"{}\"", helper["session"].as_str().unwrap())) {
        assert!(Instant::now() < end, "the helper is still in the list");
        sleep(Duration::from_millis(50)).await;
    }

    let refusal = start(json!({ "folder": folder.0, "agent": "fake", "model": "tiny" })).await;
    assert_eq!(refusal, "There is no model tiny. Choose one of: fake/small, fake/large");
    let problems: Vec<_> = records(&journal).into_iter().filter(|record| record["problems"].is_array()).collect();
    assert!(problems.is_empty(), "{problems:#?}");
    ask(address, "POST", "/agents/fake/stop", "").await;
}
