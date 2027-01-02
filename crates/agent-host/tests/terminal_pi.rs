//! The terminal of a Pi session, as `circus` uses it: a fake Pi process and a fake Herdr Core.

mod common;

use std::{
    fs,
    mem::ManuallyDrop,
    path::{Path, PathBuf},
};

use agent_host::{CORE_WRITES, agents::Protocol, extensions::Extension, history::Conversation, keeper::Door};
use serde_json::{Value, json};
use tokio::{process::Command, time::timeout};

use common::{
    Run, empty_history,
    hosts::{ESCAPE, Folder, GO, Hosts, OWNER, PATIENCE, until},
    update,
};

/// "Go" in Base64: the first message is the title until the session has a name.
const TITLE: &str = ":title=R28=";

fn hosts(name: &'static str) -> Hosts {
    Hosts::new(name, Protocol::PiRpc, "fake-pi.mjs")
}

async fn open(run: &Run) -> String {
    let opened = run.request(1, "session/new", json!({ "cwd": std::env::temp_dir() })).await;
    opened["sessionId"].as_str().unwrap().to_owned()
}

/// Opens a session in a host that ends. It is a process of its own, because only the end of a process closes all its
/// connections on Windows.
async fn open_and_leave(hosts: &Hosts) -> String {
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "host_that_ends", "--ignored"])
        .env(HOST_THAT_ENDS, hosts.name())
        .env(OWNER, std::process::id().to_string())
        .status()
        .await
        .unwrap();
    assert!(status.success());
    let file = session_file(hosts);
    let session = fs::read_to_string(&file).unwrap();
    fs::remove_file(file).unwrap();
    session
}

const HOST_THAT_ENDS: &str = "CIRCUS_TEST_HOST_THAT_ENDS";

/// The host that ends leaves the name of its session there.
fn session_file(hosts: &Hosts) -> PathBuf {
    hosts.terminals().with_extension("session")
}

#[tokio::test]
#[ignore = "other tests start it"]
async fn host_that_ends() {
    let Ok(name) = std::env::var(HOST_THAT_ENDS) else { return };
    // The other process removes the files.
    let hosts = ManuallyDrop::new(hosts(name.leak()));
    let run = hosts.start(1).await;
    let session = open(&run).await;
    run.agent.leave().await;
    fs::write(session_file(&hosts), session).unwrap();
}

/// Says yes to the question that the fake Pi asks in each turn.
async fn answer(run: &Run) {
    let asked = run.wait_for(|record| record["message"]["method"] == "elicitation/create").await;
    let result = json!({ "action": "accept", "content": { "answer": true } });
    run.agent.send(json!({ "jsonrpc": "2.0", "id": asked["message"]["id"], "result": result })).unwrap();
}

/// The commands of this type that Pi got from this host.
fn commands(run: &Run, kind: &str) -> Vec<Value> {
    let records = run.records().into_iter();
    let sent = records.filter(|record| record["direction"] == "to_agent");
    sent.map(|record| record["native"].clone()).filter(|command| command["type"] == kind).collect()
}

#[tokio::test]
async fn typed_message_is_a_turn_with_text_and_states() {
    let hosts = hosts("typed");
    let run = hosts.start(1).await;
    let session = open(&run).await;

    hosts.type_keys(GO);
    until("the core knows the question", || hosts.states() == ["idle", "working", "blocked"]).await;
    answer(&run).await;
    until("the core knows the end", || hosts.states() == ["idle", "working", "blocked", "working", "idle"]).await;

    let prompts = commands(&run, "prompt");
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0]["message"], "Go");
    assert_eq!(prompts[0]["streamingBehavior"], "steer");
    let screen = hosts.screen();
    for text in [":app=fake", TITLE, "❯ Go\r\n", "• ", "Done\r\n"] {
        assert!(screen.contains(text), "{text:?} in {screen}");
    }
    // Without the file of the message.
    until("the message is forgotten", || hosts.files() == 3).await;

    run.request(2, "session/close", json!({ "sessionId": session })).await;
}

