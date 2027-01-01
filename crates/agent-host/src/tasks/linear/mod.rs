//! The tasks and Linear. Circus is the main place: the tasks of a Linear project come here once, and later only those that
//! the GitHub receiver makes there. If the user wants it, Linear gets a copy of what the agents do. No agent waits for it.

mod client;
mod copy;
mod import;
mod issue;
mod milestones;
mod rounds;

use std::{
    collections::HashMap,
    num::NonZeroU32,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use self::client::Account;
pub use self::{
    client::Linear,
    import::Imported,
    rounds::{Rounds, TABLE as ROUNDS_TABLE},
};
use super::{NO_PROJECT, Reader, Refused, TASKS, Tasks};
use crate::{
    list::{Access, Caller},
    waiting::waiting,
};

/// `sent` is the version of the task that Linear has. An imported task has it from the beginning.
/// `known` is what the issue had then, so a newer text of a person in Linear stays.
pub const TABLES: &str = "
    CREATE TABLE task_linear_projects (
        project TEXT PRIMARY KEY,
        linear TEXT NOT NULL UNIQUE,
        name TEXT NOT NULL,
        workspace TEXT NOT NULL,
        team TEXT NOT NULL,
        folder TEXT NOT NULL,
        copies INTEGER NOT NULL DEFAULT 0
    ) STRICT;
    CREATE TABLE task_linear (
        id TEXT PRIMARY KEY,
        version INTEGER NOT NULL,
        issue TEXT NOT NULL UNIQUE,
        imported INTEGER NOT NULL,
        team TEXT,
        url TEXT,
        known TEXT,
        sent INTEGER NOT NULL DEFAULT 0,
        copied TEXT,
        fault TEXT,
        tries INTEGER NOT NULL DEFAULT 0,
        later TEXT
    ) STRICT;
    CREATE TABLE task_linear_looks (workspace TEXT PRIMARY KEY, seen TEXT NOT NULL) STRICT;
";

/// The Linear project of a project.
struct Link {
    project: String,
    /// The ID of the project in Linear.
    linear: String,
    name: String,
    workspace: String,
    /// New tasks get into it.
    team: String,
    folder: PathBuf,
    copies: bool,
}

/// What the reader of a task sees of its copy.
#[derive(Clone, Debug, Serialize)]
pub struct Copied {
    /// Nothing before the first copy.
    pub url: Option<String>,
    /// The time of the last copy.
    pub copied: Option<String>,
    /// Why Linear does not have the last change.
    pub fault: Option<String>,
}

/// What `circus tasks copy` wants. Without a value it only reads.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CopyChange {
    copies: Option<bool>,
    /// The name or the ID, or that of the caller.
    project: Option<String>,
    /// The Linear project, for a project that is not connected.
    to: Option<String>,
    /// How many tasks go to Linear at once, as the user saw it. The copy starts only with the right number.
    confirm: Option<usize>,
    /// The pause between two rounds, for all projects.
    minutes: Option<NonZeroU32>,
    /// Makes a round before the answer.
    now: bool,
}

#[derive(Debug, Serialize)]
pub struct CopyState {
    pub project: String,
    pub project_id: String,
    /// The name of the Linear project. Nothing if the project has none.
    pub linear: Option<String>,
    pub copies: bool,
    /// They are common to all projects.
    pub rounds: Rounds,
    /// How many tasks go with the next round.
    pub waits: usize,
    /// The tasks that Linear does not take as they are, each with the reason.
    pub refused: Vec<String>,
    /// What the copy would send at once. It is there while the copy waits for the user.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sends: Option<Sends>,
}

impl CopyState {
    /// Also gives the tasks that Linear does not have as they are now.
    fn read(
        database: &Connection,
        reader: &Reader,
        links: &[Link],
        project: &str,
        name: &str,
    ) -> Result<(Self, Vec<copy::Unsent>)> {
        let link = links.iter().find(|link| link.project == project);
        let copies = link.is_some_and(|link| link.copies);
        let changed = copy::unsent(database, reader, links, project)?;
        let state = Self {
            project: name.to_owned(),
            project_id: project.to_owned(),
            linear: link.map(|link| link.name.clone()),
            copies,
            rounds: Rounds::read(database)?,
            waits: if copies { changed.len() } else { 0 },
            refused: changed.iter().filter_map(copy::Unsent::refusal).collect(),
            sends: None,
        };
        Ok((state, changed))
    }
}

