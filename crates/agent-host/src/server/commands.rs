//! The commands that extensions add to `circus`.

use std::{path::PathBuf, sync::Arc};

use axum::{
    Json, Router,
    extract::{Query, State},
    routing::get,
};
use serde::Deserialize;

use super::{Failure, extensions::Scopes};
use crate::extensions::commands::{Commands, Listed, Outcome, Request};

#[derive(Clone)]
struct Shared {
    commands: Arc<Commands>,
    scopes: Scopes,
}

/// Who wants to know the commands. Without a folder, only those for all projects are there.
#[derive(Deserialize)]
struct Asking {
    folder: Option<PathBuf>,
    terminal: Option<String>,
}

pub fn router(commands: Arc<Commands>, scopes: Scopes) -> Router {
    Router::new().route("/commands", get(list).post(run)).with_state(Shared { commands, scopes })
}

async fn list(
    State(Shared { commands, scopes }): State<Shared>,
    Query(Asking { folder, terminal }): Query<Asking>,
) -> Result<Json<Listed>, Failure> {
    let of_projects = match folder {
        Some(folder) => scopes.of_caller(terminal, folder).await?,
        None => Vec::new(),
    };
    Ok(Json(commands.list(&of_projects).await.map_err(|end| Failure::refused(end.message))?))
}

/// A command that failed is an answer too. Only `circus` can tell its caller.
async fn run(
    State(Shared { commands, scopes }): State<Shared>,
    Json(request): Json<Request>,
) -> Result<Json<Outcome>, Failure> {
    let of_projects = scopes.of_caller(request.context.terminal.clone(), request.context.folder.clone()).await?;
    Ok(Json(commands.run(request, &of_projects).await))
}
