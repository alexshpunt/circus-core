//! The title that an agent gives its own chat with `circus agents rename`, or a helper with `circus agents start --title`.

use std::{sync::Arc, time::Duration};

use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{Failure, Host};
use crate::connection::Connection;

/// The agent works while it renames its chat, so the answer can wait for a step of its own.
const RENAME_LIMIT: Duration = Duration::from_secs(30);
/// After a restart the host opens the sessions of all windows at the same time.
const OPEN_LIMIT: Duration = Duration::from_secs(60);

#[derive(Deserialize)]
pub struct Wanted {
    /// The terminal of the agent that asks.
    terminal: String,
    title: String,
}

#[derive(Serialize)]
pub struct Renamed {
    agent: String,
    session: String,
    title: String,
}

pub async fn rename(State(host): State<Arc<Host>>, Json(wanted): Json<Wanted>) -> Result<Json<Renamed>, Failure> {
    Ok(Json(host.rename_chat(wanted).await?))
}

pub(super) async fn set_title(connection: &Connection, session: &str, title: &str) -> Result<(), Failure> {
    connection.ask("session/set_title", json!({ "sessionId": session, "title": title }), RENAME_LIMIT).await?;
    Ok(())
}

impl Host {
    /// The windows hear of the title from the agent, as when it finds one by itself.
    async fn rename_chat(&self, wanted: Wanted) -> Result<Renamed, Failure> {
        let title = wanted.title.trim();
        if title.is_empty() {
            return Err(Failure::refused("The title is empty"));
        }
        let chat = self.keepers().and_then(|keepers| keepers.session_in(&wanted.terminal));
        let chat = chat.ok_or_else(|| Failure::refused("You are not in a chat of Circus"))?;
        let connection = self.running(self.slot(&chat.agent)?).await?;
        if set_title(&connection, &chat.session, title).await.is_err() {
            // The agents work on during a restart of the host, and the new host has not opened their sessions yet.
            let session = json!({ "sessionId": chat.session, "cwd": chat.folder, "mcpServers": [] });
            connection.ask("session/resume", session, OPEN_LIMIT).await?;
            set_title(&connection, &chat.session, title).await?;
        }
        Ok(Renamed { agent: chat.agent, session: chat.session, title: title.to_owned() })
    }
}
