//! The switches and the data of the extensions of Circus on their way to Pi and back.
#![cfg(unix)]

mod common;

use std::{fs, path::Path, process::Command, sync::Arc};

use agent_host::{
    agents::{AgentSpec, Protocol},
    extensions::{Extension, Extensions},
    history::Store,
    journal::Journal,
    schema::Schema,
    server::Host,
    summaries::SettingsFile,
};
use serde_json::{Value, json};

use common::{
    Run, ask, empty_history, fake_agent,
    hosts::{Folder, Hosts, until},
    records, serve,
};

const NAME: &str = "board";

fn extended(agent: AgentSpec) -> AgentSpec {
    let board = Extension {
        name: NAME.to_owned(),
        entries: vec!["test:got".to_owned()],
        instructions: vec!["Move".to_owned(), "the cards".to_owned()],
    };
    agent.extended_by(vec![board].into(), Path::new("bridge.js"))
}

fn extended_pi() -> AgentSpec {
    extended(fake_agent(Protocol::PiRpc, "fake-pi.mjs"))
}

fn switch(on: bool) -> Value {
    json!({ "name": NAME, "on": on, "instructions": "Move\nthe cards" })
}

async fn open_session(run: &Run, id: u64) -> String {
    let opened = run.request(id, "session/new", json!({ "cwd": "/tmp" })).await;
    let commands = opened["availableCommands"].to_string();
    assert!(!commands.contains("circus-"), "{commands}");
    opened["sessionId"].as_str().unwrap().to_owned()
}

/// Waits until Pi stored this command, and returns the message with its entry.
async fn stored(run: &Run, session: &str, command: &str, data: Value) -> Value {
    let expected = Value::String(format!("/{command} {data}"));
    run.wait_for(|record| {
        let message = &record["message"];
        message["method"] == "_app.circus/entries"
            && message["params"]["sessionId"] == session
            && message["params"]["entries"][0]["data"] == expected
    })
    .await
}

fn turn(run: &Run, on: bool) {
    let mut settings = run.settings.get();
    settings.extensions_off = if on { vec![] } else { vec![NAME.to_owned()] };
    run.settings.set(settings).unwrap();
}

#[tokio::test]
async fn each_pi_learns_the_switch_when_it_starts_and_when_the_user_changes_it() {
    let run = Run::start_agent("extensions-switch", extended_pi()).await;
    let first = open_session(&run, 1).await;
    stored(&run, &first, "circus-switch", switch(true)).await;

    turn(&run, false);
    stored(&run, &first, "circus-switch", switch(false)).await;
    let later = open_session(&run, 2).await;
    stored(&run, &later, "circus-switch", switch(false)).await;
}

#[tokio::test]
async fn data_reaches_pi_and_only_the_wanted_entries_come_back_and_stay() {
    let store: Arc<Store> = empty_history();
    let run = Run::start_with_history("extensions-data", extended_pi(), store).await;
    let session = open_session(&run, 1).await;
    let data = json!({ "name": NAME, "type": "move", "data": { "card": 7 } });
    let mut params = data.clone();
    params["sessionId"] = session.as_str().into();
    let answer = run.request(2, "_app.circus/session/send", params).await;
    assert_eq!(answer, json!({}));
    stored(&run, &session, "circus-send", data).await;

    // The window reads them from the history while the agent sleeps.
    run.agent.stop().await;
    let entries = run.agent.page(&session, None).unwrap().entries;
    let kinds: Vec<_> = entries.iter().map(|entry| &entry["customType"]).collect();
    assert_eq!(kinds, ["test:got", "test:got"], "{entries:#?}");
}

