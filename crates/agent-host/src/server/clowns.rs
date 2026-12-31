//! The clowns for the windows, and the icon that a clown gives itself with `hc clowns icon`.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, patch, post, put},
};
use serde::Deserialize;
use serde_json::{Map, Value};

use super::{Failure, runs::Runner};
use crate::{
    clowns::{Clown, Clowns, Wanted},
    keeper::Keepers,
    waiting::waiting,
};

struct Shared {
    clowns: Arc<Clowns>,
    /// Know which chat a terminal has.
    keepers: Keepers,
    /// Ends the routines of a clown that goes.
    runner: Arc<Runner>,
}

pub fn router(clowns: Arc<Clowns>, keepers: Keepers, runner: Arc<Runner>) -> Router {
    Router::new()
        .route("/clowns", get(list).post(create))
        .route("/clowns/icon", post(set_icon))
        .route("/clowns/built-in/{name}", put(create_built_in))
        .route("/clowns/{id}", patch(change).delete(remove))
        .with_state(Arc::new(Shared { clowns, keepers, runner }))
}

async fn list(State(shared): State<Arc<Shared>>) -> Result<Json<Vec<Clown>>, Failure> {
    Ok(Json(waiting(move || shared.clowns.list()).await?))
}

async fn create(State(shared): State<Arc<Shared>>, Json(wanted): Json<Wanted>) -> Result<Json<Clown>, Failure> {
    Ok(Json(waiting(move || shared.clowns.create(wanted)).await?))
}

async fn create_built_in(
    State(shared): State<Arc<Shared>>,
    Path(name): Path<String>,
    Json(wanted): Json<Wanted>,
) -> Result<Json<Clown>, Failure> {
    Ok(Json(waiting(move || shared.clowns.create_built_in(&name, wanted)).await?))
}

#[derive(Deserialize)]
struct Change {
    /// The version that the window read.
    version: i64,
    changes: Map<String, Value>,
}

async fn change(
    State(shared): State<Arc<Shared>>,
    Path(id): Path<String>,
    Json(Change { version, changes }): Json<Change>,
) -> Result<Json<Clown>, Failure> {
    Ok(Json(waiting(move || shared.clowns.change(&id, version, changes)).await?))
}

#[derive(Deserialize)]
struct Known {
    version: i64,
}

async fn remove(
    State(shared): State<Arc<Shared>>,
    Path(id): Path<String>,
    Query(Known { version }): Query<Known>,
) -> Result<StatusCode, Failure> {
    let (clowns, gone) = (shared.clowns.clone(), id.clone());
    if !waiting(move || clowns.remove(&gone, version)).await? {
        // It is in the archive, where its routines do not start.
        return Ok(StatusCode::NO_CONTENT);
    }
    // The window does not wait for the end of their chats.
    tokio::spawn(async move {
        if let Err(error) = shared.runner.end_clown(&id).await {
            println!("The routines of a deleted clown stay: {error:#}");
        }
    });
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Icon {
    /// The terminal of the clown that asks.
    terminal: String,
    icon: String,
}

async fn set_icon(
    State(shared): State<Arc<Shared>>,
    Json(Icon { terminal, icon }): Json<Icon>,
) -> Result<Json<Clown>, Failure> {
    let set = move || {
        let chat = shared.keepers.session_in(&terminal);
        let chat = chat.ok_or_else(|| Failure::refused("You are not in a chat of Circus"))?;
        shared.clowns.set_icon(&chat.agent, &chat.session, icon).map_err(|error| Failure::refused(format!("{error:#}")))
    };
    Ok(Json(waiting(set).await?))
}
