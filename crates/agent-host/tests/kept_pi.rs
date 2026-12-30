//! A Pi session that outlives its host, with a fake Pi process and a fake Herdr Core.

mod common;

use agent_host::{agents::Protocol, history::Conversation};
use jiff::Timestamp;
use serde_json::{Value, json};

use common::{Run, empty_history, hosts::Hosts, update};

const PROMPT: &str = "Go";

fn hosts(name: &'static str) -> Hosts {
    Hosts::new(name, Protocol::PiRpc, "fake-pi.mjs")
}

async fn resume(run: &Run, session: &str) {
    let from_start = json!({ "type": "start" });
    let params = json!({ "sessionId": session, "cwd": std::env::temp_dir(), "replayFrom": from_start });
    run.request(1, "session/resume", params).await;
}

async fn question(run: &Run) -> Value {
    let asked = run.wait_for(|record| record["message"]["method"] == "elicitation/create").await;
    asked["message"]["id"].clone()
}

/// How many updates say this about a message, a call or the state.
fn count(run: &Run, matches: impl Fn(&Value) -> bool) -> usize {
    let records = run.records();
    records.iter().filter(|record| matches(update(record))).count()
}

fn check_conversation(run: &Run) {
    let is_user_message = |update: &Value| update["sessionUpdate"] == "user_message";
    assert_eq!(count(run, is_user_message), 1);
    // A live message comes in chunks, a stored one at once.
    let text_of = |kind: &str| -> String {
        let chunk = format!("{kind}_chunk");
        let records = run.records();
        let parts = records.iter().map(update).filter_map(|update| {
            let sent = update["sessionUpdate"].as_str()?;
            let whole = update["content"][0]["text"].as_str();
            let part = update["content"]["text"].as_str();
            (sent == kind || sent == chunk).then(|| part.or(whole))?
        });
        parts.collect()
    };
    assert_eq!(text_of("agent_thought"), "Hm");
    assert_eq!(text_of("agent_message"), "Done");
    assert_eq!(count(run, |update| update["toolCallId"] == "t1" && update["status"] == "completed"), 1);
}

#[tokio::test]
async fn next_host_continues_in_the_middle_of_the_work() {
    let hosts = hosts("middle");
    let first = hosts.start(1).await;
    let opened = first.request(1, "session/new", json!({ "cwd": std::env::temp_dir() })).await;
    let session = opened["sessionId"].as_str().unwrap();
    let prompt = json!([{ "type": "text", "text": PROMPT }]);
    let params = json!({ "sessionId": session, "prompt": prompt });
    first.request(2, "session/prompt", params).await;
    let asked = question(&first).await;
    first.agent.leave().await;

    // Pi waits for the answer, and nobody has it: the next host asks again.
    let second = hosts.start(2).await;
    resume(&second, session).await;
    assert_eq!(question(&second).await, asked);
    let result = json!({ "action": "accept", "content": { "answer": true } });
    second.agent.send(json!({ "jsonrpc": "2.0", "id": asked, "result": result })).unwrap();
    second
        .wait_for(|record| {
            // The checkpoint of the finished work.
            record["native"]["command"] == "get_entries" && {
                let entries = record["native"]["data"]["entries"].as_array();
                entries.is_some_and(|entries| entries.len() == 4) && {
                    count(&second, |update| update["stopReason"] == "end_turn") > 0
                }
            }
        })
        .await;
    check_conversation(&second);
    second.check_causes();
    second.agent.leave().await;

    // The third one gets the whole conversation from the stored entries, without a question.
    let third = hosts.start(3).await;
    resume(&third, session).await;
    check_conversation(&third);
    let records = third.records();
    assert!(!records.iter().any(|record| record["message"]["method"] == "elicitation/create"));

    third.request(2, "session/close", json!({ "sessionId": session })).await;
    third.wait_for(|_| hosts.files() == 0).await;
}

#[tokio::test]
async fn work_from_before_the_host_comes_once_and_with_its_times() {
    let hosts = hosts("once");
    let store = empty_history();
    let first = hosts.start_with_history(1, store.clone()).await;
    let opened = first.request(1, "session/new", json!({ "cwd": std::env::temp_dir() })).await;
    let session = opened["sessionId"].as_str().unwrap();
    let prompt = json!([{ "type": "text", "text": "Go and compact" }]);
    let params = json!({ "sessionId": session, "prompt": prompt });
    first.request(2, "session/prompt", params).await;
    question(&first).await;
    first.wait_for(|record| !update(record)["_meta"]["app.circus/firstKept"].is_null()).await;
    first.agent.leave().await;
    let left = Timestamp::now();

    // One host has the history of the first one, and the other one has only what Pi tells.
    for (number, store) in [(2, store), (3, empty_history())] {
        let next = hosts.start_with_history(number, store).await;
        resume(&next, session).await;
        let records = next.records();
        let told: Vec<_> = records
            .iter()
            .map(update)
            .filter(|update| {
                let ids = ["messageId", "toolCallId", "compactionId"];
                ids.iter().any(|id| update[id].is_string())
            })
            .map(|update| {
                let time = update["_meta"]["app.circus/time"].as_str().unwrap();
                assert!(time.parse::<Timestamp>().unwrap() <= left, "{update:#}");
                (update["sessionUpdate"].as_str(), update["status"].as_str())
            })
            .collect();
        assert_eq!(
            told,
            [
                (Some("user_message"), None),
                (Some("compaction_update"), Some("completed")),
                (Some("agent_thought"), None),
                (Some("tool_call_update"), Some("in_progress")),
            ]
        );
        let compaction = records.iter().map(update).find(|update| update["compactionId"].is_string()).unwrap();
        let fact = |name: &str| compaction["_meta"][format!("app.circus/{name}")].clone();
        assert_eq!((fact("tokensBefore"), fact("firstKept")), (json!(1200), json!("u100")));
        // Pi does not store the reason, so only the history has it.
        assert_eq!(fact("compactionReason"), if number == 2 { json!("threshold") } else { Value::Null });
        next.check_causes();
        assert!(next.problems().is_empty(), "{:#?}", next.problems());
        if number == 3 {
            next.request(2, "session/close", json!({ "sessionId": session })).await;
        }
        next.agent.leave().await;
    }
}

