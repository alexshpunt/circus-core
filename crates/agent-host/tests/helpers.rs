//! The chats that an agent starts for its own work.
#![cfg(unix)]

mod common;

use std::{path::Path, sync::Arc, time::Duration};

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
async fn a_helper_starts_by_a_profile_of_the_user() {
    let hosts = Hosts::new("profiles", Protocol::PiRpc, "fake-pi.mjs");
    let folder = Folder::new("profiles");
    let journal = Arc::new(Journal::create(&folder.0.join("journal")).unwrap());
    let settings = Arc::new(SettingsFile::open(&folder.0.join("settings.json")).unwrap());
    let schema = Arc::new(Schema::pinned());
    let agents = vec![hosts.agent()];
    let host = Host::new(agents, Extensions::default(), journal.clone(), schema, empty_history(), settings);
    let address = serve(host).await;
    let start = async |wanted: Value| {
        let mut all = json!({ "folder": folder.0 });
        all.as_object_mut().unwrap().extend(wanted.as_object().unwrap().clone());
        ask(address, "POST", "/helpers", &all.to_string()).await
    };
    let started = |answer: &str| serde_json::from_str::<Value>(answer).unwrap_or_else(|_| panic!("{answer}"));
    let set = |record: &Value| {
        let message = &record["message"];
        (message["method"] == "session/set_config_option").then(|| message["params"]["value"].clone())
    };
    let values = || records(&journal).iter().filter_map(set).collect::<Vec<_>>();

    let refusal = start(json!({ "profile": "Coder" })).await;
    assert_eq!(refusal, "There is no profile Coder. Your user has none");

    let coder = json!({
        "name": "Coder", "description": "Writes code", "agent": "fake", "model": "fake/large", "effort": "low",
        "instructions": "Write tests first.",
    });
    let scout = json!({
        "name": "Scout", "description": "", "agent": "missing", "model": "tiny",
        "fallback": { "agent": "fake", "model": "fake/small" },
    });
    let mut chosen = json!({ "profiles": [coder, scout] });
    ask(address, "PUT", "/settings", &chosen.to_string()).await;
    assert_eq!(started(&ask(address, "GET", "/profiles", "").await), chosen["profiles"]);

    let helper = started(&start(json!({ "profile": "coder" })).await);
    assert_eq!((&helper["agent"], &helper["instructions"]), (&json!("fake"), &json!("Write tests first.")));
    assert_eq!(values(), ["fake/large", "low"]);
    let own = json!({ "profile": "Coder", "model": "small", "options": { "effort": "off" } });
    assert_eq!(started(&start(own).await)["agent"], "fake");
    assert_eq!(values()[2..], ["fake/small", "off"], "what the agent names wins");

    let helper = started(&start(json!({ "profile": "Scout" })).await);
    assert_eq!(helper["fallback_because"], "There is no agent missing");
    assert_eq!(values()[4..], ["fake/small"]);
    let refusal = start(json!({ "profile": "Scout", "model": "large" })).await;
    assert_eq!(refusal, "There is no agent missing", "the fallback is not what the agent named");
    let refusal = start(json!({ "profile": "Tester" })).await;
    assert_eq!(refusal, "There is no profile Tester. Choose one of: Coder, Scout");

    chosen["extensions_off"] = json!(["workflow"]);
    ask(address, "PUT", "/settings", &chosen.to_string()).await;
    assert_eq!(ask(address, "GET", "/profiles", "").await, "[]");
    assert!(ask(address, "GET", "/settings", "").await.contains("Coder"), "the user keeps the profiles");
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
    let host = Host::new(agents, Extensions::default(), journal.clone(), schema, empty_history(), settings);
    let address = serve(host).await;
    let start = async |wanted: Value| ask(address, "POST", "/helpers", &wanted.to_string()).await;
    let started = |answer: &str| serde_json::from_str::<Value>(answer).unwrap_or_else(|_| panic!("{answer}"));

    let refusal = start(json!({ "folder": folder.0, "owner": "/no/terminal" })).await;
    assert_eq!(refusal, "Name the agent: you are not in a chat of Circus");

    let owner = started(&start(json!({ "folder": folder.0, "agent": "fake" })).await);
    let terminal = owner["terminal"].as_str().unwrap();
    assert!(Path::new(terminal).exists(), "{owner}");

    let wanted = json!({ "folder": folder.0, "owner": terminal, "model": "large", "options": { "effort": "low" } });
    let helper = started(&start(wanted).await);
    assert_eq!(helper["agent"], "fake", "the agent of the owner");
    assert_ne!(helper["terminal"], owner["terminal"]);
    let set = |record: &Value| {
        let message = &record["message"];
        (message["method"] == "session/set_config_option").then(|| message["params"]["value"].clone())
    };
    let values: Vec<_> = records(&journal).iter().filter_map(set).collect();
    assert_eq!(values, ["fake/large", "low"], "the model comes first");

    let forked = started(&start(json!({ "folder": folder.0, "owner": terminal, "fork": true })).await);
    assert_eq!(forked["session"], format!("{}-fork", owner["session"].as_str().unwrap()));

    // The windows learn about each helper, and which chat it belongs to.
    let news = |record: &Value| record["message"]["method"] == "_circus/helpers_changed";
    assert_eq!(records(&journal).iter().filter(|record| news(record)).count(), 3);
    let listed = started(&ask(address, "GET", "/helpers", "").await);
    let owner_of = |chat: &Value| {
        let mut entries = listed.as_array().unwrap().iter();
        let entry = entries.find(|entry| entry["session"] == chat["session"]).unwrap_or_else(|| panic!("{listed}"));
        assert_eq!(entry["agent"], "fake");
        assert_eq!(entry["folder"], json!(folder.0));
        entry["owner"].clone()
    };
    let expected = json!({ "agent": "fake", "session": owner["session"] });
    assert_eq!([&owner, &helper, &forked].map(owner_of), [Value::Null, expected.clone(), expected]);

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
