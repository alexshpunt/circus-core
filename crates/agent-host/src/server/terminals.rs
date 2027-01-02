//! The terminals of the agents and of the user. A server can print for days, so the output goes only to a window that
//! asks.

use std::{env, path::PathBuf, sync::Arc};

use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{join, sync::broadcast::error::RecvError};
use uuid::Uuid;

use super::{Failure, Host, files::from_home};
use crate::{
    journal::{Direction, Entry},
    keeper::{Chat, ListedShell, Size},
};

/// The note in the journal that the list of the terminals of the user is another one.
const SHELLS_CHANGED: &str = "_circus/shells_changed";
/// The note that a program in such a terminal has something to tell.
const SHELL_NOTIFIED: &str = "_circus/shell_notified";

#[derive(Deserialize)]
pub struct Wanted {
    /// The window chooses it, so that it can show the terminal before the answer.
    id: Uuid,
    chat: String,
    folder: PathBuf,
}

impl Host {
    /// Tells the windows about each new and ended terminal of the user and about each notification from one, until the
    /// host ends.
    pub async fn follow_shells(&self) {
        let Some(keepers) = self.keepers() else {
            return;
        };
        let mut notices = keepers.shell_notices();
        let pass_notices = async {
            loop {
                match notices.recv().await {
                    Ok(notice) => self.note(SHELL_NOTIFIED, json!(notice)),
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => break,
                }
            }
        };
        join!(keepers.follow_shells(|| self.note(SHELLS_CHANGED, json!({}))), pass_notices);
    }

    fn note(&self, method: &str, params: Value) {
        let message = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        // No agent has a part in it.
        let entry = Entry { message: Some(message), ..Entry::new("", Direction::Host) };
        if let Err(error) = self.journal.append(&entry) {
            println!("The windows do not know about the terminals of the user: {error:#}");
        }
    }
}

/// The terminals that the user started, in all chats.
pub async fn list_shells(State(host): State<Arc<Host>>) -> Json<Option<Vec<ListedShell>>> {
    Json(host.keepers().and_then(|keepers| keepers.shells()))
}

/// Starts the shell of the user in a chat.
pub async fn start_shell(
    State(host): State<Arc<Host>>,
    Json(Wanted { id, chat, folder }): Json<Wanted>,
) -> Result<Json<ListedShell>, Failure> {
    let keepers = host.keepers().ok_or_else(|| Failure::refused("This machine has no terminals for the user"))?;
    // Without a slash at the end, because the shell shows its folder in the prompt.
    let folder: PathBuf = from_home(&folder, &env::home_dir().unwrap_or_default()).components().collect();
    Ok(Json(keepers.start_shell(&id.to_string(), &chat, &folder).await?))
}

/// Ends a terminal of the user, or takes away one that failed.
pub async fn end_shell(State(host): State<Arc<Host>>, Path(id): Path<String>) -> Result<StatusCode, Failure> {
    let is_ended = host.keepers().ok_or_else(gone)?.end_shell(&id).await?;
    is_ended.then_some(StatusCode::NO_CONTENT).ok_or_else(gone)
}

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