#[tokio::test]
async fn journal_does_not_repeat_what_happened_before_the_host() {
    let hosts = hosts("brief");
    let first = hosts.start(1).await;
    let opened = first.request(1, "session/new", json!({ "cwd": std::env::temp_dir() })).await;
    let session = opened["sessionId"].as_str().unwrap();
    let prompt = json!([{ "type": "text", "text": PROMPT }]);
    first.request(2, "session/prompt", json!({ "sessionId": session, "prompt": prompt })).await;
    question(&first).await;
    first.agent.leave().await;

    let second = hosts.start(2).await;
    resume(&second, session).await;
    let from_pi = second.records().into_iter().filter(|record| record["direction"] == "from_agent");
    let native: Vec<_> = from_pi.map(|record| record["native"].clone()).filter(|native| !native.is_null()).collect();
    assert!(native.iter().all(|native| native["type"] == "response"), "{native:#?}");
    let entries = native.iter().find(|native| native["command"] == "get_entries").unwrap();
    assert_eq!(entries["data"]["entries"], 2);
    second.request(2, "session/close", json!({ "sessionId": session })).await;
}

#[tokio::test]
async fn session_opens_while_another_one_is_still_on_its_way() {
    let hosts = hosts("way");
    let run = hosts.start(1).await;
    // This keeper takes the connection and never says anything.
    let _silent = agent_host::platform::listen(&hosts.folder().join("silent.sock")).unwrap();
    let params = json!({ "sessionId": "silent", "cwd": std::env::temp_dir() });
    run.send(2, "session/resume", params);
    resume(&run, "0197-other").await;
    run.request(3, "session/close", json!({ "sessionId": "0197-other" })).await;
}

#[tokio::test]
async fn work_that_a_lost_host_heard_already_is_not_told_or_stored_twice() {
    let hosts = hosts("lost");
    let store = empty_history();
    let first = hosts.start_with_history(1, store.clone()).await;
    let opened = first.request(1, "session/new", json!({ "cwd": std::env::temp_dir() })).await;
    let session = opened["sessionId"].as_str().unwrap();
    let prompt = json!([{ "type": "text", "text": PROMPT }]);
    let params = json!({ "sessionId": session, "prompt": prompt });
    first.request(2, "session/prompt", params).await;
    question(&first).await;

    // A keeper serves one host, so the first one loses its agent.
    let other = hosts.start(2).await;
    resume(&other, session).await;
    let lost = |record: &Value| record["direction"] == "from_agent" && update(record)["state"] == "idle";
    first.wait_for(lost).await;
    other.agent.leave().await;

    let heard = first.records().len();
    let from_start = json!({ "type": "start" });
    let params = json!({ "sessionId": session, "cwd": std::env::temp_dir(), "replayFrom": from_start });
    first.request(3, "session/resume", params).await;
    let records = first.records();
    let told: Vec<_> = records[heard..]
        .iter()
        .map(update)
        .filter(|update| ["messageId", "toolCallId"].iter().any(|id| update[id].is_string()))
        .map(|update| (update["sessionUpdate"].as_str().unwrap(), text_of(update)))
        .collect();
    let expected =
        [("user_message", "Go".to_owned()), ("agent_thought", "Hm".to_owned()), ("tool_call_update", String::new())];
    assert_eq!(told, expected);

    let of = Conversation { agent: "fake", session };
    let stored = store.page(of, None).unwrap().updates;
    let stored: Vec<_> =
        stored.iter().filter(|update| update["sessionUpdate"] != "cursor_update").map(text_of).collect();
    assert_eq!(stored, expected.map(|(_, text)| text));
    first.request(4, "session/close", json!({ "sessionId": session })).await;
}

/// The text of an update that tells a whole item.
fn text_of(update: &Value) -> String {
    let blocks = update["content"].as_array().into_iter().flatten();
    blocks.filter_map(|block| block["text"].as_str()).collect()
}

#[tokio::test]
async fn session_that_a_former_host_left_can_be_closed() {
    let hosts = hosts("left");
    let first = hosts.start(1).await;
    let opened = first.request(1, "session/new", json!({ "cwd": std::env::temp_dir() })).await;
    first.agent.leave().await;
    assert_eq!(hosts.files(), 3);

    let second = hosts.start(2).await;
    second.request(1, "session/close", json!({ "sessionId": opened["sessionId"] })).await;
    second.wait_for(|_| hosts.files() == 0).await;
}

#[tokio::test]
async fn agent_that_does_not_start_says_why() {
    let hosts = hosts("broken");
    let mut agent = hosts.agent();
    agent.command = vec!["circus-no-such-program".to_owned()];
    let run = Run::start_agent("broken", agent).await;

    run.send(1, "session/new", json!({ "cwd": std::env::temp_dir() }));
    assert!(run.answer_to(1).await["error"].is_object());
    let note = run
        .wait_for(|record| {
            let text = record["text"].as_str();
            text.is_some_and(|text| text.contains("circus-no-such-program"))
        })
        .await;
    assert!(note["text"].is_string());
}
