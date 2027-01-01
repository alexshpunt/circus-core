//! A window of Circus: it reaches the agent host through `circus agents connect`.

use h2::{RecvStream, client::SendRequest};
use http::{HeaderMap, Request};
use serde_json::{Value, json};
use std::process::{Command, Stdio};
use std::time::Duration;
use tokio::process::Child;
use tokio::time::timeout;

pub const PATIENCE: Duration = Duration::from_secs(20);
const JOURNAL: &str = "circus-journal";

/// A window that shows chats.
pub struct Window {
    _connect: Child,
    pub http: SendRequest<Body>,
    last_id: u32,
}

pub type Body = std::io::Cursor<Vec<u8>>;

impl Window {
    /// `connect` is `circus agents connect` of a session.
    pub async fn open(connect: Command) -> Window {
        let mut connect = tokio::process::Command::from(connect);
        connect.stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true);
        let mut connect = connect.spawn().unwrap();
        let pipes = tokio::io::join(connect.stdout.take().unwrap(), connect.stdin.take().unwrap());
        let (http, connection) = h2::client::Builder::new().handshake(pipes).await.unwrap();
        // It ends with the window, or with the host.
        tokio::spawn(connection);
        Window { _connect: connect, http, last_id: 0 }
    }

    pub async fn ask(&mut self, method: &str, path: &str, body: Option<Value>) -> (HeaderMap, RecvStream) {
        let request = Request::builder().method(method).uri(format!("http://agents{path}"));
        let request = request.header("content-type", "application/json").body(()).unwrap();
        let answer = async {
            let mut ready = self.http.clone().ready().await.unwrap();
            let (answer, mut send) = ready.send_request(request, body.is_none()).unwrap();
            if let Some(body) = body {
                send.send_data(Body::new(body.to_string().into_bytes()), true).unwrap();
            }
            answer.await.unwrap()
        };
        let (head, body) = timeout(PATIENCE, answer).await.expect("an answer of the host").into_parts();
        assert!(head.status.is_success(), "{path}: {}", head.status);
        (head.headers, body)
    }

    pub async fn get(&mut self, path: &str) -> Value {
        let (_, mut body) = self.ask("GET", path, None).await;
        let mut whole = Vec::new();
        while let Some(piece) = next(&mut body).await {
            whole.extend(piece);
        }
        serde_json::from_slice(&whole).unwrap()
    }

    /// Which run of the host this window has.
    pub async fn journal_name(&mut self) -> String {
        let headers = self.ask("GET", "/journal", None).await.0;
        assert_eq!(headers["circus-journal-first"], "1", "the file is far from its limit");
        headers[JOURNAL].to_str().unwrap().to_owned()
    }

    pub async fn journal(&mut self) -> Journal {
        Journal { body: self.ask("GET", "/journal", None).await.1, rest: Vec::new() }
    }

    pub async fn send(&mut self, mut message: Value) {
        message["jsonrpc"] = "2.0".into();
        // The answer comes in the journal.
        let _ = self.ask("POST", "/agents/pi/messages", Some(message)).await;
    }

    pub async fn request(&mut self, journal: &mut Journal, method: &str, params: Value) -> Value {
        self.last_id += 1;
        let id = format!("window-{}", self.last_id);
        self.send(json!({"id": id, "method": method, "params": params})).await;
        let answer = journal.until(|message| message["id"] == *id && message["method"].is_null()).await;
        assert!(answer["error"].is_null(), "{answer}");
        answer["result"].clone()
    }
}

pub async fn next(body: &mut RecvStream) -> Option<Vec<u8>> {
    let piece = timeout(PATIENCE, body.data()).await.expect("more of the answer")?.unwrap();
    body.flow_control().release_capacity(piece.len()).unwrap();
    Some(piece.to_vec())
}

/// The live journal, as server-sent events.
pub struct Journal {
    body: RecvStream,
    rest: Vec<u8>,
}

impl Journal {
    /// The next message that fits.
    pub async fn until(&mut self, fits: impl Fn(&Value) -> bool) -> Value {
        loop {
            while let Some(end) = self.rest.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = self.rest.drain(..=end).collect();
                let Some(data) = line.strip_prefix(b"data:") else { continue };
                let record: Value = serde_json::from_slice(data).unwrap();
                if fits(&record["message"]) {
                    return record["message"].clone();
                }
            }
            self.rest.extend(next(&mut self.body).await.expect("the journal goes on"));
        }
    }
}