/// The number and the title of each task.
#[derive(Debug, Serialize)]
pub struct Sends {
    pub new: Vec<String>,
    pub changed: Vec<String>,
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

/// A project of Linear.
#[derive(Deserialize)]
struct Found {
    id: String,
    name: String,
    url: String,
    teams: Nodes<Team>,
}

#[derive(Deserialize)]
struct Team {
    id: String,
}

impl Link {
    fn read(row: &Row) -> rusqlite::Result<Self> {
        Ok(Self {
            project: row.get(0)?,
            linear: row.get(1)?,
            name: row.get(2)?,
            workspace: row.get(3)?,
            team: row.get(4)?,
            folder: row.get::<_, String>(5)?.into(),
            copies: row.get(6)?,
        })
    }

    fn account(&self) -> Account {
        Account { folder: self.folder.clone(), workspace: Some(self.workspace.clone()) }
    }
}

fn links(database: &Connection) -> Result<Vec<Link>> {
    let mut find = database.prepare_cached(
        "SELECT project, linear, name, workspace, team, folder, copies FROM task_linear_projects ORDER BY project",
    )?;
    let found = find.query_map([], Link::read)?;
    Ok(found.collect::<rusqlite::Result<_>>()?)
}

/// Nothing if the task has nothing to do with Linear.
pub(super) fn copied(database: &Connection, task: &str) -> Result<Option<Copied>> {
    let mut find = database.prepare_cached("SELECT url, copied, fault FROM task_linear WHERE id = ?")?;
    let read = |row: &Row| Ok(Copied { url: row.get(0)?, copied: row.get(1)?, fault: row.get(2)? });
    Ok(find.query_row([task], read).optional()?)
}

impl Tasks {
    /// The state of each project that is connected with Linear, for a window.
    pub fn copies(&self) -> Result<Vec<CopyState>> {
        let reader = self.agent(None)?;
        self.work.read(|database| {
            let links = links(database)?;
            let known = reader.view.projects().filter(|(id, _)| links.iter().any(|link| link.project == **id));
            known.map(|(id, name)| Ok(CopyState::read(database, &reader, &links, id, name)?.0)).collect()
        })
    }

    /// Turns the copy of a project on or off, or only tells its state.
    pub async fn change_copy(self: Arc<Self>, terminal: Option<String>, change: CopyChange) -> Result<CopyState> {
        let is_now = change.now;
        let project = change.project.clone();
        let state = self.clone().set_copy(terminal.clone(), change).await?;
        if !is_now {
            return Ok(state);
        }
        if state.linear.is_none() {
            return Err(Refused::wrong(format!("{} has no project in Linear", state.project)));
        }
        // It goes on when the caller does not wait any more. The state has the reason of a failure.
        let _ = tokio::spawn(self.clone().make_round(true)).await?;
        self.set_copy(terminal, CopyChange { project, ..CopyChange::default() }).await
    }

    async fn set_copy(self: Arc<Self>, terminal: Option<String>, change: CopyChange) -> Result<CopyState> {
        let (tasks, wanted) = (self.clone(), change.project.clone());
        let place = waiting(move || tasks.place(terminal.as_deref(), wanted.as_deref())).await?;
        if place.is_private && change.copies == Some(true) {
            let message = format!("The project {} is private, so it has no copy in Linear", place.name);
            return Err(Refused::wrong(message));
        }
        let to = match (change.copies, &change.to) {
            (Some(true), Some(to)) => Some(self.linear_project(&place.folder, to).await?),
            _ => None,
        };
        waiting(move || {
            let reader = self.agent(None)?;
            let mut preview = None;
            let done = self.work.change(&TASKS, |database| {
                if let Some((workspace, found)) = &to {
                    connect(database, &place, workspace, found)?;
                }
                if let Some(minutes) = change.minutes {
                    rounds::set_minutes(database, minutes)?;
                }
                let links = links(database)?;
                let (mut state, changed) = CopyState::read(database, &reader, &links, &place.project, &place.name)?;
                let Some(copies) = change.copies else { return Ok(state) };
                if copies && state.linear.is_none() {
                    let way = "Name one with --to, or import one with `circus tasks import`";
                    return Err(Refused::wrong(format!("{} has no project in Linear. {way}", place.name)));
                }
                if copies && !state.copies && change.confirm != Some(changed.len()) {
                    let names = |is_new| {
                        let tasks = changed.iter().filter(|task| task.is_new == is_new);
                        tasks.map(|task| format!("{} {}", task.number, task.title)).collect()
                    };
                    state.sends = Some(Sends { new: names(true), changed: names(false) });
                    preview = Some(state);
                    // It takes back the connection too, so nothing stays if the user says no.
                    anyhow::bail!("the copy waits for the user");
                }
                database.execute(
                    "UPDATE task_linear_projects SET copies = ? WHERE project = ?",
                    params![copies, place.project],
                )?;
                state.copies = copies;
                state.waits = if copies { changed.len() } else { 0 };
                Ok(state)
            });
            preview.map_or(done, Ok)
        })
        .await
    }

