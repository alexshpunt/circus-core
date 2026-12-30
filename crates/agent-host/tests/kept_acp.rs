//! Sessions of ACP agents that outlive their host, each in its own process.

mod common;

use agent_host::{agents::Protocol, history::Conversation};
use serde_json::{Value, json};

use common::{
    Run, empty_history,
    hosts::{Folder, Hosts},
    update,
};

async fn open(run: &Run, id: u64, folder: &Folder) -> String {
    let opened = run.request(id, "session/new", json!({ "cwd": folder.0 })).await;
    opened["sessionId"].as_str().unwrap().to_owned()
}

async fn prompt(run: &Run, id: u64, session: &str, text: &str) {
    let prompt = json!([{ "type": "text", "text": text }]);
    let params = json!({ "sessionId": session, "prompt": prompt });
    run.request(id, "session/prompt", params).await;
}

/// Everything that the agent said, in chunks or as a whole.
fn answer_of(run: &Run) -> String {
    let records = run.records();
    let updates = records.iter().map(update);
    let blocks = updates.flat_map(|update| match update["sessionUpdate"].as_str() {
        Some("agent_message") => update["content"].as_array().cloned().unwrap_or_default(),
        Some("agent_message_chunk") => vec![update["content"].clone()],
        _ => Vec::new(),
    });
    let texts = blocks.filter_map(|block| block["text"].as_str().map(str::to_owned));
    texts.collect()
}

fn count(run: &Run, kind: &str) -> usize {
    let records = run.records();
    let updates = records.iter().map(update);
    updates.filter(|update| update["sessionUpdate"] == kind).count()
}

fn is_permission(record: &Value) -> bool {
    record["message"]["method"] == "session/request_permission"
}

/// One host starts a turn, the agent works on without a host, and the next one gets everything.
async fn question_survives_the_host(name: &'static str, protocol: Protocol, script: &'static str) {
    let (hosts, folder) = (Hosts::new(name, protocol, script), Folder::new(name));
    let first = hosts.start(1).await;
    let session = open(&first, 1, &folder).await;
    prompt(&first, 2, &session, "away").await;
    first.wait_for(|_| answer_of(&first) == "One ").await;
    first.agent.leave().await;

    folder.write("go-on");
    let second = hosts.start(2).await;
    second.wait_for(|_| folder.has("went-on")).await;
    second.resume(&session).await;
    let asked = second.wait_for(is_permission).await;
    let before = answer_of(&second);
    assert!(before.starts_with("One two "), "{before}");
    let allow = json!({ "outcome": { "outcome": "selected", "optionId": "once" } });
    second.agent.send(json!({ "jsonrpc": "2.0", "id": asked["message"]["id"], "result": allow })).unwrap();
    assert_eq!(second.wait_until_idle().await["stopReason"], "end_turn");
    assert_eq!(answer_of(&second), before + "Done");
    assert_eq!(count(&second, "user_message"), 1);
    assert!(second.problems().is_empty(), "{:#?}", second.problems());

    let params = json!({ "sessionId": session });
    second.request(3, "session/close", params).await;
    second.wait_for(|_| hosts.files() == 0).await;
    second.agent.stop().await;
}

#[tokio::test]
async fn next_host_asks_a_question_of_acp_v2_again() {
    question_survives_the_host("acp2", Protocol::AcpV2, "fake-codex.mjs").await;
}

#[tokio::test]
async fn next_host_asks_a_question_of_acp_v1_again() {
    question_survives_the_host("acp1", Protocol::AcpV1, "fake-opencode.mjs").await;
}

/// The agent would end the turn, so the host opens the session without it.
#[tokio::test]
async fn session_with_a_question_opens_with_its_facts() {
    let (hosts, folder) = (Hosts::new("facts", Protocol::AcpV2, "fake-codex.mjs"), Folder::new("facts"));
    let first = hosts.start(1).await;
    let session = open(&first, 1, &folder).await;
    folder.write("go-on");
    prompt(&first, 2, &session, "away").await;
    first.wait_for(is_permission).await;
    first.agent.leave().await;

    let second = hosts.start(2).await;
    let params = json!({ "sessionId": session, "cwd": folder.0, "replayFrom": { "type": "start" } });
    let opened = second.request(1, "session/resume", params).await;
    assert_eq!(opened["configOptions"][0]["currentValue"], "small");
    let records = second.records();
    let mut states = records.iter().map(update).filter_map(|update| update["state"].as_str());
    assert_eq!(states.next_back(), Some("requires_action"));
    second.agent.stop().await;
}

