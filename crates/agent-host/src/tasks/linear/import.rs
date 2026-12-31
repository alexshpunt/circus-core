//! The tasks that come from Linear: all of a project when the user imports it, and later the new ones of the GitHub
//! receiver. Each one comes once, because the ID of its issue stays with the task.

use std::{collections::HashSet, sync::Arc};

use anyhow::{Context, Result};
use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{
    Account, Link, connect,
    issue::{FEW, FIELDS, Issue, MANY, Page},
    links, milestones,
};
use crate::{
    tasks::{
        NO_PROJECT, Reader, TASKS, Tasks,
        change::{BLOCKS, RELATED},
        log, numbers,
        restore::{id_from, touch_in_step},
        text_of, touch,
    },
    waiting::waiting,
    work::Change,
};

const PAGE: u32 = 50;
/// The author of the lines that Circus writes about the import.
const LINEAR: &str = "Linear";
/// The GitHub receiver writes one of them into each task that it makes.
const RECEIVER: [&str; 2] = ["GitHub intake: ", "Upstream sync alert: "];
/// Linear can show a task a short time after its creation.
const LATE: SignedDuration = SignedDuration::from_mins(10);

#[derive(Debug, Serialize)]
pub struct Imported {
    /// The name of the project in Circus, and the one in Linear.
    pub project: String,
    pub linear: String,
    pub added: usize,
    /// They were here before and stay as they are, but get the parent that they had in Linear.
    pub known: usize,
    pub milestones: usize,
    /// How many tasks, also of those from before, got their parent.
    pub parents: usize,
    /// The tasks of Circus that got a new number, because Linear has a task with theirs: the old one and the new one.
    pub renumbered: Vec<(String, String)>,
}

#[derive(Default)]
struct Stored {
    added: usize,
    parents: usize,
    renumbered: Vec<(String, String)>,
}

impl Tasks {
    /// Brings all tasks and milestones of a Linear project that are not here yet.
    pub async fn import(
        self: Arc<Self>,
        terminal: Option<String>,
        linear: String,
        project: Option<String>,
    ) -> Result<Imported> {
        let tasks = self.clone();
        let place = waiting(move || tasks.place(terminal.as_deref(), project.as_deref())).await?;
        let (workspace, found) = self.linear_project(&place.folder, &linear).await?;
        let account = Account { folder: place.folder.clone(), workspace: Some(workspace.clone()) };
        let filter = json!({ "project": { "id": { "eq": found.id } } });
        let started = Timestamp::now();
        let issues = self.issues(&account, filter).await?;
        let there = self.milestones_there(&account, &found.id).await?;
        let count = issues.len();
        waiting(move || {
            let reader = self.user()?;
            self.work.change(&TASKS, |change| {
                connect(change, &place, &workspace, &found)?;
                // The import has everything that the receiver made until now.
                let look = "INSERT OR IGNORE INTO task_linear_looks (workspace, seen) VALUES (?, ?)";
                change.execute(look, params![workspace, format!("{:.3}", started - LATE)])?;
                let milestones = milestones::bring(change, &reader, &place.project, there)?;
                let issues = issues.iter().map(|issue| (issue, place.project.as_str())).collect();
                let Stored { added, parents, renumbered } = store(change, &reader, issues)?;
                let known = count - added;
                let (project, linear) = (place.name, found.name);
                Ok(Imported { project, linear, added, known, milestones, parents, renumbered })
            })
        })
        .await
    }

    /// One request for each workspace asks for the new tasks of the GitHub receiver in all projects.
    pub async fn look_for_tasks(self: Arc<Self>) -> Result<()> {
        let tasks = self.clone();
        let links = waiting(move || tasks.work.read(links)).await?;
        let mut asked = HashSet::new();
        for link in &links {
            if asked.insert(link.workspace.clone()) {
                self.clone().look_in(link).await?;
            }
        }
        Ok(())
    }

