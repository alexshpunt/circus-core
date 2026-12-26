//! The whole way of a session with an ACP v1 agent through the host, with a fake OpenCode process.

mod common;

use circus_host::agents::Protocol;
use serde_json::{Value, json};

use common::{Run, update};

const CANCELLED: i64 = -32800;

/// Opens a session with the model `b`.
async fn open(name: &str) -> Run {
    let run = Run::start(name, Protocol::AcpV1, "fake-opencode.mjs").await;
    let model = json!({ "configId": "model", "type": "id", "value": "b" });
    let params = json!({ "cwd": run.folder, "configOptions": [model] });
    let opened = run.request(1, "session/new", params).await;
    assert_eq!(opened["configOptions"][0]["configId"], "model");
    assert_eq!(opened["configOptions"][0]["currentValue"], "b");
    run
}

fn prompt(run: &Run, id: u64, text: &str, delivery: &str) {
    let params = json!({
        "sessionId": "ses_1",
        "prompt": [{ "type": "text", "text": text }],
        "_meta": { "app.circus/delivery": delivery },
    });
    run.send(id, "session/prompt", params);
}

/// Starts work that waits for a permission. Returns the request of the agent.
async fn until_permission(name: &str) -> (Run, Value) {
    let run = open(name).await;
    prompt(&run, 2, "ask", "follow_up");
    let request = run
        .wait_for(|record| record["message"]["method"] == "session/request_permission")
        .await;
    (run, request["message"].clone())
}

fn allow(run: &Run, request: &Value) {
    let result = json!({ "outcome": { "outcome": "selected", "optionId": "once" } });
    run.agent
        .send(json!({ "jsonrpc": "2.0", "id": request["id"], "result": result }))
        .unwrap();
}

/// The texts of the last `_app.circus/queue`.
fn queue(record: &Value) -> Option<Vec<&str>> {
    let message = &record["message"];
    if message["method"] != "_app.circus/queue" {
        return None;
    }
    let waiting = message["params"]["followUp"].as_array().unwrap();
    Some(
        waiting
            .iter()
            .filter_map(|prompt| prompt["text"].as_str())
            .collect(),
    )
}

fn kinds(records: &[Value]) -> Vec<String> {
    records
        .iter()
        .filter_map(|record| {
            let update = update(record);
            let kind = update["sessionUpdate"].as_str()?;
            let detail = update["state"].as_str().or(update["status"].as_str());
            Some(match detail {
                Some(detail) => format!("{kind} {detail}"),
                None => kind.to_owned(),
            })
        })
        .collect()
}

#[tokio::test]
async fn prompt_is_answered_at_once_and_the_work_ends_with_a_state() {
    let run = open("acp-v1-run").await;
    let opened = run.records().len();
    prompt(&run, 2, "finish", "follow_up");
    assert_eq!(run.wait_until_idle().await["stopReason"], "end_turn");

    let records = &run.records()[opened..];
    assert_eq!(
        kinds(records),
        [
            "state_update running",
            "user_message",
            "tool_call_update pending",
            "tool_call_update completed",
            "agent_message_chunk",
            "token_usage",
            "state_update idle",
        ]
    );
    let message = records
        .iter()
        .map(update)
        .find(|update| update["sessionUpdate"] == "user_message");
    let answer = run.answer_to(2).await;
    assert_eq!(answer["result"]["messageId"], message.unwrap()["messageId"]);

    run.check_causes();
    assert_eq!(run.problems(), Vec::<Value>::new());
    run.agent.stop().await;
}

#[tokio::test]
async fn permission_reaches_the_interface_and_the_answer_reaches_the_agent() {
    let (run, request) = until_permission("acp-v1-permission").await;
    assert_eq!(request["params"]["title"], "write /work/a.txt");
    assert_eq!(request["params"]["subject"]["toolCall"]["toolCallId"], "t1");

    allow(&run, &request);
    assert_eq!(run.wait_until_idle().await["stopReason"], "end_turn");
    assert_eq!(run.problems(), Vec::<Value>::new());
    run.agent.stop().await;
}