    /// The project that the caller means.
    fn place(&self, terminal: Option<&str>, wanted: Option<&str>) -> Result<Place> {
        let reader = self.agent(terminal)?;
        let project = reader.project(wanted)?;
        if project == NO_PROJECT {
            return Err(Refused::wrong("Name a project of Circus with --project"));
        }
        let chat = terminal.zip(self.keepers.as_ref()).and_then(|(terminal, keepers)| keepers.session_in(terminal));
        Ok(Place {
            name: reader.view.projects().find(|(id, _)| *id == project).map_or("", |(_, name)| name).to_owned(),
            is_private: is_private(&reader, &project),
            folder: chat.map(|chat| chat.folder.into()).unwrap_or_default(),
            project,
        })
    }

    /// Finds a project of Linear by its name, its ID or its address. The first value is its workspace.
    async fn linear_project(&self, folder: &Path, wanted: &str) -> Result<(String, Found)> {
        const FIND: &str = "query($filter: ProjectFilter!) {
            projects(first: 10, filter: $filter) { nodes { id name url teams(first: 1) { nodes { id } } } }
        }";
        #[derive(Deserialize)]
        struct Data {
            projects: Nodes<Found>,
        }
        let wanted = wanted.trim();
        let account = Account { folder: folder.to_owned(), workspace: None };
        let filter = json!({ "filter": filter_of(wanted) });
        let answer = self.linear.ask::<Data>(&account, FIND, filter).await?;
        let mut found = answer.data.projects.nodes;
        if found.len() > 1 {
            let all: Vec<_> = found.iter().map(|project| project.url.as_str()).collect();
            let message = format!("Linear has several projects {wanted}. Use an address: {}", all.join(", "));
            return Err(Refused::wrong(message));
        }
        let Some(project) = found.pop() else {
            return Err(Refused::wrong(format!("Linear has no project {wanted} in {}", answer.workspace)));
        };
        Ok((answer.workspace, project))
    }
}

/// A project of Circus that gets a Linear project.
#[derive(Clone)]
struct Place {
    project: String,
    name: String,
    is_private: bool,
    folder: PathBuf,
}

/// The projects by the ID of their Linear project.
pub(super) fn projects(database: &Connection) -> Result<HashMap<String, String>> {
    Ok(links(database)?.into_iter().map(|link| (link.linear, link.project)).collect())
}

/// Whether one of these projects has its tasks from Linear.
pub(super) fn has_link(database: &Connection, projects: &[&str]) -> Result<bool> {
    Ok(links(database)?.iter().any(|link| projects.contains(&link.project.as_str())))
}

fn is_private(reader: &Reader, project: &str) -> bool {
    reader.view.project(&Caller::Unknown, project) != Access::Open
}

fn filter_of(wanted: &str) -> Value {
    if Uuid::parse_str(wanted).is_ok() {
        return json!({ "id": { "eq": wanted } });
    }
    // https://linear.app/shop/project/till-0a1b2c3d4e5f/overview
    let slug = wanted.split_once("/project/").map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or_default());
    match slug.map(|slug| slug.rsplit('-').next().unwrap_or_default()) {
        Some(id) => json!({ "slugId": { "eq": id } }),
        None => json!({ "name": { "eqIgnoreCase": wanted } }),
    }
}

/// Each project has one Linear project at most, and the other way round.
fn connect(database: &Connection, place: &Place, workspace: &str, found: &Found) -> Result<()> {
    for link in links(database)? {
        match (link.project == place.project, link.linear == found.id) {
            (true, true) => return Ok(()),
            (true, false) => {
                return Err(Refused::wrong(format!("{} has the project {} in Linear already", place.name, link.name)));
            }
            (false, true) => {
                let message = format!("The project {} of Linear belongs to another project of Circus", link.name);
                return Err(Refused::wrong(message));
            }
            (false, false) => {}
        }
    }
    let Some(team) = found.teams.nodes.first() else {
        return Err(Refused::wrong(format!("The project {} of Linear has no team", found.name)));
    };
    let folder = place.folder.to_string_lossy();
    let add = "INSERT INTO task_linear_projects (project, linear, name, workspace, team, folder)
        VALUES (?, ?, ?, ?, ?, ?)";
    database.execute(add, params![place.project, found.id, found.name, workspace, team.id, folder])?;
    Ok(())
}
