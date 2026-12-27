//! The chats that an agent starts for its own work. The agent asks for them with `hc agents start`.

use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};

use anyhow::Result;
use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Failure, Host};
use crate::{connection::Connection, options::choose};

/// An agent can load many extensions and servers at its start.
const OPEN_LIMIT: Duration = Duration::from_secs(120);

#[derive(Deserialize)]
pub struct Wanted {
    /// The terminal of the agent that asks.
    owner: Option<String>,
    /// The ID of the new agent. Without it, the same one as the owner.
    agent: Option<String>,
    folder: PathBuf,
    /// The helper knows everything from the conversation of its owner.
    #[serde(default)]
    fork: bool,
    #[serde(default)]
    model: Option<String>,
    /// Other options of the session, by their ID or category.
    #[serde(default)]
    options: BTreeMap<String, String>,
}

#[derive(Serialize)]
pub struct Helper {
    agent: String,
    session: String,
    terminal: String,
}

pub async fn start(State(host): State<Arc<Host>>, Json(wanted): Json<Wanted>) -> Result<Json<Helper>, Failure> {
    Ok(Json(host.start_helper(wanted).await?))
}

impl Host {
    async fn start_helper(&self, wanted: Wanted) -> Result<Helper, Failure> {
        let mut keepers = self.agents.iter().filter_map(|slot| slot.spec.keepers.as_ref());
        // All agents have the same keepers.
        let owner = wanted.owner.as_ref().and_then(|terminal| keepers.next()?.session_in(terminal));
        let agent = wanted.agent.as_ref().or(owner.as_ref().map(|owner| &owner.agent));
        let agent = agent.ok_or_else(|| Failure::refused("Name the agent: you are not in a chat of Circus"))?;
        let slot = self.slot(agent)?;
        let Some(keepers) = &slot.spec.keepers else {
            return Err(Failure::refused(format!("{} has no terminals for helpers", slot.spec.name)));
        };

        let mut params = json!({ "cwd": wanted.folder, "mcpServers": [] });
        let mut method = "session/new";
        if wanted.fork {
            let Some(owner) = owner.as_ref().filter(|owner| owner.agent == *agent) else {
                return Err(Failure::refused("Only a chat of Circus with the same agent can be forked"));
            };
            method = "session/fork";
            params["sessionId"] = owner.session.as_str().into();
        }

        let connection = self.running(slot).await?;
        let mut opened = connection.ask(method, params, OPEN_LIMIT).await?;
        let session = opened["sessionId"].as_str().unwrap_or_default().to_owned();
        // The other options can depend on the model.
        let model = wanted.model.iter().map(|model| ("model", model));
        let options = model.chain(wanted.options.iter().map(|(name, value)| (name.as_str(), value)));
        if let Err(failure) = set_options(&connection, &session, opened["configOptions"].take(), options).await {
            // A helper with another model than asked for is of no use.
            let _ = connection.ask("session/close", json!({ "sessionId": session }), OPEN_LIMIT).await;
            return Err(failure);
        }
        let terminal = keepers.terminal_of(&session).await?;
        Ok(Helper { agent: agent.clone(), session, terminal })
    }
}

async fn set_options(
    connection: &Connection,
    session: &str,
    mut known: Value,
    wanted: impl Iterator<Item = (&str, &String)>,
) -> Result<(), Failure> {
    for (name, value) in wanted {
        let (id, value) = choose(&known, name, value).map_err(Failure::refused)?;
        let kind = if value.is_boolean() { "boolean" } else { "id" };
        let params = json!({ "sessionId": session, "configId": id, "type": kind, "value": value });
        let mut set = connection.ask("session/set_config_option", params, OPEN_LIMIT).await?;
        known = set["configOptions"].take();
    }
    Ok(())
}

impl Failure {
    fn refused(message: impl Into<String>) -> Self {
        Self { status: StatusCode::BAD_REQUEST, message: message.into() }
    }
}
