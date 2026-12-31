//! The tasks that the agents keep, each with its steps and its memory. `hc tasks` and `hc todo` ask here. An agent
//! works on one task at most, and a task has one agent at most. When its agent is gone, the task becomes free by itself.

mod again;
mod change;
mod holder;
mod linear;
mod milestones;
mod numbers;
mod read;
mod restore;
mod steps;
mod tree;
mod words;

use std::{
    collections::HashMap,
    error::Error,
    fmt::{self, Debug, Display, Formatter},
    sync::Arc,
};

use anyhow::Result;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use uuid::Uuid;

pub use self::{
    change::{Edit, Edited, EditedAll, End},
    linear::{CopyChange, CopyState, Imported, Linear},
    milestones::{FullMilestone, MilestoneBrief, MilestoneEdit, Named},
    read::{All, Filter, Found, Full, Own},
    restore::{Earlier, Restored},
    steps::{StepState, StepsChange},
    words::extension,
};
use crate::{
    clowns::Clowns,
    history::Store,
    keeper::Keepers,
    list::{Access, Caller, Chat, Known, List, Standing, View},
    work::{Change, Topic, Work},
};

pub const TASKS: Topic = Topic {
    name: "tasks",
    steps: &["
        CREATE TABLE tasks (
            id TEXT PRIMARY KEY,
            version INTEGER NOT NULL,
            number TEXT NOT NULL UNIQUE,
            project TEXT NOT NULL,
            title TEXT NOT NULL,
            status TEXT NOT NULL,
            priority TEXT NOT NULL,
            reason TEXT NOT NULL DEFAULT '',
            milestone TEXT NOT NULL DEFAULT '',
            labels TEXT NOT NULL DEFAULT '[]',
            description TEXT NOT NULL DEFAULT '',
            state TEXT NOT NULL DEFAULT '',
            findings TEXT NOT NULL DEFAULT '',
            deviations TEXT NOT NULL DEFAULT '',
            verification TEXT NOT NULL DEFAULT '',
            texts INTEGER NOT NULL,
            chat TEXT UNIQUE,
            created TEXT NOT NULL,
            changed TEXT NOT NULL,
            ended TEXT,
            ended_by TEXT
        ) STRICT;
        CREATE TABLE task_links (
            task TEXT NOT NULL,
            kind TEXT NOT NULL,
            other TEXT NOT NULL,
            PRIMARY KEY (task, kind, other)
        ) STRICT;
        CREATE TABLE task_steps (
            id TEXT PRIMARY KEY,
            owner TEXT NOT NULL,
            position INTEGER NOT NULL,
            text TEXT NOT NULL,
            state TEXT NOT NULL
        ) STRICT;
        CREATE INDEX task_steps_of_owner ON task_steps (owner, position);
        CREATE TABLE task_log (
            id TEXT PRIMARY KEY,
            task TEXT NOT NULL,
            time TEXT NOT NULL,
            author TEXT NOT NULL,
            text TEXT NOT NULL
        ) STRICT;
        CREATE INDEX task_log_of_task ON task_log (task, id);
        CREATE TABLE task_chats (
            id TEXT PRIMARY KEY,
            version INTEGER NOT NULL,
            agent TEXT NOT NULL,
            session TEXT NOT NULL,
            row TEXT,
            lost TEXT,
            lost_because TEXT,
            UNIQUE (agent, session)
        ) STRICT;
        CREATE TABLE task_prefixes (prefix TEXT PRIMARY KEY, project TEXT NOT NULL UNIQUE, next INTEGER NOT NULL) STRICT;
    ", linear::TABLES, linear::ROUNDS_TABLE, milestones::TABLES],
};

/// The project of a task that is in none.
const NO_PROJECT: &str = "";
/// Stands in place of a name that the reader must not see.
const PRIVATE_CHAT: &str = "A chat of a private project";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Backlog,
    Next,
    /// An agent has it.
    Working,
    Done,
    Canceled,
}

impl Status {
    fn is_open(self) -> bool {
        !matches!(self, Self::Done | Self::Canceled)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Urgent,
    High,
    #[default]
    Medium,
    Low,
}

/// The caller has to do something else.
#[derive(Debug)]
pub struct Refused {
    pub why: Why,
    message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    Wrong,
    Missing,
    /// Someone was faster.
    Stale,
}

impl Refused {
    fn wrong(message: impl Into<String>) -> anyhow::Error {
        Self { why: Why::Wrong, message: message.into() }.into()
    }
}

impl Display for Refused {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl Error for Refused {}

pub struct Tasks {
    work: Arc<Work>,
    list: Arc<List>,
    store: Arc<Store>,
    /// Without them, no agent can have a task.
    keepers: Option<Keepers>,
    clowns: Arc<Clowns>,
    linear: Linear,
}

impl Debug for Tasks {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        formatter.debug_struct("Tasks").finish_non_exhaustive()
    }
}

/// Who asks, and what this one can see.
pub struct Reader {
    caller: Caller,
    view: View,
    /// The caller works for this chat.
    owner: Option<Chat>,
    /// The projects by the ID of their Linear project.
    linear: HashMap<String, String>,
}

impl Reader {
    fn chat(&self) -> Option<&Chat> {
        self.caller.chat()
    }

