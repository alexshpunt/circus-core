//! The messages that wait in the host, with a fake agent of each protocol.
#![cfg(unix)]

mod common;

use std::sync::Arc;

use agent_host::{agents::Protocol, history::Store};
use serde_json::{Value, json};

use common::{Run, empty_history, fake_agent, update};

fn prompt(run: &Run, session: &str, id: u64, text: &str, delivery: &str) {
    let params = json!({
        "sessionId": session,
        "prompt": [{ "type": "text", "text": text }],
        "_meta": { "app.circus/delivery": delivery },
    });
    run.send(id, "session/prompt", params);
}

/// The IDs of the waiting messages in each notification about them.
fn waiting(run: &Run) -> Vec<Vec<u64>> {
    let records = run.records().into_iter().filter(|record| record["message"]["method"] == "_app.circus/outbox");
    let ids = |record: Value| {
        let prompts = record["message"]["params"]["prompts"].as_array().cloned().unwrap();
        prompts.iter().filter_map(|prompt| prompt["requestId"].as_u64()).collect()
    };
    records.map(ids).collect()
}

/// The texts of the user in the conversation, in their order.
fn told(run: &Run) -> Vec<String> {
    let records = run.records();
    let messages = records.iter().map(update).filter(|update| update["sessionUpdate"] == "user_message");
    messages.filter_map(|message| message["content"][0]["text"].as_str().map(str::to_owned)).collect()
}

async fn open(name: &str, protocol: Protocol, script: &str, store: Arc<Store>) -> (Run, String) {
    let run = Run::start_with_history(name, fake_agent(protocol, script), store).await;
    let opened = run.request(1, "session/new", json!({ "cwd": run.folder })).await;
    let session = opened["sessionId"].as_str().unwrap().to_owned();
    (run, session)
}

/// Pi works on "Go" until the user answers its question.
async fn pi_at_work(name: &str) -> (Run, String, Value) {
    let (run, session) = open(name, Protocol::PiRpc, "fake-pi.mjs", empty_history()).await;
    prompt(&run, &session, 2, "Go", "steer");
    let question = run.wait_for(|record| record["message"]["method"] == "elicitation/create").await;
    (run, session, question["message"]["id"].clone())
}

#[tokio::test]
async fn interface_learns_that_messages_can_wait_here() {
    let (run, _) = open("outbox-offer", Protocol::PiRpc, "fake-pi.mjs", empty_history()).await;
    let answer = run.wait_for(|record| record["message"]["result"]["capabilities"].is_object()).await;
    let meta = &answer["message"]["result"]["capabilities"]["session"]["_meta"];
    assert!(meta["app.circus/outbox"].is_object(), "{meta}");
    run.agent.stop().await;
}

#[tokio::test]
async fn messages_reach_pi_one_after_another_when_its_work_ends() {
    let (run, session, question) = pi_at_work("outbox-pi").await;
    prompt(&run, &session, 3, "just one", "queue");
    prompt(&run, &session, 4, "just two", "queue");
    let answer = json!({ "action": "accept", "content": { "answer": true } });
    run.agent.send(json!({ "jsonrpc": "2.0", "id": question, "result": answer })).unwrap();

    run.answer_to(4).await;
    assert_eq!(waiting(&run), [vec![3], vec![3, 4], vec![4], vec![]]);
    let texts = told(&run);
    assert_eq!(texts[texts.len() - 2..], ["just one", "just two"]);
    // The fake sends one event that nobody knows.
    let problems = run.problems();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0]["native"]["type"], "made_up_event");
    run.agent.stop().await;
}

#[tokio::test]
async fn message_that_goes_now_stops_the_work_of_pi_and_the_other_one_follows() {
    let (run, session, _) = pi_at_work("outbox-pi-now").await;
    prompt(&run, &session, 3, "just one", "queue");
    prompt(&run, &session, 4, "just two", "queue");
    run.request(5, "_app.circus/outbox/send_now", json!({ "sessionId": session, "requestId": 4 })).await;

    run.answer_to(3).await;
    let texts = told(&run);
    assert_eq!(texts[texts.len() - 2..], ["just two", "just one"]);
    run.agent.stop().await;
}

#[tokio::test]
async fn messages_wait_for_an_agent_that_has_no_queue() {
    let (run, session) = open("outbox-v2", Protocol::AcpV2, "fake-codex.mjs", empty_history()).await;
    prompt(&run, &session, 2, "alone", "steer");
    run.wait_for(|record| update(record)["state"] == "running").await;
    prompt(&run, &session, 3, "later", "queue");
    prompt(&run, &session, 4, "never", "queue");
    run.agent.send(json!({ "jsonrpc": "2.0", "method": "$/cancel_request", "params": { "requestId": 4 } })).unwrap();
    assert_eq!(run.answer_to(4).await["error"]["code"], -32800);
    assert_eq!(waiting(&run), [vec![3], vec![3, 4], vec![3]]);

    std::fs::write(run.folder.join("go-on"), "").unwrap();
    assert!(run.answer_to(3).await["result"].is_object());
    assert_eq!(waiting(&run).last(), Some(&vec![]));
    run.agent.stop().await;
}

#[tokio::test]
async fn message_survives_the_stop_and_the_host() {
    let store = empty_history();
    let (run, session) = open("outbox-kept", Protocol::PiRpc, "fake-pi.mjs", store.clone()).await;
    prompt(&run, &session, 2, "Go", "steer");
    run.wait_for(|record| record["message"]["method"] == "elicitation/create").await;
    prompt(&run, &session, 3, "just one", "queue");
    let stop = json!({ "sessionId": session, "_meta": { "app.circus/keepWaiting": true } });
    run.agent.send(json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": stop })).unwrap();
    run.wait_for(|record| record["message"]["params"]["isPaused"] == true).await;
    run.agent.leave().await;

    let next = Run::start_with_history("outbox-next", fake_agent(Protocol::PiRpc, "fake-pi.mjs"), store).await;
    next.resume(&session).await;
    let shown = next.wait_for(|record| record["message"]["method"] == "_app.circus/outbox").await;
    let params = &shown["message"]["params"];
    assert_eq!((&params["isPaused"], &params["prompts"][0]["prompt"][0]["text"]), (&json!(true), &json!("just one")));

    next.request(5, "_app.circus/outbox/send_now", json!({ "sessionId": session, "requestId": 3 })).await;
    assert!(next.answer_to(3).await["result"].is_object());
    assert_eq!(next.problems(), Vec::<Value>::new());
    next.agent.stop().await;
}
