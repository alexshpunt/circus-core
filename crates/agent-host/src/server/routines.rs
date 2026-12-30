//! The routines for the windows and for `hc routines`. A request of a clown names the terminal of its chat.

use std::sync::Arc;

use anyhow::{Context, Result};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, patch, post},
};
use serde::Deserialize;
use serde_json::{Map, Value};

use super::{Failure, runs::Runner};
use crate::{
    clowns::{Clown, Clowns},
    keeper::{Keepers, Knock},
    routines::{About, By, Listed, Routine, Routines, Run},
    waiting::waiting,
    work::Stale,
};

struct Shared {
    clowns: Arc<Clowns>,
    routines: Arc<Routines>,
    runner: Arc<Runner>,
    /// Know which chat a terminal has.
    keepers: Keepers,
}

pub fn router(clowns: Arc<Clowns>, routines: Arc<Routines>, runner: Arc<Runner>, keepers: Keepers) -> Router {
    Router::new()
        .route("/routines", get(list).post(add))
        .route("/routines/mark", post(mark))
        .route("/routines/{id}", patch(change).delete(remove))
        .route("/routines/{id}/run", post(run))
        .route("/routines/{id}/undo", post(undo))
        .with_state(Arc::new(Shared { clowns, routines, runner, keepers }))
}

#[derive(Deserialize)]
struct Whose {
    /// Without it, the routines of all clowns.
    terminal: Option<String>,
}

async fn list(
    State(shared): State<Arc<Shared>>,
    Query(Whose { terminal }): Query<Whose>,
) -> Result<Json<Vec<Listed>>, Failure> {
    let list = move || {
        let clown = terminal.map(|terminal| shared.clown_in(&terminal)).transpose()?;
        shared.routines.list(clown.as_ref().map(|clown| clown.id.as_str())).map_err(Failure::from)
    };
    Ok(Json(waiting(list).await?))
}

#[derive(Deserialize)]
struct New {
    terminal: String,
    /// Why the clown makes it.
    reason: Option<String>,
    routine: About,
}

/// Only a clown makes a routine. The user asks for it in the chat.
async fn add(
    State(shared): State<Arc<Shared>>,
    Json(New { terminal, reason, routine }): Json<New>,
) -> Result<Json<Routine>, Failure> {
    let add = move || {
        let clown = shared.clown_in(&terminal)?;
        shared.routines.add(&clown.id, routine, By::Clown { reason: reason.as_deref() }).map_err(refused)
    };
    Ok(Json(waiting(add).await?))
}

#[derive(Deserialize)]
struct Change {
    /// The version that the interface read.
    version: i64,
    /// Fields of the routine with their new values.
    #[serde(default)]
    changes: Map<String, Value>,
    on: Option<bool>,
    /// The one of the clown. The user has none.
    terminal: Option<String>,
    reason: Option<String>,
}

async fn change(
    State(shared): State<Arc<Shared>>,
    Path(id): Path<String>,
    Json(Change { version, changes, on, terminal, reason }): Json<Change>,
) -> Result<Json<Routine>, Failure> {
    let change = move || {
        let by = if terminal.is_some() { By::Clown { reason: reason.as_deref() } } else { By::User };
        let mut routine = shared.routines.find(&id)?;
        let mut version = version;
        if !changes.is_empty() {
            routine = shared.routines.change(&id, version, changes, by)?;
            version = routine.version;
        }
        if let Some(on) = on {
            routine = shared.routines.switch(&id, version, on, by)?;
        }
        Ok(routine)
    };
    Ok(Json(waiting(change).await.map_err(refused)?))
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
    let routines = shared.routines.clone();
    let removed = waiting(move || {
        let (routine, runs) = (routines.find(&id)?, routines.runs(&id)?);
        routines.remove(&id, version)?;
        anyhow::Ok((routine, runs))
    });
    let (routine, runs) = removed.await.map_err(refused)?;
    shared.end(routine, runs);
    Ok(StatusCode::NO_CONTENT)
}

/// Takes back what the clown did last. Answers with nothing if the routine is gone with it.
async fn undo(
    State(shared): State<Arc<Shared>>,
    Path(id): Path<String>,
    Query(Known { version }): Query<Known>,
) -> Result<Json<Option<Routine>>, Failure> {
    let routines = shared.routines.clone();
    let undone = waiting(move || {
        let (routine, runs) = (routines.find(&id)?, routines.runs(&id)?);
        anyhow::Ok((routines.undo(&id, version)?, routine, runs))
    });
    let (now, routine, runs) = undone.await.map_err(refused)?;
    if now.is_none() {
        shared.end(routine, runs);
    }
    Ok(Json(now))
}

async fn run(State(shared): State<Arc<Shared>>, Path(id): Path<String>) -> Result<Json<Run>, Failure> {
    let run = shared.runner.start(&id, true).await.map_err(refused)?;
    Ok(Json(run.ok_or_else(|| Failure::refused("The routine works already"))?))
}

#[derive(Deserialize)]
struct Mark {
    /// The terminal of the run.
    terminal: String,
    /// Why the run failed. Without it, the result is important.
    failed: Option<String>,
}

async fn mark(
    State(shared): State<Arc<Shared>>,
    Json(Mark { terminal, failed }): Json<Mark>,
) -> Result<StatusCode, Failure> {
    let mark = move || {
        let Knock { agent, session, .. } = shared.chat_in(&terminal)?;
        let run = shared.routines.run_of(&agent, &session)?.filter(|run| run.ended.is_none());
        let run = run.ok_or_else(|| Failure::refused("You are not in a run of a routine"))?;
        match failed.as_deref().map(str::trim) {
            Some("") => Err(Failure::refused("Say why it failed")),
            Some(reason) => Ok(shared.routines.mark_failed(&run.id, reason)?),
            None => Ok(shared.routines.mark_important(&run.id)?),
        }
    };
    waiting(mark).await?;
    Ok(StatusCode::NO_CONTENT)
}

impl Shared {
    fn chat_in(&self, terminal: &str) -> Result<Knock, Failure> {
        self.keepers.session_in(terminal).ok_or_else(|| Failure::refused("You are not in a chat of Circus"))
    }

    /// A clown can also change its routines while it does one.
    fn clown_in(&self, terminal: &str) -> Result<Clown, Failure> {
        let Knock { agent, session, .. } = self.chat_in(terminal)?;
        if let Some(clown) = self.clowns.of_chat(&agent, &session)? {
            return Ok(clown);
        }
        let run = self.routines.run_of(&agent, &session)?.ok_or_else(|| {
            Failure::refused("You are not a clown. Only a clown has routines, and your user can make one in Circus")
        })?;
        let routine = self.routines.find(&run.routine)?;
        Ok(self.clowns.find(&routine.clown)?.context("The clown does not exist any more")?)
    }

    /// The window does not wait for the end of the chats.
    fn end(&self, routine: Routine, runs: Vec<Run>) {
        let runner = self.runner.clone();
        tokio::spawn(async move { runner.end(runs, &routine).await });
    }
}

/// The text of a wrong wish is for the one who asked, and only an old version is a conflict.
fn refused(error: anyhow::Error) -> Failure {
    if error.is::<Stale>() { error.into() } else { Failure::refused(format!("{error:#}")) }
}
