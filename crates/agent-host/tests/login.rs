//! The login of an agent, with a fake one that has a command for it.

mod common;

use std::{fs, path::Path};

use agent_host::agents::{AgentSpec, Protocol};
use serde_json::{Value, json};

use common::{Run, hosts::until};

const FAKE_AGENT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake-login.mjs");

async fn start(name: &str) -> Run {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::create_dir_all(&folder).unwrap();
    // The run before this one can leave it.
    let _ = fs::remove_file(folder.join("traces"));
    let command = ["node", FAKE_AGENT, folder.to_str().unwrap()];
    Run::start_agent(name, AgentSpec::new("fake", "Fake", Protocol::AcpV2, &command)).await
}

fn traces(run: &Run) -> Vec<String> {
    let traces = fs::read_to_string(run.folder.join("traces")).unwrap_or_default();
    traces.lines().map(str::to_owned).collect()
}

/// The process that the login started and left.
fn page_of(trace: &str) -> &str {
    trace.rsplit(' ').next().unwrap()
}

#[cfg(target_os = "linux")]
fn runs(process: &str) -> bool {
    let state = fs::read_to_string(format!("/proc/{process}/stat")).unwrap_or_default();
    // A process that ended can wait for a parent that asks for its status.
    !state.is_empty() && !state.contains(") Z ")
}

#[cfg(not(target_os = "linux"))]
fn runs(_: &str) -> bool {
    false
}

fn login(method: &str) -> Value {
    json!({ "methodId": method })
}

#[tokio::test]
async fn login_with_a_command_looks_like_every_other_one() {
    let run = start("login-offer").await;
    let hello = run.wait_for(|record| record["message"]["result"]["authMethods"].is_array()).await;
    let hello = &hello["message"]["result"];
    let methods = hello["authMethods"].as_array().unwrap();
    assert_eq!(methods.len(), 4);
    for method in methods {
        assert_eq!((&method["type"], &method["args"], &method["env"]), (&json!("agent"), &Value::Null, &Value::Null));
    }
    assert!(hello["capabilities"]["auth"]["_meta"]["app.circus/secretLogin"].is_object());
}

#[tokio::test]
async fn host_runs_the_login_command() {
    let run = start("login-command").await;
    run.send(1, "auth/login", login("works"));
    assert_eq!(run.answer_to(1).await["result"], json!({}));
    run.wait_for(|record| {
        let message = &record["message"];
        message["method"] == "auth/status_update" && message["params"]["state"] == "authenticated"
    })
    .await;
    run.send(2, "auth/login", login("fails"));
    assert_eq!(run.answer_to(2).await["error"]["code"], -32000);

    let traces = traces(&run);
    assert!(traces[0].starts_with("works browser "), "{traces:?}");
    assert!(!json!(run.records()).to_string().contains("secret-address"));
}

#[tokio::test]
async fn cancelled_login_ends_with_its_processes() {
    let run = start("login-cancel").await;
    run.send("first", "auth/login", login("waits"));
    until("the login", || traces(&run).len() == 1).await;
    let cancel = json!({ "jsonrpc": "2.0", "method": "$/cancel_request", "params": { "requestId": "first" } });
    run.agent.send(cancel).unwrap();
    let is_answer = |record: &Value| record["message"]["id"] == "first" && record["direction"] == "from_agent";
    assert_eq!(run.wait_for(is_answer).await["message"]["error"]["code"], -32800);
    until("the end of the page", || !runs(page_of(&traces(&run)[0]))).await;
}

#[tokio::test]
async fn next_login_takes_the_place_of_the_former_one() {
    let run = start("login-again").await;
    run.send(1, "auth/login", login("waits"));
    until("the login", || traces(&run).len() == 1).await;
    run.send(2, "auth/login", login("works"));
    assert_eq!(run.answer_to(1).await["error"]["code"], -32800);
    assert_eq!(run.answer_to(2).await["result"], json!({}));
}

#[tokio::test]
async fn journal_gets_no_key() {
    let run = start("login-key").await;
    let key = "key-of-the-user";
    let params = json!({ "methodId": "key", "_meta": { "api-key": { "apiKey": key } } });
    run.send(1, "auth/login", params);
    assert_eq!(run.answer_to(1).await["result"], json!({}));

    assert_eq!(traces(&run), [format!("key {}", key.len())]);
    let journal = json!(run.records()).to_string();
    assert!(journal.contains("auth/login") && !journal.contains(key));
}
