//! The list of MCP servers for the settings. The list itself is in [crate::mcp]. Its secrets go only to the windows of the
//! user, which can change them.

use std::sync::Arc;

use anyhow::Result;
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::Failure;
use crate::{
    mcp::{Change, Draft, Servers},
    waiting::waiting,
};

pub fn router(servers: Arc<Servers>) -> Router {
    let act = |act: fn(&Arc<Servers>, &str) -> Result<()>| {
        post(move |State(servers): State<Arc<Servers>>, Path(id): Path<String>| {
            answer(servers, move |servers| act(servers, &id).map(|()| json!({})))
        })
    };
    Router::new()
        .route("/mcp", get(all).post(add))
        .route("/mcp/check", post(check_all))
        .route("/mcp/found", get(found).post(import))
        .route("/mcp/{id}", post(change))
        .route("/mcp/{id}/retry", act(Servers::retry))
        .route("/mcp/{id}/login", act(Servers::login))
        .route("/mcp/{id}/cancel", act(|servers, id| servers.cancel(id)))
        .route("/mcp/{id}/logout", act(Servers::logout))
        .route("/mcp/{id}/remove", act(Servers::remove))
        .route("/mcp/{id}/restore", act(Servers::restore))
        .with_state(servers)
}

#[derive(Deserialize)]
struct Chosen {
    keys: Vec<String>,
}

/// Runs the work where it can wait for the disk.
async fn answer(
    servers: Arc<Servers>,
    work: impl FnOnce(&Arc<Servers>) -> Result<Value> + Send + 'static,
) -> Result<Json<Value>, Failure> {
    Ok(Json(waiting(move || work(&servers)).await?))
}

async fn all(State(servers): State<Arc<Servers>>) -> Result<Json<Value>, Failure> {
    answer(servers, |servers| Ok(json!({ "servers": servers.all()? }))).await
}

async fn check_all(State(servers): State<Arc<Servers>>) -> Result<Json<Value>, Failure> {
    answer(servers, |servers| servers.check_all().map(|()| json!({}))).await
}

async fn add(State(servers): State<Arc<Servers>>, Json(draft): Json<Draft>) -> Result<Json<Value>, Failure> {
    answer(servers, |servers| Ok(json!({ "id": servers.add(draft)? }))).await
}

async fn found(State(servers): State<Arc<Servers>>) -> Result<Json<Value>, Failure> {
    answer(servers, |servers| Ok(json!({ "servers": servers.found()? }))).await
}

async fn import(State(servers): State<Arc<Servers>>, Json(chosen): Json<Chosen>) -> Result<Json<Value>, Failure> {
    answer(servers, move |servers| Ok(json!({ "ids": servers.import(&chosen.keys)? }))).await
}

async fn change(
    State(servers): State<Arc<Servers>>,
    Path(id): Path<String>,
    Json(change): Json<Change>,
) -> Result<Json<Value>, Failure> {
    answer(servers, move |servers| servers.change(&id, change).map(|()| json!({}))).await
}
