//! What the converters to ACP v2 share.

pub mod meta;
pub mod opening;
pub mod patch;
pub mod sink;

use std::path::PathBuf;

use serde_json::{Value, json};

use sink::Failure;

/// Starts the ID of a prompt from the terminal of a session. The ID of the letter follows.
pub const LETTER: &str = "circus-terminal/";
/// `_meta` of a prompt: how it reaches a session that works.
pub const DELIVERY: &str = "app.circus/delivery";

/// The capability of an agent that gives a waiting message back when the interface cancels its request.
pub const WITHDRAW: &str = "app.circus/withdraw";

/// The folder of a request that opens a session.
pub fn folder_of(params: &Value) -> Result<PathBuf, Failure> {
    let folder = PathBuf::from(params["cwd"].as_str().unwrap_or_default());
    if folder.is_dir() { Ok(folder) } else { Err(Failure::invalid(format!("There is no folder {}", folder.display()))) }
}

pub fn text_block(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

pub fn notice(severity: &str, title: &str, description: Option<&str>) -> Value {
    let mut update = json!({ "sessionUpdate": "notice", "severity": severity, "title": title });
    if let Some(description) = description {
        update["description"] = description.into();
    }
    update
}
