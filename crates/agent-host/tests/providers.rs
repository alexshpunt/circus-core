//! The providers of Pi and OpenCode and their logins, with stand-ins for both.

#![cfg(unix)]

mod common;

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use agent_host::agents::{AgentSpec, Protocol};
use axum::{
    Json, Router,
    extract::{Path as Segment, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get, post},
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use common::{Run, hosts::until};

const FAKE_PI: &str = include_str!("fake-pi-package.mjs");
const LIST: &str = "_app.circus/providers/list";
const LOGIN: &str = "_app.circus/providers/login";
const ANSWER: &str = "_app.circus/providers/answer";
const LOGOUT: &str = "_app.circus/providers/logout";
const QUESTION: &str = "_app.circus/providers/question";
const PASSWORD: &str = "service-password";

/// An empty folder for the stand-in of this test.
fn folder_of(name: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

fn program(path: &Path, script: &str) -> String {
    fs::write(path, format!("#!/usr/bin/env node\n{script}")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    path.to_str().unwrap().to_owned()
}

async fn start_pi(name: &str) -> Run {
    let folder = folder_of(&format!("{name}-pi"));
    fs::create_dir_all(folder.join("dist")).unwrap();
    fs::write(folder.join("package.json"), r#"{"type":"module"}"#).unwrap();
    fs::write(folder.join("dist/index.js"), FAKE_PI).unwrap();
    let pi = program(&folder.join("pi.js"), "");
    Run::start_agent(name, AgentSpec::new("pi", "Pi", Protocol::PiRpc, &[&pi])).await
}

/// The question of the login with this number and of this type.
async fn question(run: &Run, login: u64, kind: &str) -> Value {
    let record = run
        .wait_for(|record| {
            let message = &record["message"];
            let params = &message["params"];
            message["method"] == QUESTION && params["requestId"] == login && params["question"]["type"] == kind
        })
        .await;
    record["message"]["params"]["question"].clone()
}

fn login(provider: &str, way: &str) -> Value {
    json!({ "provider": provider, "way": way })
}

fn answer(login: u64, value: &str) -> Value {
    json!({ "requestId": login, "value": value })
}

async fn providers(run: &Run, id: u64) -> Value {
    run.send(id, LIST, json!({}));
    let answer = run.answer_to(id).await;
    assert!(answer["error"].is_null(), "{answer}");
    answer["result"]["providers"].clone()
}

#[tokio::test]
async fn pi_logs_in_with_a_key_and_out_again() {
    let run = start_pi("providers-pi-key").await;
    let hello = run.wait_for(|record| record["message"]["result"]["capabilities"].is_object()).await;
    assert!(hello["message"]["result"]["capabilities"]["_meta"]["app.circus/providers"].is_object());
    assert_eq!(
        providers(&run, 1).await,
        json!([{ "id": "anthropic", "name": "Anthropic", "ways": ["browser", "key"] }])
    );

    run.send(2, LOGIN, login("anthropic", "key"));
    question(&run, 2, "secret").await;
    run.send(3, ANSWER, answer(2, "sk-very-secret"));
    assert_eq!(run.answer_to(2).await["result"], json!({}));
    run.wait_for(|record| record["message"]["method"] == "auth/status_update").await;
    assert_eq!(providers(&run, 4).await[0]["connection"], json!({ "kind": "key" }));

    assert_eq!(run.request(5, LOGOUT, json!({ "provider": "anthropic" })).await, json!({}));
    assert!(providers(&run, 6).await[0]["connection"].is_null());
    assert!(!json!(run.records()).to_string().contains("sk-very-secret"));
}

#[tokio::test]
async fn pi_logs_in_with_the_browser_after_a_new_login_and_a_cancelled_one() {
    let run = start_pi("providers-pi-browser").await;
    run.send(1, LOGIN, login("anthropic", "browser"));
    assert_eq!(question(&run, 1, "browser").await["url"], "https://example.com/login");
    // A new login ends the one before.
    run.send(2, LOGIN, login("anthropic", "key"));
    assert_eq!(run.answer_to(1).await["error"]["code"], -32800);
    question(&run, 2, "secret").await;
    let cancel = json!({ "jsonrpc": "2.0", "method": "$/cancel_request", "params": { "requestId": 2 } });
    run.agent.send(cancel).unwrap();
    assert_eq!(run.answer_to(2).await["error"]["code"], -32800);
    run.send(3, ANSWER, answer(2, "late"));
    assert_eq!(run.answer_to(3).await["error"]["code"], -32602);

    run.send(4, LOGIN, login("anthropic", "browser"));
    let pasted = |record: &Value| record["message"]["params"]["question"]["isPasted"] == true;
    run.wait_for(pasted).await;
    run.send(5, ANSWER, answer(4, "the-code"));
    assert_eq!(run.answer_to(4).await["result"], json!({}));
    assert_eq!(providers(&run, 6).await[0]["connection"], json!({ "kind": "subscription" }));
}

#[tokio::test]
async fn failure_of_a_login_does_not_repeat_the_key() {
    let run = start_pi("providers-pi-failure").await;
    run.send(1, LOGIN, login("anthropic", "key"));
    question(&run, 1, "secret").await;
    run.send(2, ANSWER, answer(1, "wrong-key"));
    let error = run.answer_to(1).await["error"].clone();
    assert_eq!(error["message"], "The provider refused …");
    assert!(!json!(run.records()).to_string().contains("wrong-key"));
}

/// What the stand-in of the service of OpenCode was asked to do.
#[derive(Default)]
struct Service {
    keys: Mutex<Vec<Value>>,
    ended: Mutex<Vec<String>>,
    asked: Mutex<u32>,
}

impl Service {
    fn router(self: Arc<Self>) -> Router {
        Router::new()
            .route("/api/integration", get(list))
            .route("/api/integration/{id}/connect/key", post(connect_key))
            .route("/api/integration/{id}/connect/oauth", post(connect_oauth))
            .route("/api/integration/{id}/connect/oauth/{attempt}", get(status).delete(end))
            .route("/api/credential/{id}", delete(remove))
            .with_state(self)
    }
}

async fn list(State(service): State<Arc<Service>>, headers: HeaderMap) -> Result<Json<Value>, StatusCode> {
    // "opencode:service-password"
    if headers["authorization"] != "Basic b3BlbmNvZGU6c2VydmljZS1wYXNzd29yZA==" {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let connections: Vec<Value> = (!service.keys.lock().unwrap().is_empty())
        .then(|| json!({ "type": "credential", "id": "cred", "label": "work", "method": "key" }))
        .into_iter()
        .collect();
    let methods = json!([{ "type": "oauth", "id": "device", "label": "Account" }, { "type": "key" }]);
    let integration = json!({ "id": "openai", "name": "OpenAI", "methods": methods, "connections": connections });
    Ok(Json(json!({ "data": [integration] })))
}

async fn connect_key(State(service): State<Arc<Service>>, Json(body): Json<Value>) -> Json<Value> {
    service.keys.lock().unwrap().push(body["key"].clone());
    Json(json!({}))
}

async fn connect_oauth() -> Json<Value> {
    let instructions = "Enter code: ABCD-1234";
    let attempt = json!({ "attemptID": "one", "url": "https://example.com/device", "instructions": instructions, "mode": "auto" });
    Json(json!({ "data": attempt }))
}

/// The user is done after the second look.
async fn status(State(service): State<Arc<Service>>) -> Json<Value> {
    let mut asked = service.asked.lock().unwrap();
    *asked += 1;
    let status = if *asked == 2 { "complete" } else { "pending" };
    Json(json!({ "data": { "status": status } }))
}

async fn end(State(service): State<Arc<Service>>, Segment((_, attempt)): Segment<(String, String)>) {
    service.ended.lock().unwrap().push(attempt);
}

async fn remove(State(service): State<Arc<Service>>) {
    service.keys.lock().unwrap().clear();
}

#[tokio::test]
async fn opencode_logs_in_at_its_service() {
    let service = Arc::new(Service::default());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = service.clone().router();
    tokio::spawn(async move { axum::serve(listener, router).await });
    let folder = folder_of("providers-opencode");
    // The command of OpenCode: its service, and an agent that only greets.
    let script = format!(
        r#"const [command, action] = process.argv.slice(2);
if (command === 'service') console.log(action === 'start' ? 'http://{address}' : '{PASSWORD}');
else process.stdin.on('data', data => {{
  for (const line of String(data).split('\n').filter(Boolean)) {{
    const {{ id, method }} = JSON.parse(line);
    if (method === 'initialize') console.log(JSON.stringify({{ jsonrpc: '2.0', id, result: {{ protocolVersion: 1, agentCapabilities: {{}} }} }}));
  }}
}});
"#
    );
    let opencode = program(&folder.join("opencode"), &script);
    let agent = AgentSpec::new("opencode", "OpenCode", Protocol::AcpV1, &[&opencode, "acp"]);
    let run = Run::start_agent("providers-opencode", agent).await;

    run.send(1, LOGIN, login("openai", "key"));
    question(&run, 1, "secret").await;
    run.send(2, ANSWER, answer(1, "sk-very-secret"));
    assert_eq!(run.answer_to(1).await["result"], json!({}));
    assert_eq!(*service.keys.lock().unwrap(), [json!("sk-very-secret")]);
    assert_eq!(providers(&run, 3).await[0]["connection"], json!({ "kind": "key" }));
    assert_eq!(run.request(4, LOGOUT, json!({ "provider": "openai" })).await, json!({}));
    assert!(service.keys.lock().unwrap().is_empty());

    run.send(5, LOGIN, login("openai", "browser"));
    assert_eq!(question(&run, 5, "code").await["userCode"], "ABCD-1234");
    assert_eq!(run.answer_to(5).await["result"], json!({}));

    // The attempt of a cancelled login ends at the service too.
    run.send(6, LOGIN, login("openai", "browser"));
    question(&run, 6, "code").await;
    let cancel = json!({ "jsonrpc": "2.0", "method": "$/cancel_request", "params": { "requestId": 6 } });
    run.agent.send(cancel).unwrap();
    assert_eq!(run.answer_to(6).await["error"]["code"], -32800);
    until("the end of the attempt", || !service.ended.lock().unwrap().is_empty()).await;
    assert!(!json!(run.records()).to_string().contains("sk-very-secret"));
}
