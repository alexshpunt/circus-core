//! The terminal of a session of an ACP agent, as `circus` uses it. What it shares with Pi is in `terminal_pi.rs`.

mod common;

use std::path::Path;

use agent_host::{agents::Protocol, keeper::Door};
use serde_json::{Value, json};
use tokio::time::timeout;

use common::{
    Run,
    hosts::{ESCAPE, Folder, GO, Hosts, PATIENCE, until},
    update,
};

const CODEX: (Protocol, &str) = (Protocol::AcpV2, "fake-codex.mjs");
const OPENCODE: (Protocol, &str) = (Protocol::AcpV1, "fake-opencode.mjs");
/// "Go" and "ask" in Base64.
const TITLE: &str = ":title=R28=";
const ASK_TITLE: &str = ":title=YXNr";

fn hosts(name: &'static str, (protocol, script): (Protocol, &'static str)) -> Hosts {
    Hosts::new(name, protocol, script)
}

fn typed(text: &str) -> String {
    GO.replace("Go", text)
}

async fn open(run: &Run) -> String {
    open_in(run, &std::env::temp_dir()).await
}

async fn open_in(run: &Run, folder: &Path) -> String {
    let params = json!({ "cwd": folder });
    let opened = run.request(1, "session/new", params).await;
    opened["sessionId"].as_str().unwrap().to_owned()
}

async fn close(run: &Run, session: &str) {
    run.request(9, "session/close", json!({ "sessionId": session })).await;
}

fn is_permission(record: &Value) -> bool {
    record["message"]["method"] == "session/request_permission"
}

/// Allows what the agent asks for.
async fn allow(run: &Run) {
    let asked = run.wait_for(is_permission).await;
    let result = json!({ "outcome": { "outcome": "selected", "optionId": "once" } });
    run.agent.send(json!({ "jsonrpc": "2.0", "id": asked["message"]["id"], "result": result })).unwrap();
}

/// How often the interface saw this message of the user.
fn messages(run: &Run, text: &str) -> usize {
    let records = run.records();
    let updates = records.iter().map(update);
    updates
        .filter(|update| update["sessionUpdate"] == "user_message")
        .filter(|update| update["content"][0]["text"] == text)
        .count()
}

#[tokio::test]
async fn typed_message_is_a_turn_with_text_and_states() {
    let hosts = hosts("acp-typed", OPENCODE);
    let run = hosts.start(1).await;
    let session = open(&run).await;

    hosts.type_keys(&typed("ask"));
    until("the core knows the question", || hosts.states() == ["idle", "working", "blocked"]).await;
    allow(&run).await;
    until("the core knows the end", || hosts.states() == ["idle", "working", "blocked", "working", "idle"]).await;

    assert_eq!(messages(&run, "ask"), 1);
    let screen = hosts.screen();
    for text in [":app=fake", ASK_TITLE, "❯ ask\r\n", "• write\r\n", "Done\r\n"] {
        assert!(screen.contains(text), "{text:?} in {screen}");
    }
    until("the message is forgotten", || hosts.files() == 3).await;
    close(&run, &session).await;
}

#[tokio::test]
async fn escape_stops_the_turn_and_keeps_the_agent() {
    let hosts = hosts("acp-escape", OPENCODE);
    let run = hosts.start(1).await;
    let session = open(&run).await;
    hosts.type_keys(&typed("ask"));
    run.wait_for(is_permission).await;

    hosts.type_keys(ESCAPE);
    let stopped = run.wait_until_idle().await;
    assert_eq!(stopped["stopReason"], "cancelled");
    until("the core knows the end", || hosts.states().last().is_some_and(|state| state == "idle")).await;
    hosts.type_keys(&typed("finish"));
    run.wait_for(|_| messages(&run, "finish") == 1).await;
    close(&run, &session).await;
}

/// A chat sleeps, and a message in its terminal brings the host and the agent back.
#[tokio::test]
async fn sleeping_session_keeps_its_name_and_wakes_for_a_message() {
    let hosts = hosts("acp-wakes", OPENCODE);
    let first = hosts.start(1).await;
    let session = open(&first).await;
    assert!(!hosts.recovers(), "nothing is stored yet");
    hosts.type_keys(&typed("finish"));
    first.wait_for(|_| messages(&first, "finish") == 1).await;
    first.wait_until_idle().await;
    until("the core can start the keeper again", || hosts.recovers()).await;
    first.agent.leave().await;

    hosts.core("sleep");
    hosts.core("wake");
    until("the keeper runs again", || hosts.starts() == 2).await;
    let mut door = Door::open(hosts.folder()).unwrap();
    hosts.type_keys(GO);
    let knock = timeout(PATIENCE, door.next()).await.unwrap();
    assert_eq!(knock.session, session);
    // The keeper tells its state and title a moment after it started.
    let has_name = || hosts.screen().rsplit("\x1b[?2004h").next().unwrap().contains(":title=ZmluaXNo");
    until("the core knows the name again", has_name).await;

    let second = hosts.start(2).await;
    let params = json!({
        "sessionId": session,
        "cwd": std::env::temp_dir(),
        "replayFrom": { "type": "start" },
    });
    second.request(1, "session/resume", params).await;
    second.wait_for(|_| messages(&second, "Go") == 1).await;
    until("the message is forgotten", || hosts.files() == 3).await;
    // The terminal has the text from before, so the replay is not in it again.
    assert_eq!(hosts.screen().matches("❯ finish").count(), 1);
    close(&second, &session).await;
    second.wait_for(|_| hosts.files() == 0).await;
}

/// Starts work that goes on after the file `go-on` appears, and sends "Go" into it.
async fn send_into_work(hosts: &Hosts, run: &Run, folder: &Folder) -> String {
    let session = open_in(run, &folder.0).await;
    hosts.type_keys(&typed("alone"));
    run.wait_for(|record| update(record)["sessionUpdate"] == "agent_message_chunk").await;
    hosts.type_keys(GO);
    run.wait_for(is_go).await;
    session
}

fn is_go(record: &Value) -> bool {
    record["message"]["params"]["prompt"][0]["text"] == "Go"
}

#[tokio::test]
async fn message_that_waits_in_the_agent_is_not_sent_twice() {
    let (hosts, folder) = (hosts("acp-once", CODEX), Folder::new("acp-once"));
    let first = hosts.start(1).await;
    let session = send_into_work(&hosts, &first, &folder).await;
    first.agent.leave().await;

    let second = hosts.start(2).await;
    let params = json!({ "sessionId": session, "cwd": folder.0 });
    second.request(1, "session/resume", params).await;
    second.wait_for(is_go).await;
    folder.write("go-on");
    until("the message is forgotten", || hosts.files() == 3).await;
    // The answer to a second message would come before this one.
    close(&second, &session).await;
    assert_eq!(messages(&second, "Go"), 1);
}

#[tokio::test]
async fn new_session_has_its_own_name_for_the_core() {
    let hosts = hosts("acp-named", CODEX);
    let run = hosts.start(1).await;
    let session = open(&run).await;

    hosts.type_keys(GO);
    until("the core knows the work", || hosts.states() == ["idle", "working"]).await;
    // The message waits for the host first. The name comes with its answer.
    until("the core knows the name", || hosts.screen().contains(TITLE)).await;
    // The screen and the journal are not in step: the record can come later.
    until("the interface sees the message", || messages(&run, "Go") > 0).await;
    assert_eq!(messages(&run, "Go"), 1);
    until("the core can start the keeper again", || hosts.recovers()).await;
    assert!(hosts.recovery().contains(&session));
    close(&run, &session).await;
}
