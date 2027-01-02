//! The agents on this machine and their installation, for the first start and the settings of a window.

use std::{env, path::PathBuf, sync::Arc};

use axum::{
    Json,
    extract::{Path, Query, State},
};
use futures_util::future;
use serde::Deserialize;
use uuid::Uuid;

use super::{Failure, Host, files::from_home};
use crate::{
    installs::{self, Installed},
    keeper::ListedShell,
};

/// An install is a terminal of the user. Its list shows this in place of a chat, with the agent after it.
const OF_INSTALL: &str = "install:";

#[derive(Deserialize)]
pub struct Wanted {
    /// The window chooses it, as for a shell.
    id: Uuid,
    folder: PathBuf,
}

#[derive(Deserialize)]
pub struct Asked {
    /// The start of a window needs only the programs.
    #[serde(default)]
    versions: bool,
}

/// Looks again at each request, because the user can install an agent anywhere.
pub async fn list(State(host): State<Arc<Host>>, Query(asked): Query<Asked>) -> Json<Vec<Installed>> {
    let agents = host.agents();
    let found = agents.iter().map(async |slot| {
        let mut found = installs::look(&slot.spec.id, asked.versions).await?;
        if asked.versions {
            found.chat_version =
                slot.spec.programs.as_ref().and_then(|programs| programs.bundled_version(&slot.spec.id));
        }
        Some(found)
    });
    let found = future::join_all(found).await;
    Json(found.into_iter().flatten().collect())
}

/// Runs the command that [`list`] tells. The window cannot choose another one here.
pub async fn start(
    State(host): State<Arc<Host>>,
    Path(agent): Path<String>,
    Json(Wanted { id, folder }): Json<Wanted>,
) -> Result<Json<ListedShell>, Failure> {
    host.slot(&agent)?;
    let command = installs::command_for(&agent).ok_or_else(|| Failure::refused("This agent has no installer here"))?;
    let keepers = host.keepers().ok_or_else(|| Failure::refused("This machine has no terminals for the user"))?;
    let folder = from_home(&folder, &env::home_dir().unwrap_or_default());
    let place = format!("{OF_INSTALL}{agent}");
    Ok(Json(keepers.run_in_shell(&id.to_string(), &place, &folder, &installs::shell_command(&command)).await?))
}
