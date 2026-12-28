//! The terminals that agents start. A server can print for days, so the output goes only to a window that asks.

use std::sync::Arc;

use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Serialize;

use super::{Failure, Host};
use crate::keeper::{Chat, Size};

#[derive(Serialize)]
pub struct Address {
    terminal: String,
}

/// The chat of the agent in this terminal. A message of another agent names only its terminal.
pub async fn chat(State(host): State<Arc<Host>>, Path(id): Path<String>) -> Result<Json<Chat>, Failure> {
    host.keepers().and_then(|keepers| keepers.chat_in(&id)).map(Json).ok_or_else(gone)
}

/// The terminal of the agent of this session. The user gives its address to another agent.
pub async fn of_session(State(host): State<Arc<Host>>, Path(session): Path<String>) -> Result<Json<Address>, Failure> {
    let terminal = host.keepers().and_then(|keepers| keepers.address_of(&session));
    terminal.map(|terminal| Json(Address { terminal })).ok_or_else(gone)
}

/// The end of the output as plain text, as the terminal shows it.
pub async fn output(State(host): State<Arc<Host>>, Path(id): Path<String>) -> Result<String, Failure> {
    let output = host.keepers().ok_or_else(gone)?.terminal_output(&id).await?;
    output.ok_or_else(gone)
}

/// The terminal itself. The body of the request goes on with the keys while the answer goes on with the output.
pub async fn attach(
    State(host): State<Arc<Host>>,
    Path(id): Path<String>,
    Query(size): Query<Size>,
    from_window: Body,
) -> Result<Body, Failure> {
    let view = host.keepers().ok_or_else(gone)?.attach(&id, size).await?.ok_or_else(gone)?;
    Ok(view.show(from_window))
}

fn gone() -> Failure {
    Failure { status: StatusCode::NOT_FOUND, message: "The terminal is gone".to_owned() }
}
