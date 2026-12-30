//! A connection to a fake agent, for the tests of the converters.

// Each test file uses its own part of this module.
#![allow(dead_code)]

pub mod hosts;

use std::{
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use agent_host::{
    agents::{AgentSpec, Protocol},
    connection::Connection,
    history::Store,
    journal::Journal,
    schema::Schema,
    server::{Host, router, service},
    summaries::SettingsFile,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::{Instant, sleep},
};

const PATIENCE: Duration = Duration::from_secs(15);
const LOOK_AGAIN: Duration = Duration::from_millis(10);

/// The memory of this process. Linux only.
pub fn resident_bytes() -> usize {
    status_bytes("VmRSS")
}

/// A number that Linux tells about the memory of this process.
pub fn status_bytes(name: &str) -> usize {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|line| line.strip_prefix(name).is_some_and(|rest| rest.starts_with(':')));
    let kilobytes = line.unwrap().split_whitespace().nth(1).unwrap();
    kilobytes.parse::<usize>().unwrap() * 1024
}

pub struct Run {
    pub agent: Arc<Connection>,
    pub folder: PathBuf,
    pub settings: Arc<SettingsFile>,
    pub journal: Arc<Journal>,
}

impl Run {
    /// Starts `script` from the folder of the tests. `name` is the folder of the run.
    pub async fn start(name: &str, protocol: Protocol, script: &str) -> Self {
        Self::start_agent(name, fake_agent(protocol, script)).await
    }

    pub async fn start_agent(name: &str, agent: AgentSpec) -> Self {
        Self::start_with_history(name, agent, empty_history()).await
    }

    pub async fn start_with_history(name: &str, agent: AgentSpec, store: Arc<Store>) -> Self {
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let journal = Arc::new(Journal::create(&folder).unwrap());
        let schema = Arc::new(Schema::pinned());
        let settings = folder.join("settings.json");
        // The run before this one can leave its settings.
        let _ = fs::remove_file(&settings);
        let settings = Arc::new(SettingsFile::open(&settings).unwrap());
        let agent = Connection::start(agent, journal.clone(), schema, store, settings.clone()).await.unwrap();
        Self { agent, folder, settings, journal }
    }

    pub fn send(&self, id: impl Into<Value>, method: &str, params: Value) {
        let id = id.into();
        self.agent.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).unwrap();
    }

    pub async fn request(&self, id: u64, method: &str, params: Value) -> Value {
        self.send(id, method, params);
        self.answer_to(id).await["result"].clone()
    }

    /// The whole message, with a result or an error.
    pub async fn answer_to(&self, id: u64) -> Value {
        let answer = self
            .wait_for(|record| {
                let message = &record["message"];
                message["id"] == id && message["method"].is_null() && record["direction"] == "from_agent"
            })
            .await;
        answer["message"].clone()
    }

    pub async fn resume(&self, session: &str) {
        let params = json!({ "sessionId": session, "cwd": std::env::temp_dir(), "replayFrom": { "type": "start" } });
        self.request(1, "session/resume", params).await;
    }

    /// One turn of the fake Pi: a thought, a call and a reply. Pi asks a question meanwhile.
    pub async fn work(&self, session: &str) {
        self.work_on(session, "Go").await;
    }

    pub async fn work_on(&self, session: &str, request: &str) {
        let question = self.work_until_the_question(session, request).await;
        self.accept(&question);
        self.wait_until_idle().await;
    }

    pub async fn work_until_the_question(&self, session: &str, request: &str) -> Value {
        let prompt = json!([{ "type": "text", "text": request }]);
        let params = json!({ "sessionId": session, "prompt": prompt });
        self.request(2, "session/prompt", params).await;
        self.wait_for(|record| record["message"]["method"] == "elicitation/create").await
    }

    pub fn accept(&self, question: &Value) {
        let answer = json!({ "action": "accept", "content": { "answer": true } });
        self.agent.send(json!({ "jsonrpc": "2.0", "id": question["message"]["id"], "result": answer })).unwrap();
    }

    pub async fn wait_until_idle(&self) -> Value {
        let idle = self.wait_for(|record| update(record)["stopReason"].is_string()).await;
        update(&idle).clone()
    }

    pub async fn wait_for(&self, matches: impl Fn(&Value) -> bool) -> Value {
        self.wait_within(PATIENCE, matches).await
    }

    pub async fn wait_within(&self, patience: Duration, matches: impl Fn(&Value) -> bool) -> Value {
        let end = Instant::now() + patience;
        while Instant::now() < end {
            if let Some(record) = self.records().into_iter().find(&matches) {
                return record;
            }
            sleep(LOOK_AGAIN).await;
        }
        panic!("the record does not come: {:#?}", self.records().last());
    }

    pub fn records(&self) -> Vec<Value> {
        records(&self.journal)
    }

    /// Each update must name the record of the agent or of the interface that caused it.
    pub fn check_causes(&self) {
        let records = self.records();
        for record in &records {
            if !update(record).is_null() {
                let cause = record["cause"].as_u64().unwrap() as usize;
                let cause = &records[cause - 1];
                let from_interface = cause["direction"] == "to_agent";
                assert!(from_interface || cause["native"].is_object(), "{record:#}");
            }
        }
    }

    pub fn problems(&self) -> Vec<Value> {
        let records = self.records().into_iter();
        records.filter(|record| record["problems"].is_array()).collect()
    }
}

pub fn records(journal: &Journal) -> Vec<Value> {
    assert!(journal.flush(PATIENCE), "the journal waits for the disk");
    let text = std::fs::read_to_string(journal.path()).unwrap();
    // The host can be in the middle of the next lines.
    let whole = text.rfind('\n').map_or("", |end| &text[..end]);
    whole.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
}

pub async fn serve(host: impl Into<Arc<Host>>) -> SocketAddr {
    let host = host.into();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, service(router(host))).await });
    address
}

/// Returns the body of the answer.
pub async fn ask(address: SocketAddr, method: &str, path: &str, body: &str) -> String {
    let answer = exchange(address, method, path, "", body).await;
    let (_, body) = answer.split_once("\r\n\r\n").unwrap();
    body.to_owned()
}

/// Returns the answer with its status and headers. `headers` has a line end after each header.
pub async fn exchange(address: SocketAddr, method: &str, path: &str, headers: &str, body: &str) -> String {
    let mut connection = TcpStream::connect(address).await.unwrap();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nhost: circus\r\nconnection: close\r\n\
        content-type: application/json\r\n{headers}content-length: {}\r\n\r\n{body}",
        body.len()
    );
    connection.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    connection.read_to_string(&mut answer).await.unwrap();
    answer
}

/// A history without a file.
pub fn empty_history() -> Arc<Store> {
    Arc::new(Store::open(Path::new(":memory:")).unwrap())
}

/// The agent of a script from the folder of the tests.
pub fn fake_agent(protocol: Protocol, script: &str) -> AgentSpec {
    let script = format!("{}/tests/{script}", env!("CARGO_MANIFEST_DIR"));
    AgentSpec::new("fake", "Fake", protocol, &["node", &script])
}

/// The update of the converted record. The one of the agent itself is in `native`.
pub fn update(record: &Value) -> &Value {
    &record["message"]["params"]["update"]
}
