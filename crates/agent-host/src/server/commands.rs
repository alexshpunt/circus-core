//! The commands that extensions add to `circus`.

use std::sync::Arc;

use axum::{Json, Router, extract::State, routing::get};

use super::Failure;
use crate::extensions::commands::{Commands, Listed, Outcome, Request};

pub fn router(commands: Arc<Commands>) -> Router {
    Router::new().route("/commands", get(list).post(run)).with_state(commands)
}

async fn list(State(commands): State<Arc<Commands>>) -> Result<Json<Listed>, Failure> {
    Ok(Json(commands.list().await.map_err(|end| Failure::refused(end.message))?))
}

/// A command that failed is an answer too. Only `circus` can tell its caller.
async fn run(State(commands): State<Arc<Commands>>, Json(request): Json<Request>) -> Json<Outcome> {
    Json(commands.run(request).await)
}
