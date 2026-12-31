//! How the tasks belong together: a task can be a part of another one, and it counts for a milestone.
//!
//! A task has only the name of its milestone, because a host from before the milestones writes it too. The name means the
//! milestone of the nearest project outward, so the projects inside of one can share its milestones.

use std::{collections::HashMap, iter};

use anyhow::Result;
use rusqlite::{Connection, Row};

use super::{NO_PROJECT, Reader, Status, read::Linked, word};
use crate::list::{Access, Caller};

pub(super) struct Milestone {
    pub id: String,
    pub version: i64,
    pub project: String,
    pub name: String,
    pub description: String,
    pub position: i64,
    pub date: Option<String>,
    /// The time when an agent finished it.
    pub finished: Option<String>,
    /// The ID of the milestone in Linear.
    pub linear: Option<String>,
    /// What both sides had when they were the same.
    pub known: Option<String>,
}

/// The tasks with these projects, and all milestones.
pub(super) struct Tree {
    nodes: HashMap<String, Node>,
    pub milestones: Vec<Milestone>,
    /// Of the direct parts of each task.
    parts: HashMap<String, Progress>,
}

pub(super) struct Node {
    pub number: String,
    pub title: String,
    pub status: Status,
    pub place: Place,
}

/// Where a task belongs.
#[derive(Clone)]
pub(super) struct Place {
    pub project: String,
    pub parent: Option<String>,
    /// The name, or an empty text.
    pub milestone: String,
}

/// A canceled task is no work any more, so it does not count.
#[derive(Clone, Copy, Default)]
pub(super) struct Progress {
    pub done: usize,
    pub working: usize,
    pub all: usize,
}

/// The milestone that a task counts for.
#[derive(Default)]
pub(super) struct Counted {
    pub name: String,
    pub id: Option<String>,
    /// The number of the task above that has it.
    pub from: Option<String>,
}

impl Progress {
    fn count(&mut self, status: Status) {
        self.done += usize::from(status == Status::Done);
        self.working += usize::from(status == Status::Working);
        self.all += usize::from(status != Status::Canceled);
    }
}

impl Milestone {
    fn read(row: &Row) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            version: row.get(1)?,
            project: row.get(2)?,
            name: row.get(3)?,
            description: row.get(4)?,
            position: row.get(5)?,
            date: row.get(6)?,
            finished: row.get(7)?,
            linear: row.get(8)?,
            known: row.get(9)?,
        })
    }
}

/// In the order of their positions.
pub(super) fn milestones(database: &Connection) -> Result<Vec<Milestone>> {
    let mut find = database.prepare_cached(
        "SELECT id, version, project, name, description, position, date, finished, linear, known
        FROM task_milestones ORDER BY position, id",
    )?;
    Ok(find.query_map([], Milestone::read)?.collect::<rusqlite::Result<_>>()?)
}

/// The milestone that this name or ID means for a task of the project.
pub(super) fn find_milestone<'a>(
    milestones: &'a [Milestone],
    reader: &Reader,
    project: &str,
    name: &str,
) -> Option<&'a Milestone> {
    let around = reader.way_out(project);
    let of = |project: &&str| {
        let mut own = milestones.iter().filter(|milestone| milestone.project == **project);
        own.find(|milestone| milestone.id == name || is_same_name(&milestone.name, name))
    };
    around.iter().find_map(of)
}

pub(super) fn is_same_name(one: &str, other: &str) -> bool {
    one.to_lowercase() == other.to_lowercase()
}

impl Tree {
    /// Only what the reader sees, so nothing tells of a private project.
    pub fn seen_by(reader: &Reader, database: &Connection) -> Result<Self> {
        let mut access = HashMap::new();
        Self::read(database, |project| {
            *access.entry(project.to_owned()).or_insert_with_key(|project| reader.can_see(project))
        })
    }

    pub fn whole(database: &Connection) -> Result<Self> {
        Self::read(database, |_| true)
    }

