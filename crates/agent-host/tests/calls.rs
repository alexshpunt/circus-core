//! The calls of a script, from the tool that runs it.

mod common;

use std::{path::Path, sync::Arc};

use agent_host::{
    agents::Protocol,
    extensions::Extensions,
    history::{Recorder, Script, Store},
    journal::{AgentLog, Journal},
    schema::Schema,
    server::Host,
    summaries::SettingsFile,
};
use serde_json::{Value, json};

use common::{ask, empty_history, exchange, fake_agent, hosts::until, records, serve, update};

const SESSION: &str = "ses_1";
const PARENT: &str = "/_meta/app.circus~1parentToolCallId";

/// A script reports its command to a chat, also after the interface opened the chat again.
#[tokio::test]
async fn call_of_a_script_stands_in_the_call_that_runs_it() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("calls");
    let journal = Arc::new(Journal::create(&folder).unwrap());
    let settings = Arc::new(SettingsFile::open(&folder.join("settings.json")).unwrap());
    let agents = vec![fake_agent(Protocol::AcpV1, "fake-opencode.mjs")];
    let schema = Arc::new(Schema::pinned());
    let host = Host::new(agents, Extensions::default(), journal.clone(), schema, empty_history(), settings);
    let address = serve(host).await;
    let send = async |id: u64, method: &str, params: Value| {
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        ask(address, "POST", "/agents/fake/messages", &message.to_string()).await;
        let is_answer = |record: &Value| record["message"]["id"] == id && !record["message"]["result"].is_null();
        until("the answer", || records(&journal).iter().any(is_answer)).await;
    };
    let show = async |parent: &str, call: Value| {
        let body = json!({ "folder": "/work", "script": { "call": parent }, "call": call });
        exchange(address, "POST", "/calls", "", &body.to_string()).await
    };
    // The IDs of the shown calls in their order, with their outer calls and states.
    let shown = |from: usize| -> Vec<Value> {
        let records = records(&journal);
        let calls = records[from..].iter().map(update).filter(|update| update["toolCallId"].is_string());
        calls.map(|call| json!([call["toolCallId"], call.pointer(PARENT), call["status"]])).collect()
    };
    let started = json!({
        "id": "s1/1", "name": "bash", "input": { "command": "make" }, "status": "in_progress",
        "startedAt": "2026-01-01T10:00:00.000Z",
    });
    let mut ended = started.clone();
    ended["status"] = "failed".into();
    ended["durationMs"] = 40.into();
    ended["result"] = json!({ "content": [{ "type": "text", "text": "No rule" }], "details": { "output": "No rule", "exitCode": 2 } });

    let early = show("t1", started.clone()).await;
    assert!(early.starts_with("HTTP/1.1 409"), "{early}");

    send(1, "session/new", json!({ "cwd": folder, "mcpServers": [] })).await;
    let prompt = json!({ "sessionId": SESSION, "prompt": [{ "type": "text", "text": "finish" }] });
    send(2, "session/prompt", prompt).await;
    // The host answers a prompt itself, so the call of the agent can come later.
    let has_ended = |record: &Value| update(record)["toolCallId"] == "t1" && update(record)["status"] == "completed";
    until("the end of the call", || records(&journal).iter().any(has_ended)).await;
    let unknown = show("t9", started.clone()).await;
    assert!(unknown.starts_with("HTTP/1.1 409"), "{unknown}");
    let before = records(&journal).len();
    for call in [&started, &ended] {
        let answer = show("t1", call.clone()).await;
        assert!(answer.ends_with(r#"{"call":"t1"}"#), "{answer}");
    }
    assert_eq!(shown(before), [json!(["s1/1", "t1", "in_progress"]), json!(["s1/1", "t1", "failed"])]);

    let before = records(&journal).len();
    let again = json!({ "sessionId": SESSION, "cwd": folder, "replayFrom": { "type": "start" } });
    send(3, "session/resume", again).await;
    assert_eq!(shown(before), [json!(["t1", null, "completed"]), json!(["s1/1", "t1", "failed"])]);
    let records = records(&journal);
    let call = records.iter().rev().map(update).find(|update| update["toolCallId"] == "s1/1").unwrap();
    assert_eq!(call["title"], "make");
    assert_eq!(call["rawOutput"], json!({ "output": "No rule", "exitCode": 2 }));
    assert_eq!(call["_meta"]["app.circus/durationMs"], 40);
    assert_eq!(call["_meta"]["app.circus/time"], "2026-01-01T10:00:00.000Z");
}

/// A command that a script left in the background ends: while the agent works, after its turn, and after its process.
#[tokio::test]
async fn notice_reaches_the_agent_of_an_open_chat() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("notices");
    let journal = Arc::new(Journal::create(&folder).unwrap());
    let settings = Arc::new(SettingsFile::open(&folder.join("settings.json")).unwrap());
    let agents = vec![fake_agent(Protocol::AcpV1, "fake-opencode.mjs")];
    let schema = Arc::new(Schema::pinned());
    let host = Host::new(agents, Extensions::default(), journal.clone(), schema, empty_history(), settings);
    let address = serve(host).await;
    let send = async |id: u64, method: &str, params: Value| {
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        ask(address, "POST", "/agents/fake/messages", &message.to_string()).await;
    };
    let prompt = |text: &str| json!({ "sessionId": SESSION, "prompt": [{ "type": "text", "text": text }] });
    let notice = async |script: Value, text: &str| {
        let body = json!({ "script": script, "text": text });
        let answer = exchange(address, "POST", "/notices", "", &body.to_string()).await;
        answer.split(' ').nth(1).unwrap().parse::<u16>().unwrap()
    };
    // What the agent itself got, in its own protocol: the method and the text.
    let given = || -> Vec<(String, String)> {
        let records = records(&journal);
        let native = records.iter().map(|record| &record["native"]);
        let notices = native.filter_map(|message| {
            let text = message["params"]["prompt"][0]["text"].as_str().filter(|text| text.starts_with("<circus"))?;
            Some((message["method"].as_str()?.to_owned(), text.to_owned()))
        });
        notices.collect()
    };
    let is_answered = |id: u64| {
        records(&journal).iter().any(|record| record["message"]["id"] == id && !record["message"]["result"].is_null())
    };
    let states = |state: &str| records(&journal).iter().filter(|record| update(record)["state"] == state).count();
    let call = json!({ "call": "t1" });
    let in_session = json!({ "session": SESSION, "code": "await bash('make')" });

    assert_eq!(notice(call.clone(), "early").await, 409);
    send(1, "session/new", json!({ "cwd": folder, "mcpServers": [] })).await;
    until("the session", || is_answered(1)).await;

    send(2, "session/prompt", prompt("ask")).await;
    until("the call", || records(&journal).iter().any(|record| update(record)["toolCallId"] == "t1")).await;
    assert_eq!(notice(json!({ "call": "t9" }), "of another chat").await, 409);
    assert_eq!(notice(call.clone(), "make ended\n").await, 202);
    until("the steering", || given().len() == 1).await;
    let text = |text: &str| format!("<circus from=\"Codemode\">{text}</circus>");
    assert_eq!(given()[0], ("_session/steering".to_owned(), text("make ended")));

    let idle = states("idle");
    let stop = json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": { "sessionId": SESSION } });
    ask(address, "POST", "/agents/fake/messages", &stop.to_string()).await;
    until("the end of the turn", || states("idle") > idle).await;
    assert_eq!(notice(in_session.clone(), "test ended").await, 202);
    until("the new turn", || given().len() == 2).await;
    assert_eq!(given()[1], ("session/prompt".to_owned(), text("test ended")));

    let idle = states("idle");
    ask(address, "POST", "/agents/fake/messages", &stop.to_string()).await;
    until("the end of the new turn", || states("idle") > idle).await;
    send(3, "session/close", json!({ "sessionId": SESSION })).await;
    until("the end of the session", || is_answered(3)).await;
    for script in [call, in_session] {
        assert_eq!(notice(script, "too late").await, 409);
    }
    assert_eq!(given().len(), 2);
}