#[tokio::test]
async fn follow_ups_wait_in_the_converter_and_start_one_after_another() {
    let (run, request) = until_permission("acp-v1-queue").await;
    prompt(&run, 3, "finish", "follow_up");
    prompt(&run, 4, "never", "follow_up");
    run.wait_for(|record| queue(record) == Some(vec!["finish", "never"]))
        .await;

    run.agent
        .send(
            json!({ "jsonrpc": "2.0", "method": "$/cancel_request", "params": { "requestId": 4 } }),
        )
        .unwrap();
    assert_eq!(run.answer_to(4).await["error"]["code"], CANCELLED);

    allow(&run, &request);
    run.wait_until_idle().await;
    let kinds = kinds(&run.records());
    let count = |kind: &str| kinds.iter().filter(|other| *other == kind).count();
    assert_eq!(
        count("state_update running"),
        1,
        "no pause between the prompts"
    );
    assert_eq!(count("user_message"), 2);
    assert_eq!(count("token_usage"), 2);
    assert!(run.answer_to(3).await["result"]["messageId"].is_string());
    assert_eq!(run.problems(), Vec::<Value>::new());
    run.agent.stop().await;
}

#[tokio::test]
async fn steering_joins_the_work_or_starts_the_next_one() {
    let (run, _) = until_permission("acp-v1-steer").await;
    prompt(&run, 3, "faster", "steer");
    assert!(run.answer_to(3).await["result"]["messageId"].is_string());

    prompt(&run, 4, "late", "steer");
    assert!(run.answer_to(4).await["result"]["messageId"].is_string());
    let starts = run
        .records()
        .into_iter()
        .filter(|record| record["native"]["method"] == "session/prompt");
    let texts: Vec<_> = starts
        .map(|record| record["native"]["params"]["prompt"][0]["text"].clone())
        .collect();
    assert_eq!(texts, ["ask", "late"]);
    run.agent.stop().await;
}

#[tokio::test]
async fn cancel_stops_the_work_and_withdraws_the_queue() {
    let (run, request) = until_permission("acp-v1-cancel").await;
    prompt(&run, 3, "finish", "follow_up");
    run.wait_for(|record| queue(record) == Some(vec!["finish"]))
        .await;

    run.agent
        .send(json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": { "sessionId": "ses_1" } }))
        .unwrap();
    assert_eq!(run.wait_until_idle().await["stopReason"], "cancelled");
    assert_eq!(run.answer_to(3).await["error"]["code"], CANCELLED);
    run.wait_for(|record| update(record)["status"] == "cancelled")
        .await;
    run.wait_for(|record| {
        record["message"]["method"] == "$/cancel_request"
            && record["message"]["params"]["requestId"] == request["id"]
    })
    .await;
    run.agent.stop().await;
}

#[tokio::test]
async fn replay_comes_before_the_answer() {
    let run = Run::start("acp-v1-replay", Protocol::AcpV1, "fake-opencode.mjs").await;
    let params =
        json!({ "sessionId": "ses_1", "cwd": run.folder, "replayFrom": { "type": "start" } });
    run.request(1, "session/resume", params).await;

    assert_eq!(
        kinds(&run.records()),
        [
            "user_message",
            "tool_call_update completed",
            "agent_message",
            "replay_complete",
            "state_update idle",
        ]
    );
    run.check_causes();
    assert_eq!(run.problems(), Vec::<Value>::new());
    run.agent.stop().await;
}

#[tokio::test]
async fn exit_of_the_agent_ends_the_work_with_an_error() {
    let run = open("acp-v1-exit").await;
    prompt(&run, 2, "exit", "follow_up");
    prompt(&run, 3, "finish", "follow_up");

    let idle = run.wait_until_idle().await;
    assert_eq!(idle["stopReason"], "error");
    assert_eq!(idle["error"]["message"], "The agent exited");
    assert_eq!(
        run.answer_to(3).await["error"]["message"],
        "The agent exited"
    );
    run.wait_for(|record| update(record)["status"] == "cancelled")
        .await;
}