    fn can_see(&self, project: &str) -> bool {
        project == NO_PROJECT || self.view.project(&self.caller, project) == Access::Open
    }

    fn name_of(&self, chat: &Chat) -> String {
        if self.view.chat(&self.caller, chat) == Access::Private {
            return PRIVATE_CHAT.to_owned();
        }
        match self.view.name_of(chat) {
            Some(name) if !name.is_empty() => name.to_owned(),
            _ => format!("{}/{}", chat.agent, chat.session),
        }
    }

    /// The name of the chat for a text that stays in the task. Everyone who sees the task reads it, so a chat of a
    /// private project has no name in a task outside of private projects.
    fn name_in(&self, database: &Connection, task: &str, chat: &Chat) -> Result<String> {
        let project: String = database.query_row("SELECT project FROM tasks WHERE id = ?", [task], |row| row.get(0))?;
        let is_private = self.view.chat(&Caller::Unknown, chat) == Access::Private;
        Ok(if self.is_open(&project) && is_private { PRIVATE_CHAT.to_owned() } else { self.name_of(chat) })
    }

    /// For the log of the task.
    fn author(&self, database: &Connection, task: &str) -> Result<String> {
        self.chat().map_or_else(|| Ok("The user".to_owned()), |chat| self.name_in(database, task, chat))
    }

    /// The outermost project that shares its tasks with this one.
    fn whole_of<'a>(&'a self, project: &'a str) -> &'a str {
        self.view.shared_projects(project).last().copied().unwrap_or(project)
    }

    fn is_part_of(&self, project: &str, whole: &str) -> bool {
        project == whole || self.view.shared_projects(project).contains(&whole)
    }

    /// The row of the project with this name or this Linear project, or of the one around the caller.
    fn project(&self, name: Option<&str>) -> Result<String> {
        let Some(name) = name else {
            let own = self.chat().and_then(|chat| self.view.project_of(chat));
            return Ok(own.map_or(NO_PROJECT, |(id, _)| id).to_owned());
        };
        if name == "none" {
            return Ok(NO_PROJECT.to_owned());
        }
        let seen: Vec<_> = self.view.projects().filter(|(id, _)| self.can_see(id)).collect();
        let name = self.linear.get(name).map_or(name, String::as_str);
        let same = |other: &str| other.to_lowercase() == name.to_lowercase();
        let mut found = seen.iter().filter(|(id, other)| *id == name || same(other));
        match (found.next(), found.next()) {
            (Some((id, _)), None) => Ok((*id).to_owned()),
            (Some(_), Some(_)) => {
                let ids: Vec<_> = seen.iter().filter(|(_, other)| same(other)).map(|(id, _)| *id).collect();
                Err(Refused::wrong(format!("Several projects have the name {name}. Use an ID: {}", ids.join(", "))))
            }
            _ => {
                let mut names: Vec<_> = seen.iter().map(|(_, name)| *name).collect();
                names.sort_unstable();
                Err(Refused::wrong(format!("There is no project {name}. Choose one of: {}, none", names.join(", "))))
            }
        }
    }
}

impl Tasks {
    pub fn new(
        work: Arc<Work>,
        list: Arc<List>,
        store: Arc<Store>,
        keepers: Option<Keepers>,
        clowns: Arc<Clowns>,
        linear: Linear,
    ) -> Self {
        Self { work, list, store, keepers, clowns, linear }
    }

    /// The agent in this terminal, or someone who is no agent.
    pub fn agent(&self, terminal: Option<&str>) -> Result<Reader> {
        let caller = match &self.keepers {
            None => Caller::Unknown,
            Some(keepers) => Caller::in_terminal(keepers, &self.clowns, terminal)?,
        };
        self.reader(caller)
    }

    pub fn user(&self) -> Result<Reader> {
        self.reader(Caller::User)
    }

    fn reader(&self, caller: Caller) -> Result<Reader> {
        let helpers = self.keepers.as_ref().map(Keepers::helpers).transpose()?.unwrap_or_default();
        let owner = caller.chat().and_then(|chat| {
            let own = helpers
                .iter()
                .find(|helper| helper.session.agent == chat.agent && helper.session.session == chat.session);
            own.and_then(|helper| helper.owner.as_ref())
                .map(|owner| Chat { agent: owner.agent.clone(), session: owner.session.clone() })
        });
        let view = self.list.view(helpers, self.store.closed_chats()?)?;
        let linear = self.work.read(linear::projects)?;
        Ok(Reader { caller, view, owner, linear })
    }

