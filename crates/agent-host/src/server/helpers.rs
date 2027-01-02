//! The chats that an agent starts for its own work. The agent asks for them with `circus agents start`.

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use anyhow::Result;
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Failure, Host, Slot, files::from_home, titles::set_title};
use crate::{
    connection::Connection,
    instructions::Instructions,
    journal::{Direction, Entry},
    keeper::{Keepers, Knock},
    list::Chat,
    options::{can_change, choose},
};

/// An agent can load many extensions and servers at its start.
pub(super) const OPEN_LIMIT: Duration = Duration::from_secs(120);
/// The note in the journal about a new or closed helper, or about one with another owner or another person to talk with.
const HELPERS_CHANGED: &str = "_circus/helpers_changed";

#[derive(Deserialize)]
pub struct Wanted {
    /// The terminal of the agent that asks.
    owner: Option<String>,
    /// The ID of the new agent. Without it, the same one as the owner.
    agent: Option<String>,
    /// From the home folder, which is also the default.
    #[serde(default)]
    folder: PathBuf,
    /// What the user chose for every new session of this agent, by the ID of the option. An agent on another computer
    /// brings it from there. Without it, the settings here count.
    usual: Option<BTreeMap<String, Value>>,
    /// The helper knows everything from the conversation of its owner.
    #[serde(default)]
    fork: bool,
    /// The name of the chat until the helper gives it another one.
    #[serde(default)]
    title: Option<String>,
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
    /// The helper works without the wanted title.
    #[serde(skip_serializing_if = "Option::is_none")]
    untitled_because: Option<String>,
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

/// An agent here gets a helper on a machine.
#[derive(Deserialize)]
pub struct Afar {
    /// The terminal of the agent.
    owner: String,
    machine: String,
}

/// Answers with the chat of the owner, by which the machine knows it.
pub async fn add_machine(State(host): State<Arc<Host>>, Json(wanted): Json<Afar>) -> Result<Json<Chat>, Failure> {
    let keepers = host.keepers().ok_or_else(|| Failure::refused("The agents have no terminals for helpers"))?;
    let Some(Knock { agent, session, .. }) = keepers.session_in(&wanted.owner) else {
        return Err(Failure::refused("Only a chat of Circus can have a helper with a chat on another machine"));
    };
    keepers.add_machine(&session, &wanted.machine)?;
    host.announce_helper(&agent, &session)?;
    Ok(Json(Chat { agent, session }))
}

/// A window looks for helpers there, also when no chat in its list uses the machine.
pub async fn machines(State(host): State<Arc<Host>>) -> Result<Json<BTreeSet<String>>, Failure> {
    Ok(Json(host.keepers().map(|keepers| keepers.machines()).transpose()?.unwrap_or_default()))
}

pub async fn give_back(State(host): State<Arc<Host>>, Path(session): Path<String>) -> Result<StatusCode, Failure> {
    let keepers = host.keepers().ok_or_else(|| Failure::refused("The agents have no terminals for helpers"))?;
    keepers.give_back(&session).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn start(State(host): State<Arc<Host>>, Json(wanted): Json<Wanted>) -> Result<Json<Helper>, Failure> {
    Ok(Json(host.start_helper(wanted).await?))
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
    pub(super) fn keepers(&self) -> Option<Keepers> {
        self.agents().iter().find_map(|slot| slot.spec.keepers.clone())
    }

    /// All agents have the same ones.
    pub(super) fn instructions(&self) -> Option<Arc<Instructions>> {
        self.agents().iter().find_map(|slot| slot.spec.instructions.clone())
    }

    /// An agent on another computer sees only the agents there, so the failure names those of this machine.
    fn slot_for_afar(&self, agent: &str) -> Result<Arc<Slot>, Failure> {
        let found = self.slot(agent);
        if found.as_ref().is_ok_and(|slot| slot.spec.is_installed()) {
            return found;
        }
        let agents = self.agents();
        let here: Vec<_> =
            agents.iter().filter(|slot| slot.spec.is_installed()).map(|slot| slot.spec.id.as_str()).collect();
        let here = if here.is_empty() { "no agents".to_owned() } else { here.join(", ") };
        let Failure { status, message } = Failure::unknown_agent(agent);
        Err(Failure { status, message: format!("{message} there. It has {here}") })
    }

    async fn start_helper(&self, wanted: Wanted) -> Result<Helper, Failure> {
        let owner = wanted.owner.as_ref().and_then(|terminal| self.keepers()?.session_in(terminal));
        let agent = wanted.agent.as_ref().or(owner.as_ref().map(|owner| &owner.agent));
        let agent = agent.ok_or_else(|| Failure::refused("Name the agent: you are not in a chat of Circus"))?;
        let slot = match wanted.usual {
            Some(_) => self.slot_for_afar(agent)?,
            None => self.slot(agent)?,
        };
        let Some(keepers) = slot.spec.keepers.clone() else {
            return Err(Failure::refused(format!("{} has no terminals for helpers", slot.spec.name)));
        };

        let title = wanted.title.as_deref().map(str::trim);
        if title == Some("") {
            return Err(Failure::refused("The title is empty"));
        }

        let home = env::home_dir().unwrap_or_default();
        // Without the slash at the end that an empty folder leaves.
        let folder: PathBuf = home.join(from_home(&wanted.folder, &home)).components().collect();
        let mut params = json!({ "cwd": folder, "mcpServers": [] });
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
        let options = wanted.options.iter().map(|(name, value)| (name.as_str(), value));
        let set = async {
            let mut known = set_options(&connection, &session, opened["configOptions"].take(), model).await?;
            // A fork goes on with the values of its owner.
            if !wanted.fork {
                known = match &wanted.usual {
                    Some(usual) => set_known_options(&connection, &session, known, usual).await,
                    None => self.set_usual_options(&connection, agent, &session, known).await,
                };
            }
            set_options(&connection, &session, known, options).await
        };
        if let Err(failure) = set.await {
            // A helper with another model than asked for is of no use.
            let _ = connection.ask("session/close", json!({ "sessionId": session }), OPEN_LIMIT).await;
            return Err(failure);
        }
        let untitled_because = match title {
            Some(title) => set_title(&connection, &session, title).await.err().map(|failure| failure.message),
            None => None,
        };
        let terminal = keepers.terminal_of(&session).await?;
        keepers.set_owner(&session, wanted.owner.as_deref())?;
        self.announce_helper(agent, &session)?;
        Ok(Helper { agent: agent.clone(), session, terminal, untitled_because })
    }

    /// Sets what the user chose for every new session of this agent.
    pub(super) async fn set_usual_options(
        &self,
        connection: &Connection,
        agent: &str,
        session: &str,
        known: Value,
    ) -> Value {
        let settings = self.settings.get();
        set_known_options(connection, session, known, settings.agent_options.get(agent).into_iter().flatten()).await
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

/// A value that the agent does not take is no reason to refuse the helper.
async fn set_known_options<'a>(
    connection: &Connection,
    session: &str,
    mut known: Value,
    wanted: impl IntoIterator<Item = (&'a String, &'a Value)>,
) -> Value {
    for (id, value) in wanted {
        if !can_change(&known, id, value) {
            continue;
        }
        match set_option(connection, session, id, value).await {
            Ok(now) => known = now,
            Err(failure) => eprintln!("A helper starts without an option of the user: {}", failure.message),
        }
    }
    known
}

pub(super) async fn set_options(
    connection: &Connection,
    session: &str,
    mut known: Value,
    wanted: impl Iterator<Item = (&str, &String)>,
) -> Result<Value, Failure> {
    for (name, value) in wanted {
        let (id, value) = choose(&known, name, value).map_err(Failure::refused)?;
        known = set_option(connection, session, &id, &value).await?;
    }
    Ok(known)
}

/// Returns all options as they are now.
async fn set_option(connection: &Connection, session: &str, id: &str, value: &Value) -> Result<Value, Failure> {
    let kind = if value.is_boolean() { "boolean" } else { "id" };
    let params = json!({ "sessionId": session, "configId": id, "type": kind, "value": value });
    let mut set = connection.ask("session/set_config_option", params, OPEN_LIMIT).await?;
    Ok(set["configOptions"].take())
}

impl Failure {
    pub(super) fn refused(message: impl Into<String>) -> Self {
        Self { status: StatusCode::BAD_REQUEST, message: message.into() }
    }
}