    async fn look_in(self: Arc<Self>, link: &Link) -> Result<()> {
        let (tasks, workspace) = (self.clone(), link.workspace.clone());
        let find = "SELECT seen FROM task_linear_looks WHERE workspace = ?";
        let seen: Option<String> = waiting(move || {
            tasks.work.read(|database| Ok(database.query_row(find, [workspace], |row| row.get(0)).optional()?))
        })
        .await?;
        // A project that only gets copies never had an import.
        let started = Timestamp::now();
        let seen = seen.unwrap_or_else(|| format!("{:.3}", started - LATE));
        let marks: Vec<_> = RECEIVER.iter().map(|mark| json!({ "description": { "contains": mark } })).collect();
        let filter = json!({ "createdAt": { "gt": seen }, "or": marks });
        let issues = self.issues(&link.account(), filter).await?;
        let workspace = link.workspace.clone();
        waiting(move || {
            let reader = self.user()?;
            self.work.change(&TASKS, |change| {
                let links = links(change)?;
                // The import brings a task of another Linear project when the user connects it.
                let project_of = |issue: &Issue| match &issue.project {
                    None => Some(NO_PROJECT.to_owned()),
                    Some(project) => {
                        links.iter().find(|link| link.linear == project.id).map(|link| link.project.clone())
                    }
                };
                let wanted: Vec<_> = issues.iter().filter_map(|issue| Some((issue, project_of(issue)?))).collect();
                store(change, &reader, wanted.iter().map(|(issue, project)| (*issue, project.as_str())).collect())?;
                let look = "INSERT OR REPLACE INTO task_linear_looks (workspace, seen) VALUES (?, ?)";
                change.execute(look, params![workspace, format!("{:.3}", started - LATE)])?;
                Ok(())
            })
        })
        .await
    }

    /// Also those that Linear put into its archive.
    async fn issues(&self, account: &Account, filter: serde_json::Value) -> Result<Vec<Issue>> {
        #[derive(Deserialize)]
        struct Data {
            issues: Page<Issue>,
        }
        #[derive(Deserialize)]
        struct One {
            issue: Issue,
        }
        let list = format!(
            "query($filter: IssueFilter!, $first: Int!, $after: String, $connected: Int!) {{
                issues(first: $first, after: $after, filter: $filter, includeArchived: true, orderBy: createdAt) {{
                    nodes {{ ...Fields }}
                    pageInfo {{ hasNextPage endCursor }}
                }}
            }} {FIELDS}"
        );
        let one = format!("query($id: String!, $connected: Int!) {{ issue(id: $id) {{ ...Fields }} }} {FIELDS}");
        let (mut issues, mut after) = (Vec::new(), None);
        loop {
            let variables = json!({ "filter": filter, "first": PAGE, "after": after, "connected": FEW });
            let page = self.linear.ask::<Data>(account, &list, variables).await?.data.issues;
            for mut issue in page.nodes.into_iter().filter(|issue| !issue.is_trashed()) {
                if !issue.is_whole() {
                    let variables = json!({ "id": issue.id, "connected": MANY });
                    issue = self.linear.ask::<One>(account, &one, variables).await?.data.issue;
                }
                if !issue.is_whole() {
                    println!(
                        "{} has more than {MANY} comments or links in Linear. The rest stays there",
                        issue.identifier
                    );
                }
                issues.push(issue);
            }
            if !page.page_info.has_next_page {
                return Ok(issues);
            }
            after = Some(page.page_info.end_cursor.context("Linear does not tell where the next page begins")?);
        }
    }
}

/// Stores the issues that are not here yet, each with its project, and links them with the others.
fn store(change: &mut Change, reader: &Reader, mut issues: Vec<(&Issue, &str)>) -> Result<Stored> {
    // The lists have the oldest one first, and their order comes from the IDs.
    issues.sort_by_key(|(issue, _)| issue.created_at);
    let mut stored = Stored::default();
    let mut new = Vec::new();
    for &(issue, project) in &issues {
        if task_of(change, &issue.id)?.is_some() {
            continue;
        }
        let number = free_number(change, reader, project, &issue.identifier, &mut stored.renumbered)?;
        new.push((issue, add(change, reader, issue, project, &number)?));
    }
    stored.added = new.len();
    let added: HashSet<_> = new.iter().map(|(_, task)| task.clone()).collect();
    for (issue, task) in &new {
        let blocks = issue.blocks().map(|other| (BLOCKS, true, other));
        let blocked_by = issue.blocked_by().map(|other| (BLOCKS, false, other));
        let related = issue.related().map(|other| (RELATED, true, other));
        for (kind, is_first, other) in blocks.chain(blocked_by).chain(related) {
            // A link to a task that is not here stays in Linear only.
            let Some(other) = task_of(change, other)?.filter(|other| other != task) else { continue };
            let (from, to) = if is_first { (task, &other) } else { (&other, task) };
            let find = "SELECT EXISTS (SELECT 1 FROM task_links WHERE kind = ?1 AND task = ?3 AND other = ?2)";
            let is_turned: bool = change.query_row(find, [kind, from, to], |row| row.get(0))?;
            let link = "INSERT OR IGNORE INTO task_links (task, kind, other) VALUES (?, ?, ?)";
            if !is_turned && change.execute(link, [from, kind, to])? > 0 && !added.contains(&other) {
                // Linear has this link too.
                touch_in_step(change, &other)?;
            }
        }
    }
    for (issue, _) in issues {
        let task = task_of(change, &issue.id)?.expect("all of them are here now");
        stored.parents += usize::from(milestones::place(change, reader, issue, &task)?);
    }
    Ok(stored)
}

