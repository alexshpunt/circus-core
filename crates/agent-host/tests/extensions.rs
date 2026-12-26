//! The switches and the data of the extensions of Circus on their way to Pi and back.

mod common;

use std::{path::Path, sync::Arc};

use circus_host::{
    agents::{AgentSpec, Protocol},
    extensions::Extension,
    history::Store,
};
use serde_json::{Value, json};

use common::{Run, empty_history, fake_agent};

const NAME: &str = "board";

fn extended_pi() -> AgentSpec {
    let board = Extension {
        name: NAME.to_owned(),
        entries: vec!["test:got".to_owned()],
    };
    fake_agent(Protocol::PiRpc, "fake-pi.mjs").extended_by(vec![board], Path::new("bridge.js"))
}

async fn open_session(run: &Run, id: u64) -> String {
    let opened = run
        .request(id, "session/new", json!({ "cwd": "/tmp" }))
        .await;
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
    stored(
        &run,
        &first,
        "circus-switch",
        json!({ "name": NAME, "on": true }),
    )
    .await;

    turn(&run, false);
    let off = json!({ "name": NAME, "on": false });
    stored(&run, &first, "circus-switch", off.clone()).await;
    let later = open_session(&run, 2).await;
    stored(&run, &later, "circus-switch", off).await;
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
    let sent = run
        .records()
        .iter()
        .any(|record| record["native"]["type"] == "prompt");
    assert!(!sent);
}