/// Each window with the chat opens the session, and a replay removes the question from all of them.
#[tokio::test]
async fn question_comes_again_after_each_opening() {
    let (hosts, folder) = (Hosts::new("windows", Protocol::AcpV2, "fake-codex.mjs"), Folder::new("windows"));
    let first = hosts.start(1).await;
    let session = open(&first, 1, &folder).await;
    folder.write("go-on");
    prompt(&first, 2, &session, "away").await;
    first.wait_for(is_permission).await;
    first.agent.leave().await;

    let second = hosts.start(2).await;
    let params = json!({ "sessionId": session, "cwd": folder.0, "replayFrom": { "type": "start" } });
    let questions = || {
        let records = second.records().into_iter();
        let asked = records.filter(is_permission);
        asked.map(|record| record["message"].clone()).collect::<Vec<_>>()
    };
    second.request(1, "session/resume", params.clone()).await;
    second.wait_for(|_| questions().len() == 1).await;
    second.request(2, "session/resume", params).await;
    second.wait_for(|_| questions().len() == 2).await;

    let asked = questions();
    assert_eq!(asked[0], asked[1]);
    let allow = json!({ "outcome": { "outcome": "selected", "optionId": "once" } });
    second.agent.send(json!({ "jsonrpc": "2.0", "id": asked[1]["id"], "result": allow })).unwrap();
    assert_eq!(second.wait_until_idle().await["stopReason"], "end_turn");
    second.agent.stop().await;
}

#[tokio::test]
async fn next_host_continues_an_answer() {
    let (hosts, folder) = (Hosts::new("answer", Protocol::AcpV2, "fake-codex.mjs"), Folder::new("answer"));
    let first = hosts.start(1).await;
    let session = open(&first, 1, &folder).await;
    prompt(&first, 2, &session, "alone").await;
    first.wait_for(|_| answer_of(&first) == "One ").await;
    first.agent.leave().await;

    let second = hosts.start(2).await;
    second.resume(&session).await;
    folder.write("go-on");
    assert_eq!(second.wait_until_idle().await["stopReason"], "end_turn");
    assert_eq!(answer_of(&second), "One more two Done");
    second.agent.stop().await;
}

/// A host that lost its agent hears the answer from its beginning when it finds the agent again.
#[tokio::test]
async fn answer_that_a_lost_host_heard_already_is_stored_once() {
    let (hosts, folder) = (Hosts::new("lost-acp", Protocol::AcpV2, "fake-codex.mjs"), Folder::new("lost-acp"));
    let store = empty_history();
    let first = hosts.start_with_history(1, store.clone()).await;
    let session = open(&first, 1, &folder).await;
    prompt(&first, 2, &session, "alone").await;
    first.wait_for(|_| answer_of(&first) == "One ").await;

    // A keeper serves one host, so the first one loses its agent.
    let other = hosts.start(2).await;
    other.resume(&session).await;
    let is_lost = |record: &Value| {
        let text = record["text"].as_str();
        text.is_some_and(|text| text.starts_with("Lost the connection"))
    };
    first.wait_for(is_lost).await;
    other.agent.leave().await;

    let params = json!({ "sessionId": session, "cwd": folder.0, "replayFrom": { "type": "start" } });
    first.request(3, "session/resume", params).await;
    folder.write("go-on");
    first.wait_for(|record| update(record)["stopReason"] == "end_turn").await;
    first.agent.stop().await;

    let of = Conversation { agent: "fake", session: &session };
    let stored = store.page(of, None).unwrap().updates;
    let answers = stored.iter().filter(|update| update["sessionUpdate"] == "agent_message");
    let blocks = answers.flat_map(|update| update["content"].as_array().into_iter().flatten());
    let answer: String = blocks.filter_map(|block| block["text"].as_str()).collect();
    // The agent says "more" once for each host that opens the session.
    assert_eq!(answer, "One more more two Done");
}

