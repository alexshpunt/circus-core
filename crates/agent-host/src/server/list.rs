//! The list of projects and chats for the windows of all apps.

use std::sync::Arc;

use anyhow::Result;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::StatusCode,
    routing::{delete, get, post},
};
use serde::Deserialize;
use serde_json::json;

use super::{Failure, MAX_MESSAGE_BYTES};
use crate::{
    history::{Conversation, Store},
    journal::{Direction, Entry, Journal},
    list::{Answer, Copy, Import, List, Operation, Snapshot},
    waiting::waiting,
};

/// The note in the journal that the windows have to ask for the changes. It has no text of the user.
const LIST_CHANGED: &str = "_circus/list_changed";

struct Shared {
    list: Arc<List>,
    journal: Arc<Journal>,
    store: Arc<Store>,
}

pub fn router(list: Arc<List>, journal: Arc<Journal>, store: Arc<Store>) -> Router {
    Router::new()
        .route("/list", get(read))
        .route("/list/changes", post(change))
        .route("/list/imports", post(import))
        .route("/list/imports/{*id}", delete(take_back))
        .route("/list/restore", post(restore))
        .layer(DefaultBodyLimit::max(MAX_MESSAGE_BYTES))
        .with_state(Arc::new(Shared { list, journal, store }))
}

#[derive(Deserialize)]
struct Known {
    #[serde(default)]
    after: i64,
}

async fn read(
    State(shared): State<Arc<Shared>>,
    Query(Known { after }): Query<Known>,
) -> Result<Json<Snapshot>, Failure> {
    Ok(Json(waiting(move || shared.list.read(after)).await?))
}

async fn change(State(shared): State<Arc<Shared>>, Json(operation): Json<Operation>) -> Result<Json<Answer>, Failure> {
    waiting(move || {
        let answer = shared.list.change(operation)?;
        // The change is in the list already, so a fault here must not look like a fault of it.
        if let Err(error) = shared.close_removed(&answer) {
            eprintln!("The pictures of a removed chat stay in the history: {error:#}");
        }
        shared.tell(answer)
    })
    .await
}

async fn import(State(shared): State<Arc<Shared>>, Json(import): Json<Import>) -> Result<Json<Answer>, Failure> {
    waiting(move || shared.tell(shared.list.import(import)?)).await
}

async fn restore(State(shared): State<Arc<Shared>>, Json(copy): Json<Copy>) -> Result<Json<Answer>, Failure> {
    waiting(move || shared.tell(shared.list.restore(copy)?)).await
}

async fn take_back(State(shared): State<Arc<Shared>>, Path(id): Path<String>) -> Result<Json<Answer>, Failure> {
    waiting(move || match shared.list.take_back(&id)? {
        Some(answer) => shared.tell(answer),
        None => {
            let message = "The list changed after this import, or it is not there".to_owned();
            Err(Failure { status: StatusCode::CONFLICT, message })
        }
    })
    .await
}

impl Shared {
    /// A window sends an operation again after a lost connection, so this also works for one that is not new.
    fn close_removed(&self, answer: &Answer) -> Result<()> {
        let chats = self.list.removed_by(answer)?;
        for chat in &chats {
            self.store.let_pictures_go(Conversation { agent: &chat.agent, session: &chat.session })?;
        }
        if !chats.is_empty() {
            self.store.empty_pictures_soon();
        }
        Ok(())
    }

    fn tell(&self, answer: Answer) -> Result<Json<Answer>, Failure> {
        if answer.is_news {
            let params = json!({ "rev": answer.about.rev });
            let message = json!({ "jsonrpc": "2.0", "method": LIST_CHANGED, "params": params });
            // No agent has a part in it.
            self.journal.append(&Entry { message: Some(message), ..Entry::new("", Direction::Host) })?;
        }
        Ok(Json(answer))
    }
}