fn recorder(name: &str, store: Arc<Store>) -> Arc<Recorder> {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let log = AgentLog::new("fake", Arc::new(Journal::create(&folder).unwrap()));
    Arc::new(Recorder::new("fake", store, log, false))
}

fn tell(recorder: &Arc<Recorder>, update: Value) {
    recorder.take(&json!({ "method": "session/update", "params": { "sessionId": SESSION, "update": update } }));
}

fn outer(id: &str) -> Value {
    json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "rawInput": { "code": "await bash('make')" } })
}

fn inner(id: &str, status: &str) -> Value {
    json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "name": "bash", "status": status })
}

#[tokio::test]
async fn scripts_with_the_same_code_have_their_own_calls() {
    let recorder = recorder("calls-same-code", empty_history());
    let script = Script::Code { session: SESSION.to_owned(), code: "await bash('make')".to_owned() };
    let parent = |id: &str| recorder.take_inner(&script, &inner(id, "completed")).map(|(parent, _)| parent);
    assert_eq!(parent("s1/1"), None);
    tell(&recorder, outer("t1"));
    assert_eq!(parent("s1/1").as_deref(), Some("t1"));
    // The agent did not tell its second call yet.
    assert_eq!(parent("s2/1"), None);
    tell(&recorder, outer("t2"));
    assert_eq!(parent("s2/1").as_deref(), Some("t2"));
    assert_eq!(parent("s1/2").as_deref(), Some("t1"));
}

/// The host restarts while a script runs. The script tells its call again as soon as a window opens the chat.
#[tokio::test]
async fn next_host_continues_a_script() {
    let store = empty_history();
    let script = Script::Call { call: "t1".to_owned() };
    let first = recorder("calls-first-host", store.clone());
    tell(&first, outer("t1"));
    assert!(first.take_inner(&script, &inner("s1/1", "in_progress")).is_some());
    first.save();

    let next = recorder("calls-next-host", store);
    assert!(next.take_inner(&script, &inner("s1/1", "completed")).is_none());
    let params = json!({ "sessionId": SESSION, "replayFrom": { "type": "start" } });
    next.sent(&json!({ "id": 1, "method": "session/resume", "params": params }));
    tell(&next, outer("t1"));
    // The interface does not have the outer call before the end of the replay.
    assert!(next.take_inner(&script, &inner("s1/1", "completed")).is_none());
    next.take(&json!({ "id": 1, "result": {} }));
    assert!(next.take_inner(&script, &inner("s1/1", "completed")).is_some());

    let updates = next.page(SESSION, None).unwrap().updates;
    let calls: Vec<_> = updates.iter().map(|call| json!([call["toolCallId"], call["status"]])).collect();
    assert_eq!(calls, [json!(["t1", null]), json!(["s1/1", "completed"])]);
}
