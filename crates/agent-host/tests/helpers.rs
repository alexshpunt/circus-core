//! The chats that an agent starts for its own work.
#![cfg(unix)]

mod common;

use std::{path::Path, sync::Arc};

use agent_host::{
    agents::Protocol, extensions::Extensions, journal::Journal, schema::Schema, server::Host, summaries::SettingsFile,
};
use serde_json::{Value, json};

use common::{
    ask, empty_history,
    hosts::{Folder, Hosts},
    records, serve,
};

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

    let refusal = start(json!({ "folder": folder.0, "agent": "fake", "model": "tiny" })).await;
    assert_eq!(refusal, "There is no model tiny. Choose one of: fake/small, fake/large");
    let problems: Vec<_> = records(&journal).into_iter().filter(|record| record["problems"].is_array()).collect();
    assert!(problems.is_empty(), "{problems:#?}");
    ask(address, "POST", "/agents/fake/stop", "").await;
}
