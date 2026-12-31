//! The milestones: the larger goals of a project, in the order of the user.

use anyhow::Result;
use jiff::civil::Date;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use super::{
    NO_PROJECT, Reader, Refused, TASKS, Tasks, Why, now,
    read::Brief,
    touch,
    tree::{Milestone, Progress, Tree, find_milestone, is_same_name, milestones},
};
use crate::work::Change;

pub(super) const TABLES: &str = "
    CREATE TABLE task_milestones (
        id TEXT PRIMARY KEY,
        version INTEGER NOT NULL,
        project TEXT NOT NULL,
        name TEXT NOT NULL,
        description TEXT NOT NULL DEFAULT '',
        position INTEGER NOT NULL,
        date TEXT,
        finished TEXT,
        linear TEXT UNIQUE,
        known TEXT
    ) STRICT;
    ALTER TABLE tasks ADD COLUMN parent TEXT;
    CREATE INDEX tasks_of_parent ON tasks (parent);
";
/// Stands for no milestone, no parent, no date and no project.
pub(super) const NONE: &str = "none";

/// Everything that is there changes. An empty text or `none` removes a date.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MilestoneEdit {
    name: Option<String>,
    description: Option<String>,
    date: Option<String>,
    finished: Option<bool>,
    /// The name of the one that comes before it.
    after: Option<String>,
    first: bool,
    /// The version that the agent read. It is only for a description that takes the place of another one.
    version: Option<i64>,
}

/// Which milestone an agent means.
#[derive(Debug, Deserialize)]
pub struct Named {
    /// The name or the ID.
    name: String,
    /// The name or the ID, or that of the caller.
    project: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MilestoneState {
    Open,
    Finished,
}

#[derive(Debug, Serialize)]
pub struct MilestoneBrief {
    pub id: String,
    pub version: i64,
    pub name: String,
    pub description: String,
    pub state: MilestoneState,
    /// Among the milestones of the same project.
    pub position: i64,
    pub date: Option<String>,
    /// The time when an agent finished it.
    pub finished: Option<String>,
    pub project: Option<String>,
    pub project_id: Option<String>,
    /// The row of the outermost project that shares it.
    pub shared_in: Option<String>,
    /// How many tasks are done, and all of them. The parts of a task count in its place, and no canceled ones.
    pub tasks: (usize, usize),
    /// How many of them an agent works on.
    pub working: usize,
}

#[derive(Debug, Serialize)]
pub struct FullMilestone {
    #[serde(flatten)]
    pub brief: MilestoneBrief,
    pub list: Vec<Brief>,
}

impl MilestoneBrief {
    fn of(milestone: &Milestone, reader: &Reader, tasks: Progress) -> Self {
        let project = Some(milestone.project.as_str()).filter(|project| *project != NO_PROJECT);
        Self {
            id: milestone.id.clone(),
            version: milestone.version,
            name: milestone.name.clone(),
            description: milestone.description.clone(),
            state: if milestone.finished.is_some() { MilestoneState::Finished } else { MilestoneState::Open },
            position: milestone.position,
            date: milestone.date.clone(),
            finished: milestone.finished.clone(),
            project: project.and_then(|id| reader.view.name_of_project(id)).map(ToOwned::to_owned),
            project_id: project.map(ToOwned::to_owned),
            shared_in: project.map(|project| reader.whole_of(project).to_owned()),
            tasks: (tasks.done, tasks.all),
            working: tasks.working,
        }
    }
}

impl Tree {
    pub(super) fn briefs(&self, reader: &Reader) -> Vec<MilestoneBrief> {
        let progress = self.progress(reader);
        let tasks = |id| progress.get(id).copied().unwrap_or_default();
        self.milestones.iter().map(|one| MilestoneBrief::of(one, reader, tasks(&one.id))).collect()
    }

    fn brief(&self, reader: &Reader, id: &str) -> MilestoneBrief {
        self.briefs(reader).into_iter().find(|brief| brief.id == id).expect("the reader sees it")
    }

    /// The nearest one outward, or the only one with this name further in.
    fn named(&self, reader: &Reader, wanted: &Named) -> Result<&Milestone> {
        let Named { name, project } = wanted;
        let name = name.trim();
        let project = reader.project(project.as_deref())?;
        if let Some(found) = find_milestone(&self.milestones, reader, &project, name) {
            return Ok(found);
        }
        let whole = reader.whole_of(&project);
        let inside = self.milestones.iter().filter(|milestone| reader.is_part_of(&milestone.project, whole));
        let inside: Vec<_> = inside.collect();
        let mut found = inside.iter().filter(|milestone| milestone.id == name || is_same_name(&milestone.name, name));
        match (found.next(), found.next()) {
            (Some(found), None) => Ok(found),
            (Some(_), Some(_)) => {
                Err(Refused::wrong(format!("Several projects have a milestone {name}. Name one with --project")))
            }
            _ => Err(no_milestone(name, inside.into_iter())),
        }
    }
}

/// `there` are the ones that the agent can choose.
pub(super) fn no_milestone<'a>(name: &str, there: impl Iterator<Item = &'a Milestone>) -> anyhow::Error {
    let names: Vec<_> = there.map(|milestone| milestone.name.as_str()).collect();
    let choice = if names.is_empty() { String::new() } else { format!("Choose one of: {}. ", names.join(", ")) };
    let way = format!("`hc tasks milestone new \"{name}\"` makes it");
    Refused { why: Why::Missing, message: format!("There is no milestone {name}. {choice}{way}") }.into()
}