    fn read(database: &Connection, mut is_seen: impl FnMut(&str) -> bool) -> Result<Self> {
        let mut find =
            database.prepare_cached("SELECT id, number, title, status, project, parent, milestone FROM tasks")?;
        let read = |row: &Row| {
            let place = Place { project: row.get(4)?, parent: row.get(5)?, milestone: row.get(6)? };
            Ok((row.get(0)?, Node { number: row.get(1)?, title: row.get(2)?, status: word(row, 3)?, place }))
        };
        let nodes = find.query_map([], read)?.collect::<rusqlite::Result<Vec<(String, _)>>>()?;
        let nodes: HashMap<_, _> = nodes.into_iter().filter(|(_, node)| is_seen(&node.place.project)).collect();
        let mut milestones = milestones(database)?;
        milestones.retain(|milestone| is_seen(&milestone.project));
        let mut parts: HashMap<_, Progress> = HashMap::new();
        for node in nodes.values() {
            if let Some(parent) = &node.place.parent {
                parts.entry(parent.clone()).or_default().count(node.status);
            }
        }
        Ok(Self { nodes, milestones, parts })
    }

    /// Nothing for a task that has no parts.
    pub fn parts(&self, id: &str) -> Option<Progress> {
        self.parts.get(id).copied().filter(|parts| parts.all > 0)
    }

    pub fn parent(&self, place: &Place) -> Option<Linked> {
        let node = self.nodes.get(place.parent.as_ref()?)?;
        Some(Linked { number: node.number.clone(), title: node.title.clone(), status: node.status })
    }

    pub fn milestone(&self, reader: &Reader, place: &Place) -> Counted {
        let above = |place: &Place| self.nodes.get(place.parent.as_ref()?);
        let way = iter::successors(Some((place, None)), |(place, _)| {
            above(place).map(|node| (&node.place, Some(&node.number)))
        });
        let mut named = way.filter(|(place, _)| !place.milestone.is_empty());
        let Some((place, from)) = named.next() else { return Counted::default() };
        let found = find_milestone(&self.milestones, reader, &place.project, &place.milestone);
        Counted {
            name: found.map_or(&place.milestone, |milestone| &milestone.name).clone(),
            id: found.map(|milestone| milestone.id.clone()),
            from: from.cloned(),
        }
    }

    /// The tasks that have the milestone themselves, in the order of their IDs.
    pub fn owners(&self, reader: &Reader, milestone: &Milestone) -> Vec<(&str, &Node)> {
        let has_it = |node: &Node| {
            let Place { project, milestone: name, .. } = &node.place;
            let found = Some(name).filter(|name| !name.is_empty());
            let found = found.and_then(|name| find_milestone(&self.milestones, reader, project, name));
            found.is_some_and(|found| found.id == milestone.id)
        };
        let mut owners: Vec<_> = self.nodes.iter().filter(|(_, node)| has_it(node)).collect();
        owners.sort_unstable_by_key(|(id, _)| *id);
        owners.into_iter().map(|(id, node)| (id.as_str(), node)).collect()
    }

    /// Of each milestone. A task with parts does not count itself, because its parts are its work.
    pub fn progress(&self, reader: &Reader) -> HashMap<String, Progress> {
        let mut progress: HashMap<_, Progress> = HashMap::new();
        for (_, node) in self.nodes.iter().filter(|(id, _)| self.parts(id).is_none()) {
            if let Some(id) = self.milestone(reader, &node.place).id {
                progress.entry(id).or_default().count(node.status);
            }
        }
        progress
    }
}

/// Whether the task would be a part of itself with this parent.
pub(super) fn is_above(database: &Connection, task: &str, parent: &str) -> Result<bool> {
    let find = "WITH RECURSIVE above (id) AS (
            VALUES (?1) UNION SELECT parent FROM tasks JOIN above ON tasks.id = above.id WHERE parent IS NOT NULL
        ) SELECT EXISTS (SELECT 1 FROM above WHERE id = ?2)";
    Ok(database.query_row(find, [parent, task], |row| row.get(0))?)
}

impl Reader {
    /// The project and those around it that share their tasks with it, the nearest one first.
    pub(super) fn way_out<'a>(&'a self, project: &'a str) -> Vec<&'a str> {
        let shared = self.view.shared_projects(project);
        // A removed project still has its tasks.
        if shared.is_empty() { vec![project] } else { shared }
    }

    /// Whether everyone can see the project.
    pub(super) fn is_open(&self, project: &str) -> bool {
        project == NO_PROJECT || self.view.project(&Caller::Unknown, project) == Access::Open
    }
}
