//! What an agent and a window read of the tasks.

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use super::{
    NO_PROJECT, Priority, Reader, Status, Tasks, head,
    linear::{self, Copied},
    milestones::{MilestoneBrief, NONE},
    record_of,
    spent::{Spent, spent_with_parts},
    steps::{self, Step, StepState},
    tree::{Place, Tree, is_same_name},
    word,
};
use crate::list::{Chat, LEFT_OUT};

const QUOTE_CHARS: usize = 160;
const LIMIT: usize = 50;
const KEPT_HERE: &str = "The tasks of this project are here and not in Linear.";
const FIND: &str = "
    SELECT tasks.id, number, project, title, status, priority, reason, milestone, labels, changed,
        task_chats.agent, task_chats.session, parent
    FROM tasks LEFT JOIN task_chats ON task_chats.id = tasks.chat";
/// The names of the texts, in the order of the columns.
const TEXTS: [&str; 5] = ["description", "state", "findings", "deviations", "verification"];

/// A task in a list.
#[derive(Clone, Debug, Serialize)]
pub struct Brief {
    pub id: String,
    pub number: String,
    pub title: String,
    pub status: Status,
    pub priority: Priority,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reason: String,
    /// The one that the task counts for, its own or that of a task above.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub milestone: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone_id: Option<String>,
    /// The number of the task above that has the milestone, if the task has none of its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone_from: Option<String>,
    /// The task that this one is a part of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<Linked>,
    /// How many of its direct parts are done, and all of them without the canceled ones.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parts: Option<(usize, usize)>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// The name. Nothing for a task that is in none.
    pub project: Option<String>,
    /// The row of the project in the list.
    pub project_id: Option<String>,
    /// The row of the outermost project that shares the task.
    pub shared_in: Option<String>,
    /// The chat that works on it.
    pub chat: Option<Holder>,
    pub changed: String,
    /// How many steps are done, and all of them.
    pub steps: (usize, usize),
    /// The issue in Linear that the task came from, or its copy there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub linear: Option<Copied>,
    /// The open tasks that must end first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub waits_for: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Holder {
    pub name: String,
    pub agent: String,
    pub session: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Linked {
    pub number: String,
    pub title: String,
    pub status: Status,
}

#[derive(Debug, Serialize)]
pub struct Entry {
    pub time: String,
    pub by: String,
    pub text: String,
}

/// A task with everything.
#[derive(Debug, Serialize)]
pub struct Full {
    #[serde(flatten)]
    pub brief: Brief,
    /// Whether the reader works on it.
    pub is_yours: bool,
    pub description: String,
    pub state: String,
    pub findings: String,
    pub deviations: String,
    pub verification: String,
    /// Of the texts above.
    pub version: i64,
    pub todo: Vec<Step>,
    /// Its direct parts.
    pub children: Vec<Linked>,
    pub blocks: Vec<Linked>,
    pub blocked_by: Vec<Linked>,
    pub related: Vec<Linked>,
    pub log: Vec<Entry>,
    pub created: String,
    pub ended: Option<String>,
    pub ended_by: Option<String>,
    /// The time, the tokens and the cost, with those of its parts. Nothing if nobody took it yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spent: Option<Spent>,
}

/// What the chat of the reader works on.
#[derive(Debug, Serialize)]
pub struct Own {
    /// Of the owner, if the reader is a helper without a task of its own.
    pub task: Option<Full>,
    pub is_helper: bool,
    /// The steps of the chat itself. A task has its own.
    pub todo: Vec<Step>,
    /// The task that the chat had before it was closed or its agent stopped.
    pub former: Option<Brief>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Filter {
    /// All of them must be in the task.
    words: Vec<String>,
    /// Without one, all open ones, or any for a search.
    status: Vec<Status>,
    label: Vec<String>,
    /// The name or the ID, or `none`.
    milestone: Option<String>,
    /// The number of the task whose parts are wanted, or `none`.
    parent: Option<String>,
    /// The name or the ID. Without it, the project of the reader.
    project: Option<String>,
    /// The tasks of all projects.
    all: bool,
    limit: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct Found {
    pub tasks: Vec<Hit>,
    /// Also those over the limit.
    pub count: usize,
    /// The tasks of the project came from Linear, so Linear is not their place any more.
    pub kept_here: bool,
    pub notes: Vec<String>,
}

/// For a window, also what is finished.
#[derive(Debug, Serialize)]
pub struct All {
    pub tasks: Vec<Brief>,
    pub milestones: Vec<MilestoneBrief>,
}

#[derive(Debug, Serialize)]
pub struct Hit {
    #[serde(flatten)]
    pub brief: Brief,
    /// The text around the first word, for a search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
}

impl Tasks {
    pub fn show(&self, reader: &Reader, number: &str) -> Result<Full> {
        self.work.read(|database| {
            let task = head(database, reader, number)?;
            full(database, reader, &task.id)
        })
    }

    /// For the agent that asks without a number.
    pub fn show_own(&self, reader: &Reader) -> Result<Own> {
        // A chat that just opened can have its task again.
        self.settle()?;
        self.own(reader)
    }

    pub(super) fn own(&self, reader: &Reader) -> Result<Own> {
        self.work.read(|database| {
            let mut own = Own { task: None, is_helper: reader.owner.is_some(), todo: Vec::new(), former: None };
            let Some(chat) = reader.chat() else { return Ok(own) };
            if let Some((record, _)) = record_of(database, chat)? {
                own.todo = steps::list(database, &record)?;
                let find = "SELECT lost FROM task_chats WHERE id = ?";
                let lost: Option<String> = database.query_row(find, [&record], |row| row.get(0))?;
                own.former = match lost {
                    Some(id) => brief(database, reader, &id)?,
                    None => None,
                };
            }
            own.task = task_of(database, reader, chat)?;
            if let (None, Some(owner)) = (&own.task, &reader.owner) {
                own.task = task_of(database, reader, owner)?;
            }
            Ok(own)
        })
    }

    pub fn find(&self, reader: &Reader, filter: &Filter) -> Result<Found> {
        self.settle()?;
        let whole = match (&filter.project, filter.all) {
            (_, true) => None,
            (Some(name), _) => Some(reader.project(Some(name))?),
            (None, _) => Some(reader.view.whole_of(&reader.project(None)?).to_owned()),
        };
        let words: Vec<_> =
            filter.words.iter().flat_map(|words| words.split_whitespace()).map(str::to_lowercase).collect();
        let is_wanted = |brief: &Brief| {
            let status = match filter.status.as_slice() {
                [] => !words.is_empty() || brief.status.is_open(),
                wanted => wanted.contains(&brief.status),
            };
            let labels = filter.label.iter().all(|label| brief.labels.iter().any(|own| is_same_name(own, label)));
            let milestone = filter.milestone.as_deref().is_none_or(|milestone| {
                let name = if milestone == NONE { "" } else { milestone };
                is_same_name(name, &brief.milestone) || brief.milestone_id.as_deref() == Some(milestone)
            });
            let parent = filter.parent.as_deref().is_none_or(|parent| match &brief.parent {
                None => parent == NONE,
                Some(own) => own.number.eq_ignore_ascii_case(parent.trim()),
            });
            status && labels && milestone && parent
        };
        let project = if filter.all { NO_PROJECT.to_owned() } else { reader.project(filter.project.as_deref())? };
        let (mut hits, count, kept_here) = self.work.read(|database| {
            let mut find = database.prepare_cached(FIND)?;
            let found = find.query_map([], Stored::read)?.collect::<rusqlite::Result<Vec<_>>>()?;
            let tree = Tree::seen_by(reader, database)?;
            let mut access = HashMap::new();
            let mut hits = Vec::new();
            for stored in found {
                let sees = access.entry(stored.place.project.clone()).or_insert_with_key(|project| {
                    whole.as_ref().is_none_or(|whole| reader.view.is_part_of(project, whole)) && reader.can_see(project)
                });
                if !*sees {
                    continue;
                }
                let brief = stored.brief(database, reader, &tree)?;
                if !is_wanted(&brief) {
                    continue;
                }
                if words.is_empty() {
                    hits.push(Hit { brief, quote: None });
                } else if let Some(quote) = quote(database, &brief, &words)? {
                    hits.push(Hit { brief, quote: Some(quote) });
                }
            }
            let count = hits.len();
            Ok((hits, count, linear::has_link(database, &reader.view.shared_projects(&project))?))
        })?;
        // The tasks in work come first, and the oldest one of the same priority.
        let place = |status| match status {
            Status::Working => 0,
            Status::Next => 1,
            Status::Backlog => 2,
            Status::Done => 3,
            Status::Canceled => 4,
        };
        hits.sort_by_cached_key(|Hit { brief, .. }| (place(brief.status), brief.priority, brief.id.clone()));
        hits.truncate(filter.limit.unwrap_or(LIMIT));
        let mut notes = Vec::new();
        if kept_here {
            notes.push(KEPT_HERE.to_owned());
        }
        if reader.view.has_closed_to(&reader.caller) {
            notes.push(LEFT_OUT.to_owned());
        }
        Ok(Found { tasks: hits, count, kept_here, notes })
    }

    pub fn list(&self) -> Result<All> {
        let reader = self.user()?;
        self.work.read(|database| {
            let tree = Tree::seen_by(&reader, database)?;
            Ok(All { tasks: self.briefs(database, &reader, &tree)?, milestones: tree.briefs(&reader) })
        })
    }

    /// All tasks that the reader sees, the oldest one first.
    pub(super) fn briefs(&self, database: &Connection, reader: &Reader, tree: &Tree) -> Result<Vec<Brief>> {
        let mut find = database.prepare_cached(&format!("{FIND} ORDER BY tasks.id"))?;
        let found = find.query_map([], Stored::read)?.collect::<rusqlite::Result<Vec<_>>>()?;
        let seen = found.into_iter().filter(|stored| reader.can_see(&stored.place.project));
        seen.map(|stored| stored.brief(database, reader, tree)).collect()
    }

    /// The steps of a chat for a window. The task has them, if the chat has one.
    pub fn of_chat(&self, chat: Chat) -> Result<Own> {
        let reader = self.user()?;
        self.work.read(|database| {
            let task = task_of(database, &reader, &chat)?;
            let todo = match record_of(database, &chat)? {
                Some((record, _)) => steps::list(database, &record)?,
                None => Vec::new(),
            };
            Ok(Own { task, is_helper: false, todo, former: None })
        })
    }
}

struct Stored {
    id: String,
    number: String,
    place: Place,
    title: String,
    status: Status,
    priority: Priority,
    reason: String,
    labels: String,
    changed: String,
    chat: Option<Chat>,
}

impl Stored {
    fn read(row: &Row) -> rusqlite::Result<Self> {
        let agent: Option<String> = row.get(10)?;
        let session: Option<String> = row.get(11)?;
        Ok(Self {
            id: row.get(0)?,
            number: row.get(1)?,
            place: Place { project: row.get(2)?, parent: row.get(12)?, milestone: row.get(7)? },
            title: row.get(3)?,
            status: word(row, 4)?,
            priority: word(row, 5)?,
            reason: row.get(6)?,
            labels: row.get(8)?,
            changed: row.get(9)?,
            chat: agent.zip(session).map(|(agent, session)| Chat { agent, session }),
        })
    }

    fn brief(self, database: &Connection, reader: &Reader, tree: &Tree) -> Result<Brief> {
        let milestone = tree.milestone(reader, &self.place);
        let project = self.place.project.as_str();
        let steps = steps::list(database, &self.id)?;
        let done = steps.iter().filter(|step| step.state == StepState::Done).count();
        let waits_for = linked(database, &self.id, "kind = 'blocks' AND other = ?1", "task", reader)?;
        let name = reader.view.projects().find(|(id, _)| *id == project).map(|(_, name)| name.to_owned());
        Ok(Brief {
            number: self.number,
            title: self.title,
            status: self.status,
            priority: self.priority,
            reason: self.reason,
            milestone: milestone.name,
            milestone_id: milestone.id,
            milestone_from: milestone.from,
            parent: tree.parent(&self.place),
            parts: tree.parts(&self.id).map(|parts| (parts.done, parts.all)),
            labels: serde_json::from_str(&self.labels)?,
            project: name,
            shared_in: Some(reader.view.whole_of(project)).filter(|id| *id != NO_PROJECT).map(ToOwned::to_owned),
            project_id: Some(project).filter(|id| *id != NO_PROJECT).map(ToOwned::to_owned),
            chat: self.chat.map(|chat| Holder {
                name: reader.name_of(&chat),
                agent: chat.agent,
                session: chat.session,
            }),
            changed: self.changed,
            steps: (done, steps.len()),
            waits_for: waits_for.into_iter().filter(|task| task.status.is_open()).map(|task| task.number).collect(),
            linear: linear::copied(database, &self.id)?,
            id: self.id,
        })
    }
}

/// Nothing if the reader cannot see it.
fn brief(database: &Connection, reader: &Reader, id: &str) -> Result<Option<Brief>> {
    let stored = database.query_row(&format!("{FIND} WHERE tasks.id = ?"), [id], Stored::read)?;
    let is_seen = reader.can_see(&stored.place.project);
    is_seen.then(|| stored.brief(database, reader, &Tree::seen_by(reader, database)?)).transpose()
}

/// An agent always sees the task that it works on.
fn task_of(database: &Connection, reader: &Reader, chat: &Chat) -> Result<Option<Full>> {
    let find =
        "SELECT tasks.id FROM tasks JOIN task_chats ON tasks.chat = task_chats.id WHERE agent = ? AND session = ?";
    let id: Option<String> = database.query_row(find, [&chat.agent, &chat.session], |row| row.get(0)).optional()?;
    id.map(|id| full(database, reader, &id)).transpose()
}

/// Without a check, for a task that the reader has or had in this moment.
pub fn full(database: &Connection, reader: &Reader, id: &str) -> Result<Full> {
    let tree = Tree::seen_by(reader, database)?;
    let stored = database.query_row(&format!("{FIND} WHERE tasks.id = ?"), [id], Stored::read)?;
    let brief = stored.brief(database, reader, &tree)?;
    let mut log = database.prepare_cached("SELECT time, author, text FROM task_log WHERE task = ? ORDER BY id")?;
    let log = log.query_map([id], |row| Ok(Entry { time: row.get(0)?, by: row.get(1)?, text: row.get(2)? }))?;
    let log = log.collect::<rusqlite::Result<_>>()?;
    let children =
        seen(database, id, "SELECT number, title, status, project FROM tasks WHERE parent = ?1 ORDER BY id", reader)?;
    let blocks = linked(database, id, "kind = 'blocks' AND task = ?1", "other", reader)?;
    let blocked_by = linked(database, id, "kind = 'blocks' AND other = ?1", "task", reader)?;
    let mut related = linked(database, id, "kind = 'related' AND task = ?1", "other", reader)?;
    related.extend(linked(database, id, "kind = 'related' AND other = ?1", "task", reader)?);
    let is_yours = match (&brief.chat, reader.chat()) {
        (Some(holder), Some(chat)) => holder.agent == chat.agent && holder.session == chat.session,
        _ => false,
    };
    let todo = steps::list(database, id)?;
    let spent = spent_with_parts(database, reader, id)?;
    let find = format!("SELECT {}, texts, created, ended, ended_by FROM tasks WHERE id = ?", TEXTS.join(", "));
    Ok(database.query_row(&find, [id], |row| {
        Ok(Full {
            brief,
            is_yours,
            description: row.get(0)?,
            state: row.get(1)?,
            findings: row.get(2)?,
            deviations: row.get(3)?,
            verification: row.get(4)?,
            version: row.get(5)?,
            todo,
            children,
            blocks,
            blocked_by,
            related,
            log,
            created: row.get(6)?,
            ended: row.get(7)?,
            ended_by: row.get(8)?,
            spent,
        })
    })?)
}

/// The tasks on the other end of the links. `end` is the column that names them.
fn linked(database: &Connection, id: &str, which: &str, end: &str, reader: &Reader) -> Result<Vec<Linked>> {
    let find = format!(
        "SELECT number, title, status, project FROM task_links JOIN tasks ON tasks.id = {end} WHERE {which} ORDER BY tasks.id"
    );
    seen(database, id, &find, reader)
}

/// The tasks of the query that the reader sees. It has one value, the ID.
fn seen(database: &Connection, id: &str, find: &str, reader: &Reader) -> Result<Vec<Linked>> {
    let mut find = database.prepare_cached(find)?;
    let found = find.query_map([id], |row| {
        Ok((Linked { number: row.get(0)?, title: row.get(1)?, status: word(row, 2)? }, row.get::<_, String>(3)?))
    })?;
    let found = found.collect::<rusqlite::Result<Vec<_>>>()?.into_iter();
    Ok(found.filter(|(_, project)| reader.can_see(project)).map(|(task, _)| task).collect())
}

/// Nothing if a word is missing. The words can stand in different parts of the task.
fn quote(database: &Connection, brief: &Brief, words: &[String]) -> Result<Option<String>> {
    let mut parts = vec![brief.number.clone(), brief.title.clone(), brief.milestone.clone(), brief.labels.join(", ")];
    parts.push(brief.reason.clone());
    let find = format!("SELECT {} FROM tasks WHERE id = ?", TEXTS.join(", "));
    let texts = database.query_row(&find, [&brief.id], |row| {
        (0..TEXTS.len()).map(|at| row.get::<_, String>(at)).collect::<rusqlite::Result<Vec<_>>>()
    })?;
    parts.extend(texts);
    parts.extend(steps::list(database, &brief.id)?.into_iter().map(|step| step.text));
    let mut log = database.prepare_cached("SELECT text FROM task_log WHERE task = ? ORDER BY id")?;
    parts.extend(log.query_map([&brief.id], |row| row.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?);

    let lower: Vec<_> = parts.iter().map(|part| part.to_lowercase()).collect();
    if !words.iter().all(|word| lower.iter().any(|part| part.contains(word))) {
        return Ok(None);
    }
    // The title stands in the answer already, so a text says more.
    let has_word = |at: &usize| words.iter().any(|word| lower[*at].contains(word));
    let at = (2..parts.len()).find(has_word).unwrap_or(1);
    Ok(Some(around(&parts[at], words)))
}

fn around(text: &str, words: &[String]) -> String {
    let line = text.lines().find(|line| {
        let line = line.to_lowercase();
        words.iter().any(|word| line.contains(word))
    });
    let line: Vec<char> = line.unwrap_or(text).trim().chars().collect();
    let lower = line.iter().flat_map(|letter| letter.to_lowercase()).collect::<String>();
    let first = words.iter().filter_map(|word| lower.find(word)).min().unwrap_or(0);
    let at = lower[..first].chars().count().min(line.len());
    let from = at.saturating_sub(QUOTE_CHARS / 4);
    let to = line.len().min(from + QUOTE_CHARS);
    let cut = |is_cut| if is_cut { "…" } else { "" };
    format!("{}{}{}", cut(from > 0), line[from..to].iter().collect::<String>(), cut(to < line.len()))
}
