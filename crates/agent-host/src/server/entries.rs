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
    list::Chat,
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
    /// What the agent has to know again after a compaction. The last one of a type counts, and an empty one takes it back.
    context: Option<String>,
    /// What the agent gets with its next message. It does not start a turn.
    note: Option<String>,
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
    Json(New { to: Wanted { of, kind }, data, context, note }): Json<New>,
) -> Result<Json<Value>, Failure> {
    let listeners = host.slot(&of.agent)?.spec.listeners.clone();
    let chat = Chat { agent: of.agent.clone(), session: of.session.clone() };
    let kept = waiting(move || host.keep_entry_with(of.conversation(), &kind, &data, context.as_deref())).await?;
    let kept = kept.ok_or_else(|| Failure::refused("The chat is closed"))?;
    if let (Some(listeners), Some(note)) = (listeners, note) {
        listeners.note(chat, note);
    }
    Ok(Json(kept))
}

impl Host {
    /// Nothing if the chat is closed. Waits for the disk.
    pub(super) fn keep_entry(&self, of: Conversation, kind: &str, data: &Value) -> Result<Option<Value>> {
        self.keep_entry_with(of, kind, data, None)
    }

    fn keep_entry_with(
        &self,
        of: Conversation,
        kind: &str,
        data: &Value,
        context: Option<&str>,
    ) -> Result<Option<Value>> {
        if self.store.is_closed(of)? {
            return Ok(None);
        }
        let mut entry = json!({
            "type": "custom",
            "customType": kind,
            "id": Uuid::now_v7(),
            "timestamp": format!("{:.3}", Timestamp::now()),
            "data": data,
        });
        if let Some(context) = context {
            entry["context"] = context.into();
        }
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
