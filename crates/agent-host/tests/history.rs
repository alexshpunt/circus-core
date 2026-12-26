//! Our own history of a conversation, also of one that the agent forgot.

mod common;

use std::{net::SocketAddr, path::Path, sync::Arc};

use circus_host::{
    agents::Protocol,
    history::Recorder,
    journal::{AgentLog, Journal},
    schema::Schema,
    server::{Host, router},
    summaries::SettingsFile,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

use common::{Run, empty_history, fake_agent, records, update};

const SESSION: &str = "0197-forgotten";

fn start_recorder(name: &str, has_dated_replays: bool) -> Arc<Recorder> {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let log = AgentLog::new("fake", Arc::new(Journal::create(&folder).unwrap()));
    let recorder = Recorder::new("fake", empty_history(), log, has_dated_replays);
    Arc::new(recorder)
}

fn replay_request(id: u64) -> Value {
    let params = json!({ "sessionId": SESSION, "replayFrom": { "type": "start" } });
    json!({ "id": id, "method": "session/resume", "params": params })
}

fn chunk(text: &str) -> Value {
    let content = json!({ "type": "text", "text": text });
    let update =
        json!({ "sessionUpdate": "agent_message_chunk", "messageId": "a1", "content": content });
    json!({ "method": "session/update", "params": { "sessionId": SESSION, "update": update } })
}

/// Two windows open the chat, and the agent said something while no host was there.
#[test]
fn second_request_for_a_replay_keeps_what_the_first_one_got() {
    let recorder = start_recorder("history-two-windows", false);
    recorder.sent(&replay_request(1));
    recorder.take_past(&chunk("One "));
    recorder.sent(&replay_request(2));
    assert_eq!(recorder.take(&chunk("two")), Some(Vec::new()));
    let told = recorder.take(&json!({ "id": 1, "result": {} })).unwrap();
    let content = &told[0]["params"]["update"]["content"];
    assert_eq!(text(&content[0]["text"]), "One two", "{told:#?}");
}

/// The host loses the agent during a replay, and the request gets its error only after that.
#[tokio::test]
async fn text_from_a_broken_replay_is_stored_once() {
    let recorder = start_recorder("history-broken-replay", true);
    recorder.sent(&replay_request(1));
    recorder.take(&chunk("One "));
    recorder.session_ended(SESSION);
    recorder.take(&json!({ "id": 1, "error": { "message": "The agent exited" } }));

    // The next process tells the message again from its beginning.
    recorder.sent(&replay_request(2));
    recorder.take(&chunk("One "));
    recorder.take(&chunk("two"));
    recorder.take(&json!({ "id": 2, "result": {} }));
    let stored = recorder.page(SESSION, None).unwrap().updates;
    let blocks = stored[0]["content"].as_array().unwrap();
    let answer: String = blocks.iter().map(|block| text(&block["text"])).collect();
    assert_eq!((stored.len(), answer.as_str()), (1, "One two"));
}

#[tokio::test]
async fn conversation_that_the_agent_forgot_is_still_there() {
    let store = empty_history();
    let start = |name| {
        let agent = fake_agent(Protocol::PiRpc, "fake-pi.mjs");
        Run::start_with_history(name, agent, store.clone())
    };

    let first = start("history-first").await;
    first.resume(SESSION).await;
    first.work(SESSION).await;
    first.agent.stop().await;

    let second = start("history-second").await;
    second.resume(SESSION).await;
    let records = second.records();
    let told: Vec<_> = records
        .iter()
        .map(update)
        .filter(|update| !update["_meta"]["app.circus/time"].is_null())
        .map(|update| {
            (
                text(&update["sessionUpdate"]),
                text(&update["content"][0]["text"]),
            )
        })
        .collect();
    assert_eq!(
        told,
        [
            ("user_message", "Go"),
            ("agent_thought", "Hm"),
            ("tool_call_update", ""),
            ("agent_message", "Done"),
        ]
    );

    let call = records
        .iter()
        .map(update)
        .find(|update| update["toolCallId"] == "t1")
        .unwrap();
    assert_eq!(call["status"], "completed");
    assert_eq!(call["rawInput"], json!({ "path": "a.txt" }));
    assert_eq!(call["_meta"]["app.circus/durationMs"], 4);
    assert!(call["_meta"]["app.circus/inputChunk"].is_null());

    let complete = records
        .iter()
        .map(update)
        .find(|update| update["sessionUpdate"] == "replay_complete")
        .unwrap();
    assert_eq!(
        complete["_meta"],
        json!({ "app.circus/history": { "before": null } })
    );

    let older = second
        .agent
        .page(SESSION, Some("messageId/a400/0"))
        .unwrap();
    assert_eq!(older.updates.len(), 3);
    assert_eq!(older.before, None);

    second.check_causes();
    assert!(second.problems().is_empty(), "{:#?}", second.problems());
    second.agent.stop().await;
}

#[tokio::test]
async fn page_comes_without_the_agent() {
    let store = empty_history();
    let agent = fake_agent(Protocol::PiRpc, "fake-pi.mjs");
    let run = Run::start_with_history("history-asleep", agent, store.clone()).await;
    run.resume(SESSION).await;
    run.work(SESSION).await;
    run.agent.stop().await;

    // It would start for a message only.
    let mut broken = fake_agent(Protocol::PiRpc, "fake-pi.mjs");
    broken.command = vec!["circus-no-such-program".to_owned()];
    let folder = run.folder.join("host");
    let journal = Arc::new(Journal::create(&folder).unwrap());
    let settings = Arc::new(SettingsFile::open(&folder.join("settings.json")).unwrap());
    let schema = Arc::new(Schema::pinned());
    let host = Host::new(vec![broken], journal.clone(), schema, store, settings);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router(Arc::new(host))).await });

    let page = post(
        address,
        "/agents/fake/history",
        &json!({ "session": SESSION }),
    )
    .await;
    let told: Vec<_> = page["updates"].as_array().unwrap().iter().collect();
    assert_eq!(told.len(), 4);
    assert_eq!(told[3]["content"][0]["text"], "Done");
    assert_eq!(page["before"], Value::Null);

    let unknown = post(
        address,
        "/agents/fake/history",
        &json!({ "session": "none" }),
    )
    .await;
    assert_eq!(unknown["updates"], json!([]));
    assert_eq!(records(&journal), Vec::<Value>::new());
}

async fn post(address: SocketAddr, path: &str, body: &Value) -> Value {
    let body = body.to_string();
    let mut connection = TcpStream::connect(address).await.unwrap();
    let request = format!(
        "POST {path} HTTP/1.1\r\nhost: circus\r\nconnection: close\r\n\
        content-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    connection.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    connection.read_to_string(&mut answer).await.unwrap();
    let (_, body) = answer.split_once("\r\n\r\n").unwrap();
    serde_json::from_str(body).unwrap()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}