#[tokio::test]
async fn answer_that_nobody_saw_comes_once() {
    let (hosts, folder) = (Hosts::new("alone", Protocol::AcpV2, "fake-codex.mjs"), Folder::new("alone"));
    let first = hosts.start(1).await;
    let session = open(&first, 1, &folder).await;
    prompt(&first, 2, &session, "alone").await;
    first.wait_for(|_| answer_of(&first) == "One ").await;
    first.agent.leave().await;

    // Now both the replay and the transcript of the keeper have the answer.
    folder.write("go-on");
    let second = hosts.start(2).await;
    second.wait_for(|_| folder.has("went-on")).await;
    second.resume(&session).await;
    assert_eq!(answer_of(&second), "One two Done");
    second.agent.stop().await;
}

/// The second answer has the text of the first one, but it is not the first one told again.
#[tokio::test]
async fn same_answer_that_nobody_saw_comes_too() {
    let (hosts, folder) = (Hosts::new("same", Protocol::AcpV2, "fake-codex.mjs"), Folder::new("same"));
    let first = hosts.start(1).await;
    let session = open(&first, 1, &folder).await;
    folder.write("go-on");
    prompt(&first, 2, &session, "alone").await;
    first.wait_until_idle().await;
    folder.remove("go-on");
    folder.remove("went-on");
    prompt(&first, 3, &session, "alone").await;
    let has_both = |_: &Value| answer_of(&first) == "One two DoneOne ";
    first.wait_for(has_both).await;
    first.agent.leave().await;

    folder.write("go-on");
    let second = hosts.start(2).await;
    second.wait_for(|_| folder.has("went-on")).await;
    second.resume(&session).await;
    assert_eq!(answer_of(&second), "One two DoneOne two Done");
    second.agent.stop().await;
}

#[tokio::test]
async fn end_of_one_session_leaves_the_others() {
    let (hosts, folder) = (Hosts::new("apart", Protocol::AcpV2, "fake-codex.mjs"), Folder::new("apart"));
    let run = hosts.start(1).await;
    let gone = open(&run, 1, &folder).await;
    let closed = open(&run, 2, &folder).await;
    let left = open(&run, 3, &folder).await;
    run.wait_for(|_| hosts.files() == 9).await;

    prompt(&run, 4, &gone, "exit").await;
    let note = run
        .wait_for(|record| {
            let text = record["text"].as_str();
            text.is_some_and(|text| text.contains(&gone))
        })
        .await;
    assert!(note["text"].as_str().unwrap().starts_with("Exited"));
    let params = json!({ "sessionId": closed });
    run.request(5, "session/close", params).await;
    run.wait_for(|_| hosts.files() == 3).await;

    prompt(&run, 6, &left, "hello").await;
    assert!(run.agent.is_alive());
    run.agent.stop().await;
}

#[tokio::test]
async fn session_that_a_former_host_left_can_be_closed() {
    let (hosts, folder) = (Hosts::new("rest", Protocol::AcpV2, "fake-codex.mjs"), Folder::new("rest"));
    let first = hosts.start(1).await;
    let session = open(&first, 1, &folder).await;
    first.agent.leave().await;
    assert_eq!(hosts.files(), 3);

    let second = hosts.start(2).await;
    let params = json!({ "sessionId": session });
    second.request(1, "session/close", params).await;
    second.wait_for(|_| hosts.files() == 0).await;
    second.agent.stop().await;
}

#[tokio::test]
async fn deleted_session_keeps_its_history() {
    let (hosts, folder) = (Hosts::new("deleted", Protocol::AcpV2, "fake-codex.mjs"), Folder::new("deleted"));
    let run = hosts.start(1).await;
    let session = open(&run, 1, &folder).await;
    folder.write("go-on");
    prompt(&run, 2, &session, "alone").await;
    run.wait_until_idle().await;
    let before = run.agent.page(&session, None).unwrap();
    // The request, the answer and the call.
    assert_eq!(before.updates.len(), 3);

    assert_eq!(run.request(3, "session/delete", json!({ "sessionId": session })).await, json!({}));
    run.wait_for(|_| hosts.files() == 0).await;
    assert_eq!(run.agent.page(&session, None).unwrap(), before);
    run.agent.stop().await;
}

#[tokio::test]
async fn list_of_the_sessions_needs_no_session() {
    let hosts = Hosts::new("list", Protocol::AcpV2, "fake-codex.mjs");
    let run = hosts.start(1).await;
    let listed = run.request(1, "session/list", json!({})).await;
    assert_eq!(listed, json!({ "sessions": [] }));
    assert_eq!(hosts.files(), 0);
    run.agent.stop().await;
}
