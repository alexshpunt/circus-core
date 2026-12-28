//! The output of the terminals that agents start. A server can print for days, so it goes only to a window that asks.

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
};

use super::{Failure, Host};

/// The end of the output as plain text, as the terminal shows it.
pub async fn output(State(host): State<Arc<Host>>, Path(id): Path<String>) -> Result<String, Failure> {
    let unknown = || Failure { status: StatusCode::NOT_FOUND, message: "The terminal is gone".to_owned() };
    let output = host.keepers().ok_or_else(unknown)?.terminal_output(&id).await?;
    output.ok_or_else(unknown)
}