pub(super) fn task_of(database: &Connection, issue: &str) -> Result<Option<String>> {
    let mut find = database.prepare_cached("SELECT id FROM task_linear WHERE issue = ?")?;
    Ok(find.query_row([issue], |row| row.get(0)).optional()?)
}

/// The number of Linear stands in commits and pull requests, so a task of Circus with the same one gets another. Only a
/// task of a second workspace can have it for good.
fn free_number(
    change: &mut Change,
    reader: &Reader,
    project: &str,
    wanted: &str,
    renumbered: &mut Vec<(String, String)>,
) -> Result<String> {
    let name = |id: &str| reader.view.projects().find(|(other, _)| *other == id).map_or("", |(_, name)| name);
    numbers::give_up_prefix(change, wanted)?;
    let find = "SELECT id, project, EXISTS (SELECT 1 FROM task_linear WHERE task_linear.id = tasks.id AND imported)
        FROM tasks WHERE number = ?";
    let holder: Option<(String, String, bool)> =
        change.query_row(find, [wanted], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).optional()?;
    match holder {
        None => Ok(wanted.to_owned()),
        Some((_, _, true)) => numbers::next(change, project, name(project)),
        Some((id, project, false)) => {
            let number = numbers::next(change, &project, name(&project))?;
            change.execute("UPDATE tasks SET number = ? WHERE id = ?", [&number, &id])?;
            let text = format!("The number was {wanted} before. Now {wanted} is a task that came from Linear");
            log(change, &id, "Circus", &text)?;
            touch(change, "tasks", &id)?;
            renumbered.push((wanted.to_owned(), number));
            Ok(wanted.to_owned())
        }
    }
}

fn add(change: &mut Change, reader: &Reader, issue: &Issue, project: &str, number: &str) -> Result<String> {
    let milestone = match &issue.project_milestone {
        Some(there) => milestones::join(change, reader, project, there)?,
        None => String::new(),
    };
    let new = change.add();
    let time = |time: Timestamp| format!("{time:.3}");
    let (status, priority) = (text_of(issue.status()), text_of(issue.priority()));
    let labels = serde_json::to_string(&issue.labels())?;
    let description = issue.description.as_deref().unwrap_or_default().trim();
    let add = "INSERT INTO tasks
        (id, version, number, project, title, status, priority, milestone, labels, description, texts, created, changed,
            ended)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?2, ?11, ?12, ?13)";
    let ended = issue.ended().map(time);
    change.execute(
        add,
        params![
            new.id,
            new.version,
            number,
            project,
            issue.title,
            status,
            priority,
            milestone,
            labels,
            description,
            time(issue.created_at),
            time(issue.updated_at),
            ended,
        ],
    )?;
    let mut comments: Vec<_> = issue.comments.nodes.iter().collect();
    comments.sort_by_key(|comment| comment.created_at);
    for comment in comments {
        let line = "INSERT INTO task_log (id, task, time, author, text) VALUES (?, ?, ?, ?, ?)";
        let (id, at) = (id_from(comment.created_at), time(comment.created_at));
        change.execute(line, [&id, &new.id, &at, comment.author(), comment.body.trim()])?;
    }
    log(change, &new.id, LINEAR, &format!("Came from {}. Its status there was {}", issue.url, issue.state.name))?;
    let link = "INSERT INTO task_linear (id, version, issue, imported, team, url, sent, known)
        VALUES (?1, ?2, ?3, 1, ?4, ?5, ?2, ?6)";
    let known = serde_json::to_string(&issue.in_step())?;
    change.execute(link, params![new.id, new.version, issue.id, issue.team.id, issue.url, known])?;
    Ok(new.id)
}
