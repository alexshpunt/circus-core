//! The data that extensions store in a chat. It works for each kind of agent, and the agent does not have to run.
//! The host does not understand the data.

use std::sync::Arc;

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
    Ok(Json(host.add_entry(of, &kind, data).await?))
}

impl Host {
    pub(super) async fn add_entry(&self, of: SessionName, kind: &str, data: Value) -> Result<Value, Failure> {
        let entry = json!({
            "type": "custom",
            "customType": kind,
            "id": Uuid::now_v7(),
            "timestamp": format!("{:.3}", Timestamp::now()),
            "data": data,
        });
        let agent = of.agent.clone();
        let params = json!({ "sessionId": of.session, "entries": [entry] });
        let (store, new) = (self.store.clone(), entry.clone());
        let is_kept = waiting(move || {
            let is_open = !store.is_closed(of.conversation())?;
            if is_open {
                store.keep_entries(of.conversation(), &[new])?;
            }
            anyhow::Ok(is_open)
        });
        if !is_kept.await? {
            return Err(Failure::refused("The chat is closed"));
        }
        let message = json!({ "jsonrpc": "2.0", "method": ENTRIES, "params": params });
        self.journal.append(&Entry { message: Some(message), ..Entry::new(&agent, Direction::Host) })?;
        Ok(entry)
    }
}

impl SessionName {
    pub(super) fn conversation(&self) -> Conversation<'_> {
        Conversation { agent: &self.agent, session: &self.session }
    }
}
