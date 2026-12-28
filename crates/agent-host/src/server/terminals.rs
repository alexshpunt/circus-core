//! The terminals that agents start. A server can print for days, so the output goes only to a window that asks.

use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::StatusCode,
};

use super::{Failure, Host};
use crate::keeper::Size;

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
