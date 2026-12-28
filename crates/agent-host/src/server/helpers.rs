//! The chats that an agent starts for its own work. The agent asks for them with `hc agents start`.

use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};

use anyhow::Result;
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Failure, Host};
use crate::{
    connection::Connection,
    journal::{Direction, Entry},
    keeper::{Keepers, Knock},
    options::choose,
    profiles::{self, Choice, Profile},
};

/// An agent can load many extensions and servers at its start.
const OPEN_LIMIT: Duration = Duration::from_secs(120);
/// The note in the journal about a new or closed helper, or about one with another owner or another person to talk with.
const HELPERS_CHANGED: &str = "_circus/helpers_changed";

#[derive(Clone, Deserialize)]
pub struct Wanted {
    /// The terminal of the agent that asks.
    owner: Option<String>,
    /// The name of a [profile](crate::profiles::Profile). What else is wanted wins over it.
    #[serde(default)]
    profile: Option<String>,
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
    /// What the profile tells it before the task.
    #[serde(skip_serializing_if = "Option::is_none")]
    instructions: Option<String>,
    /// Why the first choice of the profile did not start. This one is its fallback.
    #[serde(skip_serializing_if = "Option::is_none")]
    fallback_because: Option<String>,
}

/// What a window needs to show a helper under its owner.
#[derive(Serialize)]
pub struct Listed {
    agent: String,
    session: String,
    folder: String,
    title: Option<String>,
    owner: Option<Owner>,
    /// The user wrote to it, so its owner hears nothing from it until the user gives it back.
    with_user: bool,
}

#[derive(Serialize)]
struct Owner {
    agent: String,
    session: String,
}

pub async fn list(State(host): State<Arc<Host>>) -> Result<Json<Vec<Listed>>, Failure> {
    Ok(Json(host.helpers()?))
}

pub async fn give_back(State(host): State<Arc<Host>>, Path(session): Path<String>) -> Result<StatusCode, Failure> {
    let keepers = host.keepers().ok_or_else(|| Failure::refused("The agents have no terminals for helpers"))?;
    keepers.give_back(&session).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn start(State(host): State<Arc<Host>>, Json(wanted): Json<Wanted>) -> Result<Json<Helper>, Failure> {
    Ok(Json(host.start_helper(wanted).await?))
}

pub async fn list_profiles(State(host): State<Arc<Host>>) -> Json<Vec<Profile>> {
    Json(profiles::offered(host.settings.get()))
}

impl Wanted {
    /// Adds what the agent did not choose itself.
    fn with(mut self, choice: Choice) -> Self {
        // Another agent has other models.
        if self.agent.as_ref().is_some_and(|agent| *agent != choice.agent) {
            return self;
        }
        self.agent = Some(choice.agent);
        self.model = self.model.or(choice.model);
        if let Some(effort) = choice.effort {
            self.options.entry("effort".to_owned()).or_insert(effort);
        }
        self
    }
}

impl Host {
    /// Tells the windows about helpers that agents claim, release or give back, until the host ends.
    pub async fn follow_helpers(&self) {
        let Some(keepers) = self.keepers() else {
            return;
        };
        let changed = |chat: &Knock| {
            if let Err(error) = self.announce_helper(&chat.agent, &chat.session) {
                println!("The windows do not know about {}: {error:#}", chat.session);
            }
        };
        keepers.follow_relations(changed).await;
    }

    /// All agents have the same keepers.
    pub(super) fn keepers(&self) -> Option<&Keepers> {
        self.agents.iter().find_map(|slot| slot.spec.keepers.as_ref())
    }

    async fn start_helper(&self, wanted: Wanted) -> Result<Helper, Failure> {
        let Some(name) = &wanted.profile else {
            return self.open_helper(wanted).await;
        };
        let profile = profiles::find(self.settings.get(), name).map_err(Failure::refused)?;
        // The fallback stands in for the choice of the user, and not for one of the agent.
        let is_own_choice = wanted.agent.is_some() || wanted.model.is_some();
        let fallback = profile.fallback.filter(|_| !is_own_choice).map(|fallback| wanted.clone().with(fallback));

        let mut helper = match (self.open_helper(wanted.with(profile.first)).await, fallback) {
            (Err(first), Some(fallback)) => {
                let both = |second: Failure| {
                    Failure::refused(format!(
                        "{}\nThe fallback did not start either: {}",
                        first.message, second.message
                    ))
                };
                let started = self.open_helper(fallback).await.map_err(both)?;
                Helper { fallback_because: Some(first.message), ..started }
            }
            (first, _) => first?,
        };
        helper.instructions = profile.instructions;
        Ok(helper)
    }

    async fn open_helper(&self, wanted: Wanted) -> Result<Helper, Failure> {
        let owner = wanted.owner.as_ref().and_then(|terminal| self.keepers()?.session_in(terminal));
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
        keepers.set_owner(&session, wanted.owner.as_deref())?;
        self.announce_helper(agent, &session)?;
        Ok(Helper { agent: agent.clone(), session, terminal, instructions: None, fallback_because: None })
    }

    /// The windows ask for the list again.
    pub(super) fn announce_helper(&self, agent: &str, session: &str) -> Result<()> {
        let message = json!({ "jsonrpc": "2.0", "method": HELPERS_CHANGED, "params": { "sessionId": session } });
        self.journal.append(&Entry { message: Some(message), ..Entry::new(agent, Direction::Host) })?;
        Ok(())
    }

    fn helpers(&self) -> Result<Vec<Listed>> {
        let Some(keepers) = self.keepers() else {
            return Ok(Vec::new());
        };
        let listed = keepers.helpers()?.into_iter().map(|helper| Listed {
            agent: helper.session.agent,
            session: helper.session.session,
            folder: helper.session.folder,
            title: helper.title,
            owner: helper.owner.map(|owner| Owner { agent: owner.agent, session: owner.session }),
            with_user: helper.with_user,
        });
        Ok(listed.collect())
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
    pub(super) fn refused(message: impl Into<String>) -> Self {
        Self { status: StatusCode::BAD_REQUEST, message: message.into() }
    }
}