#[tokio::test]
async fn message_of_the_core_is_no_answer_of_the_user_also_for_the_next_host() {
    let (hosts, store) = (hosts("of-core"), empty_history());
    let run = hosts.start_with_history(1, store.clone()).await;
    let session = open(&run).await;
    let ends = |run: &Run, count| run.records().iter().filter(|r| update(r)["stopReason"].is_string()).count() == count;
    let answers = || {
        let of = Conversation { agent: "fake", session: &session };
        let language = "notes".to_owned().try_into().unwrap();
        let messages = store.blocks(of, &language).unwrap().into_iter();
        messages.filter(|message| message.from_user).map(|message| message.text).collect::<Vec<_>>()
    };

    hosts.type_keys("Give a block\r");
    answer(&run).await;
    until("the question is there", || ends(&run, 1)).await;
    hosts.type_keys(&format!("{CORE_WRITES}\x1b[200~just a note\x1b[201~\r"));
    until("Pi has the note", || ends(&run, 2)).await;
    run.agent.save();
    assert_eq!(answers(), Vec::<String>::new());
    hosts.type_keys("just blue\r");
    until("Pi has the answer", || ends(&run, 3)).await;
    run.agent.save();
    assert_eq!(answers(), ["just blue"]);
    run.agent.stop().await;

    let next = hosts.start_with_history(2, store.clone()).await;
    next.resume(&session).await;
    assert_eq!(answers(), ["just blue"]);
    next.agent.stop().await;
}

#[tokio::test]
async fn queued_message_is_work_before_the_turn_starts() {
    let hosts = hosts("queued");
    let run = hosts.start(1).await;
    let session = open(&run).await;

    hosts.type_keys("\x1b[200~Go to the queue\x1b[201~\r");
    answer(&run).await;
    // An idle state in between would end `circus send --wait` too early.
    until("the core knows the end", || hosts.states() == ["idle", "working", "blocked", "working", "idle"]).await;
    run.request(2, "session/close", json!({ "sessionId": session })).await;
}

#[tokio::test]
async fn command_for_the_bridge_is_no_turn() {
    let hosts = hosts("bridge");
    let board = Extension {
        name: "board".to_owned().try_into().unwrap(),
        title: None,
        entries: vec!["test:got".to_owned()],
        instructions: Vec::new(),
        packages: std::collections::BTreeMap::new(),
    };
    let agent = hosts.agent().extended_by(vec![board].into(), Path::new("bridge.js"));
    let run = Run::start_agent("bridge", agent).await;
    let session = open(&run).await;

    // The fake Pi stores each command after its answer.
    run.wait_for(|record| record["message"]["method"] == "_app.circus/entries").await;
    until("the core knows only that the agent waits", || hosts.states() == ["idle"]).await;
    run.request(2, "session/close", json!({ "sessionId": session })).await;
}

#[tokio::test]
async fn message_without_a_host_waits_for_the_next_one() {
    let hosts = hosts("waits");
    let session = open_and_leave(&hosts).await;

    hosts.type_keys(GO);
    until("the message is in a file", || hosts.files() == 4).await;
    until("nobody works on the message", || hosts.states().last().is_some_and(|state| state == "idle")).await;

    let mut door = Door::open(hosts.folder()).unwrap();
    let knock = timeout(PATIENCE, door.next()).await.unwrap();
    assert_eq!(knock.session, session);
    assert_eq!(knock.agent, "fake");

    let second = hosts.start(2).await;
    second.resume(&session).await;
    answer(&second).await;
    second.wait_until_idle().await;
    assert_eq!(commands(&second, "prompt").len(), 1);
    until("the message is forgotten", || hosts.files() == 3).await;
    second.agent.leave().await;

    // The keeper forgot it too, so the next host does not get it again.
    let third = hosts.start(3).await;
    third.resume(&session).await;
    third.request(2, "session/close", json!({ "sessionId": session })).await;
    assert_eq!(commands(&third, "prompt").len(), 0);
}

#[tokio::test]
async fn message_survives_the_end_of_the_agent() {
    let hosts = hosts("survives");
    let session = open_and_leave(&hosts).await;
    until("the core can start the keeper again", || hosts.recovers()).await;

    hosts.type_keys(GO);
    until("the message is in a file", || hosts.files() == 4).await;
    hosts.crash_agent();
    until("the end is final for the core", || !hosts.recovers()).await;

    let mut door = Door::open(hosts.folder()).unwrap();
    let knock = timeout(PATIENCE, door.next()).await.unwrap();
    assert_eq!(knock.session, session);

    let second = hosts.start(2).await;
    second.resume(&session).await;
    answer(&second).await;
    second.wait_until_idle().await;
    assert_eq!(commands(&second, "prompt").len(), 1);
    second.request(2, "session/close", json!({ "sessionId": session })).await;
}

