//! The data that extensions store in a chat. It works for each kind of agent, and the agent does not have to run.
//! The host does not understand the data.

use std::sync::Arc;

use anyhow::Result;
use axum::{
    Json,
    extract::{Query, State},
};
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Failure, Host, SessionName};
use crate::{
    extensions::ENTRIES,
    history::Conversation,
    journal::{Direction, Entry},
    waiting::waiting,
};

#[derive(Deserialize)]
pub struct Wanted {
    #[serde(flatten)]
    of: SessionName,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
pub struct New {
    #[serde(flatten)]
    to: Wanted,
    data: Value,
}

pub async fn list(
    State(host): State<Arc<Host>>,
    Query(Wanted { of, kind }): Query<Wanted>,
) -> Result<Json<Vec<Value>>, Failure> {
    host.slot(&of.agent)?;
    let store = host.store.clone();
    let entries = waiting(move || store.entries(of.conversation(), &kind)).await?;
    Ok(Json(entries))
}

/// Tells all windows about the new entry. It has the form of the entries of Pi, so an extension reads both in one way.
pub async fn add(
    State(host): State<Arc<Host>>,
    Json(New { to: Wanted { of, kind }, data }): Json<New>,
) -> Result<Json<Value>, Failure> {
    host.slot(&of.agent)?;
    let kept = waiting(move || host.keep_entry(of.conversation(), &kind, &data)).await?;
    kept.map(Json).ok_or_else(|| Failure::refused("The chat is closed"))
}

impl Host {
    /// Nothing if the chat is closed. Waits for the disk.
    pub(super) fn keep_entry(&self, of: Conversation, kind: &str, data: &Value) -> Result<Option<Value>> {
        if self.store.is_closed(of)? {
            return Ok(None);
        }
        let entry = json!({
            "type": "custom",
            "customType": kind,
            "id": Uuid::now_v7(),
            "timestamp": format!("{:.3}", Timestamp::now()),
            "data": data,
        });
        self.store.keep_entries(of, std::slice::from_ref(&entry))?;
        let params = json!({ "sessionId": of.session, "entries": [entry] });
        let message = json!({ "jsonrpc": "2.0", "method": ENTRIES, "params": params });
        self.journal.append(&Entry { message: Some(message), ..Entry::new(of.agent, Direction::Host) })?;
        Ok(Some(entry))
    }
}

impl SessionName {
    pub(super) fn conversation(&self) -> Conversation<'_> {
        Conversation { agent: &self.agent, session: &self.session }
    }
}