impl Tasks {
    /// Those of the outermost project around the caller, with all projects in it.
    pub fn milestones(&self, reader: &Reader, project: Option<&str>) -> Result<Vec<MilestoneBrief>> {
        self.settle()?;
        let own = reader.project(project)?;
        let whole = if project.is_some() { own.as_str() } else { reader.whole_of(&own) };
        self.work.read(|database| {
            let mut tree = Tree::seen_by(reader, database)?.briefs(reader);
            // Tasks of an inner project can have those around it too.
            let around = reader.way_out(whole);
            tree.retain(|milestone| {
                let project = milestone.project_id.as_deref().unwrap_or(NO_PROJECT);
                around.contains(&project) || reader.is_part_of(project, whole)
            });
            Ok(tree)
        })
    }

    pub fn show_milestone(&self, reader: &Reader, wanted: &Named) -> Result<FullMilestone> {
        self.settle()?;
        self.work.read(|database| {
            let tree = Tree::seen_by(reader, database)?;
            let id = &tree.named(reader, wanted)?.id;
            let mut list = self.briefs(database, reader, &tree)?;
            list.retain(|task| task.milestone_id.as_ref() == Some(id));
            Ok(FullMilestone { brief: tree.brief(reader, id), list })
        })
    }

    /// It belongs to the outermost project around the caller, so all projects in it can use it.
    pub fn add_milestone(
        &self,
        reader: &Reader,
        project: Option<&str>,
        edit: &MilestoneEdit,
    ) -> Result<MilestoneBrief> {
        self.settle()?;
        let own = reader.project(project)?;
        let project = if project.is_some() { own.as_str() } else { reader.whole_of(&own) };
        let name = edit.name.as_deref().unwrap_or_default();
        self.work.change(&TASKS, |change| {
            let id = add(change, project, name)?;
            apply(change, reader, &id, edit)?;
            Ok(Tree::seen_by(reader, change)?.brief(reader, &id))
        })
    }

    pub fn edit_milestone(&self, reader: &Reader, wanted: &Named, edit: &MilestoneEdit) -> Result<MilestoneBrief> {
        self.settle()?;
        self.work.change(&TASKS, |change| {
            let id = Tree::seen_by(reader, change)?.named(reader, wanted)?.id.clone();
            apply(change, reader, &id, edit)?;
            Ok(Tree::seen_by(reader, change)?.brief(reader, &id))
        })
    }

    /// Only one without tasks goes, so no task loses its place by the way.
    pub fn remove_milestone(&self, reader: &Reader, wanted: &Named) -> Result<MilestoneBrief> {
        self.settle()?;
        self.work.change(&TASKS, |change| {
            let tree = Tree::seen_by(reader, change)?;
            let milestone = tree.named(reader, wanted)?;
            let whole = Tree::whole(change)?;
            let owners = whole.owners(reader, milestone);
            if !owners.is_empty() {
                let seen = owners.iter().filter(|(_, node)| reader.can_see(&node.place.project));
                let numbers: Vec<_> = seen.map(|(_, node)| node.number.as_str()).collect();
                let has = format!("{} has {} tasks: {}", milestone.name, owners.len(), numbers.join(" "));
                let way = "Give them another one first: `hc tasks edit NUMBERS --milestone NAME`, or none";
                return Err(Refused::wrong(format!("{has}. {way}")));
            }
            change.replace("task_milestones", &milestone.id, milestone.version)?;
            change.execute("DELETE FROM task_milestones WHERE id = ?", [&milestone.id])?;
            Ok(tree.brief(reader, &milestone.id))
        })
    }

    /// Makes a milestone for each name that has none: an older host or a move of a project leaves such names.
    pub(super) fn adopt_milestones(&self) -> Result<()> {
        let is_missing = |database: &Connection| Ok(!missing(database, &self.user()?)?.is_empty());
        if !self.work.read(is_missing)? {
            return Ok(());
        }
        let reader = self.user()?;
        self.work.change(&TASKS, |change| {
            for (project, name) in missing(change, &reader)? {
                // An earlier one of them can be for this name too.
                if find_milestone(&milestones(change)?, &reader, &project, &name).is_none() {
                    add(change, reader.whole_of(&project), &name)?;
                }
            }
            Ok(())
        })
    }
}