    /// Makes the record at the first use. It has the row at once, because the chat can get a new session at any time.
    fn need_record(&self, change: &mut Change, chat: &Chat) -> Result<String> {
        if let Some((id, _)) = record_of(change, chat)? {
            return Ok(id);
        }
        let standing = self.list.standing(&[Known { chat: chat.clone(), row: None }])?.pop();
        let row = match standing {
            Some(Standing::Open { row }) => Some(row),
            _ => None,
        };
        let new = change.add();
        let add = "INSERT INTO task_chats (id, version, agent, session, row) VALUES (?, ?, ?, ?, ?)";
        change.execute(add, params![new.id, new.version, chat.agent, chat.session, row])?;
        Ok(new.id)
    }
}

/// The task with this number. The reader can see its project, or works on the task: the user can move a chat out of the
/// project of its task.
struct Head {
    id: String,
    number: String,
    status: Status,
    /// The version of its texts.
    texts: i64,
    /// The record of the chat that has it.
    chat: Option<String>,
}

fn head(database: &Connection, reader: &Reader, number: &str) -> Result<Head> {
    let find = "SELECT id, number, status, texts, chat, project FROM tasks WHERE number = upper(?1) OR id = ?1";
    let found = database.query_row(find, [number.trim()], |row| {
        let head =
            Head { id: row.get(0)?, number: row.get(1)?, status: word(row, 2)?, texts: row.get(3)?, chat: row.get(4)? };
        Ok((head, row.get::<_, String>(5)?))
    });
    let own = reader.chat().map(|chat| record_of(database, chat)).transpose()?.flatten().and_then(|(_, task)| task);
    match found.optional()? {
        Some((head, project)) if reader.can_see(&project) || own.as_ref() == Some(&head.number) => Ok(head),
        _ => {
            let message = format!("There is no task {number} that you can see. `hc tasks search` finds tasks");
            Err(Refused { why: Why::Missing, message }.into())
        }
    }
}

/// The record of the chat and the task that it has.
fn record_of(database: &Connection, chat: &Chat) -> Result<Option<(String, Option<String>)>> {
    let find = "SELECT id, (SELECT number FROM tasks WHERE tasks.chat = task_chats.id) FROM task_chats
        WHERE agent = ? AND session = ?";
    Ok(database.query_row(find, [&chat.agent, &chat.session], |row| Ok((row.get(0)?, row.get(1)?))).optional()?)
}

fn chat_of_record(database: &Connection, id: &str) -> Result<Chat> {
    let find = "SELECT agent, session FROM task_chats WHERE id = ?";
    Ok(database.query_row(find, [id], |row| Ok(Chat { agent: row.get(0)?, session: row.get(1)? }))?)
}

/// Gives the record a new version, whatever it has now, so that the windows read it again.
fn touch(change: &mut Change, table: &'static str, id: &str) -> Result<()> {
    let find = format!("SELECT version FROM {table} WHERE id = ?");
    let from = change.query_row(&find, [id], |row| row.get(0))?;
    let version = change.replace(table, id, from)?;
    change.execute(&format!("UPDATE {table} SET version = ? WHERE id = ?"), params![version, id])?;
    if table == "tasks" {
        change.execute("UPDATE tasks SET changed = ? WHERE id = ?", [&now(), id])?;
        // It shows its parts and how many are done.
        let find = "SELECT parent FROM tasks WHERE id = ?";
        let parent: Option<String> = change.query_row(find, [id], |row| row.get(0))?;
        change.tell_again(parent);
    }
    Ok(())
}

fn log(change: &Connection, task: &str, author: &str, text: &str) -> Result<()> {
    let add = "INSERT INTO task_log (id, task, time, author, text) VALUES (?, ?, ?, ?, ?)";
    change.execute(add, [&Uuid::now_v7().to_string(), task, &now(), author, text])?;
    Ok(())
}

fn now() -> String {
    format!("{:.3}", Timestamp::now())
}

/// How the tables name a value of an enum.
fn text_of(value: impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(Value::String(text)) => text,
        other => unreachable!("{other:?} is no word"),
    }
}

fn word<T: DeserializeOwned>(row: &rusqlite::Row, at: usize) -> rusqlite::Result<T> {
    let text: String = row.get(at)?;
    serde_json::from_value(Value::String(text)).map_err(|error| rusqlite::Error::ToSqlConversionFailure(error.into()))
}