/// The user installs an extension while the host works, and opens Circus again.
#[tokio::test]
async fn a_new_window_brings_its_new_extension_to_a_working_pi() {
    let home = Folder::new("extensions-new");
    let pi = home.0.join(".pi/agent");
    fs::create_dir_all(pi.join("board")).unwrap();
    let package = json!({ "circus": { "name": NAME, "instructions": ["Move", "the cards"] } });
    fs::write(pi.join("board/package.json"), package.to_string()).unwrap();
    let extensions = Extensions::installed_in(&home.0);

    let journal = Arc::new(Journal::create(&home.0.join("journal")).unwrap());
    let settings = Arc::new(SettingsFile::open(&home.0.join("settings.json")).unwrap());
    let agent = fake_agent(Protocol::PiRpc, "fake-pi.mjs").extended_by(extensions.clone(), Path::new("bridge.js"));
    let schema = Arc::new(Schema::pinned());
    let address = serve(Host::new(vec![agent], extensions, journal.clone(), schema, empty_history(), settings)).await;
    let open = json!({ "jsonrpc": "2.0", "id": 1, "method": "session/new", "params": { "cwd": home.0 } });
    ask(address, "POST", "/agents/fake/messages", &open.to_string()).await;
    until("the session opens", || records(&journal).iter().any(|record| record["message"]["result"].is_object())).await;

    let expected = format!("/circus-switch {}", switch(true));
    let knows = || records(&journal).iter().any(|record| record["native"]["message"] == expected);
    assert!(!knows());
    fs::write(pi.join("settings.json"), r#"{"packages":["board"]}"#).unwrap();
    ask(address, "GET", "/agents", "").await;
    until("Pi learns the switch", knows).await;
    ask(address, "POST", "/agents/fake/stop", "").await;
}

/// The instructions that came with the last request that opened a session.
fn instructions(folder: &Folder) -> Value {
    serde_json::from_str(&fs::read_to_string(folder.0.join("instructions")).unwrap()).unwrap()
}

#[tokio::test]
async fn an_acp_agent_gets_the_instructions_when_its_process_opens_a_session() {
    let hosts = Hosts::new("instructions", Protocol::AcpV2, "fake-codex.mjs");
    let folder = Folder::new("instructions");
    let start = async |number| {
        let name = format!("instructions-{number}");
        Run::start_agent(&name, extended(hosts.agent())).await
    };
    let first = start(1).await;
    let cwd = json!({ "cwd": folder.0 });
    let opened = first.request(1, "session/new", cwd.clone()).await;
    let text = json!([{ "type": "text", "text": "Move\nthe cards" }]);
    let expected = json!({ "mode": "append", "content": text });
    assert_eq!(instructions(&folder), expected);

    // Codex refuses other instructions during a turn, so a process that works keeps the ones it has.
    let again = json!({ "sessionId": opened["sessionId"], "cwd": folder.0 });
    first.request(2, "session/resume", again.clone()).await;
    assert_eq!(instructions(&folder), Value::Null);
    first.agent.leave().await;
    let second = start(2).await;
    second.request(1, "session/resume", again).await;
    assert_eq!(instructions(&folder), Value::Null);

    // The fake agent does not know this session, but it gets the request.
    let asleep = json!({ "sessionId": "asleep", "cwd": folder.0 });
    second.send(2, "session/resume", asleep);
    second.answer_to(2).await;
    assert_eq!(instructions(&folder), expected);

    turn(&second, false);
    second.request(3, "session/new", cwd).await;
    assert_eq!(instructions(&folder), Value::Null);
    second.agent.stop().await;
}

#[tokio::test]
async fn an_agent_without_the_ability_gets_no_instructions() {
    let folder = Folder::new("no-instructions");
    let agent = extended(fake_agent(Protocol::AcpV1, "fake-opencode.mjs"));
    let run = Run::start_agent("no-instructions", agent).await;
    run.request(1, "session/new", json!({ "cwd": folder.0 })).await;
    assert_eq!(instructions(&folder), Value::Null);
    run.agent.stop().await;
}

/// The bridge itself is JavaScript.
#[test]
fn the_bridge_hands_the_instructions_to_pi() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/bridge.test.mjs");
    let output = Command::new("node").args(["--test", script]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
}

/// Pi would give the command to the model as text.
#[tokio::test]
async fn pi_without_the_bridge_gets_no_command() {
    let mut agent = extended_pi();
    agent.command.retain(|part| part != "--extension");
    let run = Run::start_agent("extensions-no-bridge", agent).await;
    let session = open_session(&run, 1).await;
    turn(&run, false);
    let params = json!({ "sessionId": session, "name": NAME, "type": "move", "data": 1 });
    run.send(2, "_app.circus/session/send", params);
    let answer = run.answer_to(2).await;
    assert!(answer["error"].is_object(), "{answer}");
    let sent = run.records().iter().any(|record| record["native"]["type"] == "prompt");
    assert!(!sent);
}
