//! The extensions in the folders of projects, for the windows and for `circus`: which of them the user trusts, and which
//! count for a chat.

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use anyhow::Result;
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post, put},
};
use serde::{Deserialize, Serialize};

use super::Failure;
use crate::{
    extensions::{
        Extensions, Switches,
        commands::Problem,
        packages::Installed,
        projects::{self, Scope},
    },
    instructions::Instructions,
    keeper::Keepers,
    list::{Caller, Chat, List},
    name::Name,
    summaries::SettingsFile,
    waiting::waiting,
};

/// Finds the extensions that projects add to a chat.
#[derive(Clone)]
pub struct Scopes {
    pub extensions: Extensions,
    pub settings: Arc<SettingsFile>,
    pub instructions: Arc<Instructions>,
    pub list: Arc<List>,
    pub keepers: Keepers,
}

/// An extension in the folder of a project.
#[derive(Serialize)]
struct InProject {
    /// The row of the project.
    project: String,
    /// Tells two extensions with the same name apart.
    id: String,
    name: Name,
    title: Option<String>,
    folder: PathBuf,
    /// Nothing if the user has to decide.
    trusted: Option<bool>,
    /// An extension for all projects has the name already, so this one does not work.
    is_taken: bool,
    /// Empty without the trust.
    packages: BTreeMap<Name, Installed>,
}

#[derive(Serialize)]
struct Broken {
    project: String,
    #[serde(flatten)]
    problem: Problem,
}

#[derive(Serialize)]
struct All {
    extensions: Vec<InProject>,
    problems: Vec<Broken>,
}

#[derive(Deserialize)]
struct Answer {
    /// As the host told it.
    folder: PathBuf,
    /// Nothing takes the answer back, so the user has to decide again.
    trusted: Option<bool>,
}

#[derive(Deserialize)]
struct Choice {
    /// The row of the project.
    project: String,
    name: Name,
    /// Nothing for the choice of all projects.
    on: Option<bool>,
}

/// Who runs `circus`, and where.
#[derive(Deserialize)]
struct Asking {
    folder: PathBuf,
    terminal: Option<String>,
}

/// What counts for the one who asks, on top of the extensions for all projects.
#[derive(Serialize)]
struct Here {
    extensions: Vec<Added>,
    /// The names of all that are off.
    off: Vec<String>,
}

#[derive(Serialize)]
struct Added {
    name: Name,
    id: String,
    folder: PathBuf,
}

pub fn router(scopes: Scopes) -> Router {
    Router::new()
        .route("/extensions/projects", get(tell_all))
        .route("/extensions/trust", put(trust))
        .route("/extensions/choice", put(choose))
        .route("/extensions/here", post(tell_here))
        .with_state(scopes)
}

async fn tell_all(State(scopes): State<Scopes>) -> Result<Json<All>, Failure> {
    Ok(Json(waiting(move || scopes.all()).await?))
}

/// The user trusts the code of one extension. An edit of it needs no new answer, because the agents of the project write
/// it.
async fn trust(
    State(scopes): State<Scopes>,
    Json(Answer { folder, trusted }): Json<Answer>,
) -> Result<StatusCode, Failure> {
    waiting(move || {
        // The trust counts for what the user saw, and not for a folder that can appear later.
        if trusted == Some(true) && !scopes.all()?.extensions.iter().any(|extension| extension.folder == folder) {
            return Err(Failure::refused(format!("No project has an extension in {}", folder.display())));
        }
        scopes.settings.trust_extension(folder, trusted)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn choose(
    State(scopes): State<Scopes>,
    Json(Choice { project, name, on }): Json<Choice>,
) -> Result<StatusCode, Failure> {
    waiting(move || scopes.settings.switch_extension(&project, &name, on)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn tell_here(
    State(scopes): State<Scopes>,
    Json(Asking { folder, terminal }): Json<Asking>,
) -> Result<Json<Here>, Failure> {
    let here = move || {
        let caller = Caller::in_terminal(&scopes.keepers, terminal.as_deref());
        let projects = scopes.instructions.projects_around_caller(&caller, &folder)?;
        let switches = scopes.switches();
        let extensions = switches.on_in(&projects).into_iter();
        let extensions = extensions.map(|found| Added { id: found.id(), name: found.name, folder: found.folder });
        Ok::<_, anyhow::Error>(Here { extensions: extensions.collect(), off: switches.off_in(&projects) })
    };
    Ok(Json(waiting(here).await?))
}

impl Scopes {
    fn switches(&self) -> Switches {
        Switches::new(self.extensions.clone(), self.settings.clone())
    }

    /// What the projects of a chat change for it.
    pub async fn of_chat(self, chat: Chat) -> Result<Scope> {
        waiting(move || Ok(self.switches().scope_in(&self.instructions.projects_around(Some(&chat), None)?))).await
    }

    pub fn of_all_projects(&self) -> Scope {
        Scope { added: Vec::new(), off: self.settings.get().extensions_off }
    }

    /// The same for who runs `circus` in this folder. Someone who is in no chat gets those of the project with the folder.
    pub async fn of_caller(self, terminal: Option<String>, folder: PathBuf) -> Result<Scope> {
        waiting(move || {
            // Most users have none, and then a command does not wait for the list.
            let settings = self.settings.get();
            let has_added = settings.extensions_trusted.values().any(|is_trusted| *is_trusted);
            if !has_added && settings.extensions_in_projects.is_empty() {
                return Ok(self.of_all_projects());
            }
            let caller = Caller::in_terminal(&self.keepers, terminal.as_deref());
            Ok(self.switches().scope_in(&self.instructions.projects_around_caller(&caller, &folder)?))
        })
        .await
    }

    fn all(&self) -> Result<All> {
        let answers = self.settings.get().extensions_trusted;
        let (mut extensions, mut problems) = (Vec::new(), Vec::new());
        let folders: BTreeMap<_, _> = self.list.own_folders()?.into_iter().collect();
        for (project, folder) in folders {
            let (found, broken) = projects::find(&folder);
            extensions.extend(found.into_iter().map(|found| {
                let trusted = answers.get(&found.folder).copied();
                let is_trusted = trusted == Some(true);
                InProject {
                    project: project.clone(),
                    id: found.id(),
                    trusted,
                    is_taken: self.extensions.takes(&found.name),
                    packages: if is_trusted { self.extensions.packages_of(&found) } else { BTreeMap::new() },
                    name: found.name,
                    title: found.title,
                    folder: found.folder,
                }
            }));
            problems.extend(broken.into_iter().map(|problem| Broken { project: project.clone(), problem }));
        }
        Ok(All { extensions, problems })
    }
}
