//! The way of the converted messages to the interface.

use std::{fmt, sync::Arc};

use serde_json::{Value, json};
use tokio::sync::{OwnedSemaphorePermit, mpsc, oneshot};

use crate::{history::Script, keeper::Typed};

pub const INVALID_REQUEST: i32 = -32600;
pub const METHOD_NOT_FOUND: i32 = -32601;
pub const INVALID_PARAMS: i32 = -32602;
pub const INTERNAL_ERROR: i32 = -32603;
/// The agent has no account to work with, so the user has to log in.
pub const AUTH_REQUIRED: i32 = -32000;
/// A limit of the account is used up.
pub const QUOTA_EXCEEDED: i32 = -32003;
pub const REQUEST_CANCELLED: i32 = -32800;
pub const NOT_FOUND: i32 = -32002;

/// What an agent tells the connection, in its order.
pub enum Told {
    Message(Converted),
    /// The user typed in the terminal of this session.
    Typed {
        session: String,
        typed: Typed,
    },
    /// The process of this session is gone, or the host lost it. Whoever opens the session next tells its work
    /// from the beginning.
    SessionEnded(String),
    /// The messages of this session that wait in the host changed. Without content nothing waits.
    Waiting {
        session: String,
        content: Option<Value>,
    },
    /// A call inside of a script, from the tool that runs the script. The answer is the ID of the call with the script,
    /// or nothing if the agent did not tell that call yet.
    Inner {
        call: Arc<InnerCall>,
        answer: oneshot::Sender<Option<String>>,
    },
    /// A notice of the tool that runs scripts, for the agent whose call ran the script. The answer tells whether the
    /// agent gets it.
    Notice {
        script: Script,
        text: String,
        answer: oneshot::Sender<bool>,
    },
    /// The lines of an agent until here are converted. See `Output::Room`.
    Room(OwnedSemaphorePermit),
    /// Tells that everything before it is done.
    Reached(oneshot::Sender<()>),
}

/// A call that a script of the agent made.
pub struct InnerCall {
    pub script: Script,
    /// It has everything about the call.
    pub update: Value,
}

/// An ACP v2 message and the journal line that it was made from.
pub struct Converted {
    pub message: Value,
    pub cause: Option<usize>,
    /// The agent said it before this host found it.
    pub is_past: bool,
}

/// The result of a request.
#[derive(Debug)]
pub struct Outcome {
    pub result: Value,
    pub cause: Option<usize>,
}

/// The error of a request, as JSON-RPC wants it.
#[derive(Debug)]
pub struct Failure {
    code: i32,
    message: String,
    cause: Option<usize>,
}

impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl From<anyhow::Error> for Failure {
    fn from(error: anyhow::Error) -> Self {
        Self::internal(format!("{error:#}"))
    }
}

impl Failure {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), cause: None }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(INTERNAL_ERROR, message)
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS, message)
    }

    pub fn no_session(id: &str) -> Self {
        Self::new(NOT_FOUND, format!("There is no open session {id}"))
    }

    pub fn cancelled() -> Self {
        Self::new(REQUEST_CANCELLED, "The request was cancelled")
    }

    /// The error of an agent that speaks JSON-RPC too.
    pub fn from_error(error: &Value) -> Self {
        let code = error["code"].as_i64().and_then(|code| code.try_into().ok());
        let message = error["message"].as_str().unwrap_or("The agent refused");
        Self::new(code.unwrap_or(INTERNAL_ERROR), message)
    }

    /// The same for the user. Many agents tell only in `data` what is wrong or how to log in.
    pub fn with_details(error: &Value) -> Self {
        let Self { code, message, .. } = Self::from_error(error);
        let data = &error["data"];
        let details = [data, &data["message"], &data["details"]].into_iter().find_map(Value::as_str);
        let message = match details.map(str::trim).filter(|details| !message.contains(details)) {
            Some(details) if details.starts_with(&message) => details.to_owned(),
            Some(details) => format!("{message}: {details}"),
            None => message,
        };
        Self::new(code, message)
    }

    /// The whole answer to the request with this ID.
    pub fn to_answer(&self, request: &Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": request, "error": { "code": self.code, "message": self.message } })
    }

    pub fn caused_by(self, cause: Option<usize>) -> Self {
        Self { cause, ..self }
    }
}

#[derive(Clone)]
pub struct Sink(mpsc::UnboundedSender<Told>);

impl Sink {
    pub fn new(sender: mpsc::UnboundedSender<Told>) -> Self {
        Self(sender)
    }

    pub fn send(&self, message: Value, cause: Option<usize>) {
        // The receiver is gone only when the whole connection is.
        let _ = self.0.send(Told::Message(Converted { message, cause, is_past: false }));
    }

    /// Sends an update that the agent made before this host found it.
    pub fn send_past(&self, message: Value, cause: Option<usize>) {
        let _ = self.0.send(Told::Message(Converted { message, cause, is_past: true }));
    }

    pub fn typed(&self, session: &str, typed: Typed) {
        let session = session.to_owned();
        // Without a connection the keeper has the message for the next one.
        let _ = self.0.send(Told::Typed { session, typed });
    }

    pub fn session_ended(&self, session: &str) {
        let _ = self.0.send(Told::SessionEnded(session.to_owned()));
    }

    pub fn release(&self, room: OwnedSemaphorePermit) {
        let _ = self.0.send(Told::Room(room));
    }

    /// Returns when the connection is done with everything until now. Call it only where a thread may wait.
    pub fn wait_until_told(&self) {
        let (reached, wait) = oneshot::channel();
        let _ = self.0.send(Told::Reached(reached));
        // Without a connection nobody needs to wait.
        let _ = wait.blocking_recv();
    }

    pub fn update(&self, session: &str, update: Value, cause: Option<usize>) {
        let params = json!({ "sessionId": session, "update": update });
        let message = json!({ "jsonrpc": "2.0", "method": "session/update", "params": params });
        self.send(message, cause);
    }

    /// Answers a request. An empty ID stands for a request that nobody made.
    pub fn answer(&self, request: &Value, outcome: Result<Outcome, Failure>) {
        if request.is_null() {
            return;
        }
        match outcome {
            Ok(Outcome { result, cause }) => {
                self.send(json!({ "jsonrpc": "2.0", "id": request, "result": result }), cause)
            }
            Err(failure) => self.send(failure.to_answer(request), failure.cause),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn an_error_has_the_details_once() {
        let told = |error: Value| Failure::with_details(&error).message;
        let hint = "Run `pool login` in a terminal.";
        let whole = "Authentication required. Run `agent login`.";
        for (data, expected) in [
            (json!(null), "Authentication required".to_owned()),
            (json!({ "category": "auth" }), "Authentication required".to_owned()),
            (json!({ "message": hint }), format!("Authentication required: {hint}")),
            (json!({ "message": whole }), whole.to_owned()),
            (json!("Authentication required"), "Authentication required".to_owned()),
        ] {
            assert_eq!(told(json!({ "code": -32000, "message": "Authentication required", "data": data })), expected);
        }
    }
}