/// The project and the name of each milestone that is only a text.
fn missing(database: &Connection, reader: &Reader) -> Result<Vec<(String, String)>> {
    let mut find = database.prepare_cached(
        "SELECT project, milestone FROM tasks WHERE milestone != '' GROUP BY project, milestone ORDER BY min(id)",
    )?;
    let mut names = find.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let there = milestones(database)?;
    names.retain(|(project, name): &(String, String)| find_milestone(&there, reader, project, name).is_none());
    Ok(names)
}

/// At the end of the milestones of the project.
pub(super) fn add(change: &mut Change, project: &str, name: &str) -> Result<String> {
    let new = change.add();
    let add = "INSERT INTO task_milestones (id, version, project, name, position)
        VALUES (?1, ?2, ?3, ?4, (SELECT coalesce(max(position), 0) + 1 FROM task_milestones WHERE project = ?3))";
    change.execute(add, params![new.id, new.version, project, name])?;
    Ok(new.id)
}

fn apply(change: &mut Change, reader: &Reader, id: &str, edit: &MilestoneEdit) -> Result<()> {
    let there = milestones(change)?;
    let old = there.iter().find(|milestone| milestone.id == id).expect("the caller found it");
    if let Some(name) = &edit.name {
        rename(change, reader, old, &there, name.trim())?;
    }
    if let Some(description) = &edit.description {
        check_version(old, edit.version)?;
        change.execute("UPDATE task_milestones SET description = ? WHERE id = ?", [description.trim(), id])?;
    }
    if let Some(date) = &edit.date {
        change.execute("UPDATE task_milestones SET date = ? WHERE id = ?", params![to_date(date.trim())?, id])?;
    }
    if let Some(finished) = edit.finished.filter(|finished| *finished != old.finished.is_some()) {
        let finished = finished.then(now);
        change.execute("UPDATE task_milestones SET finished = ? WHERE id = ?", params![finished, id])?;
    }
    if edit.first || edit.after.is_some() {
        let after = match &edit.after {
            Some(name) => {
                let mut own = there.iter().filter(|milestone| milestone.project == old.project);
                let found = own.clone().find(|other| other.id != id && is_same_name(&other.name, name.trim()));
                Some(found.ok_or_else(|| no_milestone(name, own.by_ref()))?.id.as_str())
            }
            None => None,
        };
        let mut order: Vec<_> = there.iter().filter(|milestone| milestone.project == old.project).collect();
        order.retain(|milestone| milestone.id != id);
        let at = after.map_or(0, |after| order.iter().take_while(|other| other.id != after).count() + 1);
        order.insert(at, old);
        put_in_order(change, order.into_iter())?;
    }
    touch(change, "task_milestones", id)
}

/// Gives them the positions from 1.
pub(super) fn put_in_order<'a>(change: &mut Change, order: impl Iterator<Item = &'a Milestone>) -> Result<()> {
    for (position, milestone) in (1..).zip(order).filter(|(position, milestone)| *position != milestone.position) {
        change.execute("UPDATE task_milestones SET position = ? WHERE id = ?", params![position, milestone.id])?;
        touch(change, "task_milestones", &milestone.id)?;
    }
    Ok(())
}

/// The tasks get the new name too. They have no other change, so Linear does not get them again.
fn rename(change: &Change, reader: &Reader, old: &Milestone, there: &[Milestone], name: &str) -> Result<()> {
    if name.is_empty() || name == NONE || name.contains('\n') {
        return Err(Refused::wrong("Give the milestone a name in one line. It cannot be `none`"));
    }
    let around = reader.way_out(&old.project);
    let mut others = there.iter().filter(|other| other.id != old.id && around.contains(&other.project.as_str()));
    if let Some(other) = others.find(|other| is_same_name(&other.name, name)) {
        return Err(Refused::wrong(format!("There is a milestone {} already", other.name)));
    }
    let tree = Tree::whole(change)?;
    for (task, _) in tree.owners(reader, old) {
        change.execute("UPDATE tasks SET milestone = ? WHERE id = ?", [name, task])?;
    }
    change.execute("UPDATE task_milestones SET name = ? WHERE id = ?", [name, &old.id])?;
    Ok(())
}

/// Two agents can write the same description. The second one must read what the first one wrote.
fn check_version(old: &Milestone, version: Option<i64>) -> Result<()> {
    let name = &old.name;
    let again =
        format!("Read it with `hc tasks milestone show \"{name}\"`, and give the version from there as --version");
    match version {
        Some(version) if version != old.version => {
            let message = format!("The milestone {name} changed after you read it. {again}");
            Err(Refused { why: Why::Stale, message }.into())
        }
        None if !old.description.is_empty() => {
            Err(Refused::wrong(format!("The milestone {name} has a description already. {again}")))
        }
        _ => Ok(()),
    }
}

fn to_date(text: &str) -> Result<Option<String>> {
    if text.is_empty() || text == NONE {
        return Ok(None);
    }
    let date: Date = text.parse().map_err(|_| Refused::wrong(format!("{text} is no date such as 2027-02-28")))?;
    Ok(Some(date.to_string()))
}