#[tokio::test]
async fn message_calls_a_host_that_did_not_open_the_session() {
    let hosts = hosts("calls");
    let session = open_and_leave(&hosts).await;

    let mut door = Door::open(hosts.folder()).unwrap();
    hosts.type_keys(GO);
    let knock = timeout(PATIENCE, door.next()).await.unwrap();
    assert_eq!(knock.session, session);
    // `circus send --wait` must not take the old state for the end of the turn.
    until("the message is on its way", || hosts.states().last().is_some_and(|state| state == "working")).await;
}

#[tokio::test]
async fn session_wakes_without_a_host_and_for_one() {
    let hosts = hosts("wakes");
    let session = open_and_leave(&hosts).await;

    // The keeper tells the core how to start it again after the session opened, not before the answer.
    until("the core can start the keeper again", || hosts.recovers()).await;
    hosts.core("sleep");
    assert!(hosts.has_terminal());
    hosts.core("wake");
    until("the keeper runs again", || hosts.starts() == 2).await;
    let second = hosts.start(2).await;
    second.resume(&session).await;
    second.agent.leave().await;

    hosts.core("sleep");
    let third = hosts.start(3).await;
    third.resume(&session).await;
    third.work(&session).await;
    assert_eq!(hosts.starts(), 3, "the terminal is the same");
    third.request(3, "session/close", json!({ "sessionId": session })).await;
    third.wait_for(|_| hosts.files() == 0).await;
}

#[tokio::test]
async fn turn_that_begins_while_the_core_stops_the_keeper_still_counts_as_work() {
    let (hosts, folder) = (hosts("cut-turn"), Folder::new("cut-turn"));
    let run = hosts.start(1).await;
    run.request(1, "session/new", json!({ "cwd": folder.0 })).await;
    until("the core knows the state", || hosts.states() == ["idle"]).await;
    until("the core can start the keeper again", || hosts.recovers()).await;

    folder.write("works-at-its-end");
    hosts.core("sleep");
    assert_eq!(hosts.states(), ["idle", "working"]);
}

#[cfg(unix)]
#[tokio::test]
async fn cut_turn_still_counts_as_work_if_the_agent_ends_before_the_keeper() {
    let (hosts, folder) = (hosts("cut-first"), Folder::new("cut-first"));
    let run = hosts.start(1).await;
    run.request(1, "session/new", json!({ "cwd": folder.0 })).await;
    until("the core knows the state", || hosts.states() == ["idle"]).await;
    until("the core can start the keeper again", || hosts.recovers()).await;

    folder.write("works-at-its-end");
    hosts.sleep_agent_first();
    assert_eq!(hosts.states(), ["idle", "working"]);
}

#[tokio::test]
async fn sleeping_session_can_be_closed() {
    let hosts = hosts("asleep");
    let run = hosts.start(1).await;
    let session = open(&run).await;
    run.agent.leave().await;
    hosts.core("sleep");

    let next = hosts.start(2).await;
    next.request(1, "session/close", json!({ "sessionId": session })).await;
    assert_eq!(hosts.files(), 0);
    assert!(!hosts.has_terminal());
}

#[tokio::test]
async fn escape_stops_the_turn_and_keeps_the_agent() {
    let hosts = hosts("escape");
    let run = hosts.start(1).await;
    let session = open(&run).await;
    hosts.type_keys(ESCAPE);
    hosts.type_keys(GO);
    until("Pi asks", || hosts.states().last().is_some_and(|state| state == "blocked")).await;
    assert!(commands(&run, "abort").is_empty(), "nothing to stop yet");

    hosts.type_keys(ESCAPE);
    let stopped = run.wait_until_idle().await;
    assert_eq!(stopped["stopReason"], "cancelled");
    until("the core knows the end", || hosts.states().last().is_some_and(|state| state == "idle")).await;

    // The next message works.
    hosts.type_keys(GO);
    run.wait_for(|_| commands(&run, "prompt").len() == 2).await;
    let is_running = |record: &Value| update(record)["state"] == "running";
    run.wait_for(is_running).await;
    run.request(2, "session/close", json!({ "sessionId": session })).await;
}
