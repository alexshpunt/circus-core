//! The clowns for the windows, and what agents do with `circus clowns`.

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
    list::{Folder, List},
    tasks::{NO_PROJECT, Tasks},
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

/// What an agent wants with `circus clowns new`.
#[derive(Deserialize)]
struct Asked {
    /// The terminal of the agent.
    terminal: Option<String>,
    name: String,
    #[serde(default)]
    task: String,
    /// The one of the caller, if there is none.
    project: Option<String>,
    agent: Option<String>,
    model: Option<String>,
    level: Option<String>,
}

struct Makers {
    tasks: Arc<Tasks>,
    list: Arc<List>,
    keepers: Keepers,
    runner: Arc<Runner>,
}

/// An agent makes a clown that is bound to a project.
pub fn makers(tasks: Arc<Tasks>, list: Arc<List>, keepers: Keepers, runner: Arc<Runner>) -> Router {
    Router::new().route("/clowns/new", post(make)).with_state(Arc::new(Makers { tasks, list, keepers, runner }))
}

async fn make(State(shared): State<Arc<Makers>>, Json(asked): Json<Asked>) -> Result<Json<Clown>, Failure> {
    let makers = shared.clone();
    let wanted = waiting(move || makers.wanted(asked)).await?;
    Ok(Json(shared.runner.make_clown(wanted).await?))
}

impl Makers {
    fn wanted(&self, asked: Asked) -> Result<Wanted, Failure> {
        let Asked { terminal, name, task, project, agent, model, level } = asked;
        let caller = terminal.as_deref().and_then(|terminal| self.keepers.session_in(terminal));
        let reader = self.tasks.agent(terminal.as_deref())?;
        let is_own = project.is_none();
        let project = reader.project(project.as_deref())?;
        if project == NO_PROJECT {
            return Err(Failure::refused("A clown of an agent is bound to a project: name one with --project"));
        }
        let folder = match self.list.folder_of(&project)? {
            Folder::Here(folder) => folder,
            Folder::Elsewhere => return Err(Failure::refused("The project is on another computer")),
            Folder::Unknown => {
                let own = caller.as_ref().filter(|_| is_own).map(|chat| chat.folder.clone());
                own.ok_or_else(|| Failure::refused("The project has no folder yet"))?
            }
        };
        let agent = agent.or(caller.map(|chat| chat.agent));
        let agent = agent.ok_or_else(|| Failure::refused("Name the agent: you are not in a chat of Circus"))?;
        let (project, works_in) = (Some(project), Some(folder));
        Ok(Wanted { name, task, agent, model, level, project, works_in, ..Wanted::default() })
    }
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
