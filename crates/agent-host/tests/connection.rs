mod common;

use std::{path::Path, sync::Arc, time::Duration};

use agent_host::{
    agents::{AgentSpec, Protocol},
    connection::Connection,
    history::Store,
    journal::Journal,
    schema::Schema,
    summaries::SettingsFile,
};
use serde_json::{Value, json};
use tokio::time::{Instant, timeout};

use common::records;

const FAKE_AGENT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake-agent.mjs");
const PATIENCE: Duration = Duration::from_secs(15);

struct Fixture {
    journal: Arc<Journal>,
    started: anyhow::Result<Arc<Connection>>,
}

async fn start(behavior: &str) -> Fixture {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(behavior);
    let journal = Arc::new(Journal::create(&folder).unwrap());
    let agent = AgentSpec::new("fake", "Fake", Protocol::AcpV2, &["node", FAKE_AGENT, behavior]);
    let store = Arc::new(Store::open(Path::new(":memory:")).unwrap());
    let settings = Arc::new(SettingsFile::open(&folder.join("settings.json")).unwrap());
    let schema = Arc::new(Schema::pinned());
    let started = Connection::start(agent, journal.clone(), schema, store, settings).await;
    Fixture { journal, started }
}

async fn wait_for(journal: &Journal, matches: impl Fn(&Value) -> bool) -> Value {
    let mut lines = journal.read_after(0);
    let search = async {
        loop {
            let line = lines.next().await.unwrap().unwrap();
            let record = serde_json::from_str(&line.json).unwrap();
            if matches(&record) {
                return record;
            }
        }
    };
    timeout(PATIENCE, search).await.expect("the record arrives")
}

#[tokio::test]
async fn agent_learns_that_it_can_suggest_the_next_message() {
    let Fixture { journal, started } = start("suggests").await;
    let agent = started.unwrap();
    agent
        .send(json!({ "jsonrpc": "2.0", "id": 6, "method": "session/new", "params": { "cwd": std::env::temp_dir() } }))
        .unwrap();
    wait_for(&journal, |record| record["message"]["result"]["sessionId"] == "s1").await;
    let prompt = json!({ "sessionId": "s1", "prompt": [{ "type": "text", "text": "Hi" }] });
    agent.send(json!({ "jsonrpc": "2.0", "id": 7, "method": "session/prompt", "params": prompt })).unwrap();
    let told = wait_for(&journal, |record| {
        record["message"]["params"]["update"]["sessionUpdate"] == "prompt_suggestions_update"
    })
    .await;
    assert!(told.get("problems").is_none(), "{told}");
    agent.stop().await;
}

#[tokio::test]
async fn journal_holds_both_directions_and_the_schema_problems() {
    let Fixture { journal, started } = start("answers").await;
    let agent = started.unwrap();

    agent
        .send(json!({ "jsonrpc": "2.0", "id": 6, "method": "session/new", "params": { "cwd": std::env::temp_dir() } }))
        .unwrap();
    wait_for(&journal, |record| record["message"]["result"]["sessionId"] == "s1").await;
    let prompt = json!({ "sessionId": "s1", "prompt": [{ "type": "text", "text": "Hi" }] });
    agent.send(json!({ "jsonrpc": "2.0", "id": 7, "method": "session/prompt", "params": prompt })).unwrap();
    let answer = wait_for(&journal, |record| record["message"]["id"] == 7 && record["direction"] == "from_agent").await;
    assert_eq!(answer["message"]["result"]["messageId"], "u1");

    let records = records(&journal);
    let sequence: Vec<_> = records.iter().map(|record| record["seq"].as_u64().unwrap()).collect();
    assert_eq!(sequence, (1..=records.len() as u64).collect::<Vec<_>>());

    let broken: Vec<_> = records.iter().filter(|record| record.get("problems").is_some()).collect();
    assert_eq!(broken.len(), 1, "{broken:#?}");
    assert_eq!(broken[0]["message"]["params"]["update"]["content"]["text"], "No message ID");

    agent.stop().await;
    let last = common::records(&journal).pop().unwrap();
    assert!(last["text"].as_str().unwrap().contains("Exited"));
}

#[tokio::test]
async fn limits_come_from_a_process_with_a_session() {
    let Fixture { journal, started } = start("limits").await;
    let agent = started.unwrap();
    let ask = async |id: u64, method: &str, params: Value| {
        agent.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).unwrap();
        let answers = |record: &Value| record["message"]["id"] == id && record["direction"] == "from_agent";
        wait_for(&journal, answers).await["message"]["result"].clone()
    };

    assert_eq!(ask(6, "quota/status", json!({})).await["pools"], json!([]));
    ask(7, "session/new", json!({ "cwd": std::env::temp_dir() })).await;
    assert_eq!(ask(8, "quota/status", json!({})).await["pools"][0]["poolId"], "plan");
    agent.stop().await;
}

#[tokio::test]
async fn agent_with_another_protocol_version_is_refused() {
    let Fixture { started, .. } = start("version-1").await;
    let error = started.err().expect("version 1 needs a converter");
    assert_eq!(error.to_string(), "Fake speaks ACP version 1, not 2");
}

#[tokio::test]
async fn agent_that_ignores_the_stop_is_killed() {
    let Fixture { started, .. } = start("ignores-stop").await;
    let agent = started.unwrap();

    let asked = Instant::now();
    timeout(PATIENCE, agent.stop()).await.expect("the process ends");
    assert!(asked.elapsed() >= Duration::from_secs(5));
    assert!(!agent.is_alive());
}
