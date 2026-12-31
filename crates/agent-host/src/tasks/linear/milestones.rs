//! The milestones on both sides, and the place of a task among them and under its parent.

use std::sync::Arc;

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{
    Account, Link, Nodes,
    client::Declined,
    import::task_of,
    is_private,
    issue::{InStep, Issue},
    links,
};
use crate::{
    tasks::{
        Reader, TASKS, Tasks,
        change::RELATED,
        milestones::{add, put_in_order},
        restore::touch_in_step,
        touch,
        tree::{Milestone, Tree, find_milestone, is_above, is_same_name, milestones},
    },
    waiting::waiting,
    work::Change,
};

/// The fields of [`There`].
const FIELDS: &str = "id name description targetDate sortOrder";

/// A milestone of a project in Linear.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct There {
    pub id: String,
    #[serde(flatten)]
    content: Content,
    #[serde(default)]
    sort_order: f64,
}

/// What both sides know of a milestone.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Content {
    name: String,
    #[serde(default, deserialize_with = "text_or_nothing")]
    description: String,
    target_date: Option<String>,
}

/// What each side had when they were the same.
#[derive(Deserialize, Serialize)]
struct Known {
    here: Content,
    there: Content,
}

/// The place of a task, with the IDs of Linear. A parent or a milestone that Linear does not have is not here.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct Place {
    pub parent: Option<String>,
    pub milestone: Option<String>,
}

/// The place on each side when they were the same. Linear can have a parent that Circus does not know.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Placed {
    pub here: Place,
    pub there: Place,
}

fn text_or_nothing<'de, D: serde::Deserializer<'de>>(text: D) -> Result<String, D::Error> {
    Ok(Option::deserialize(text)?.unwrap_or_default())
}

impl Content {
    fn of(milestone: &Milestone) -> Self {
        Self {
            name: milestone.name.clone(),
            description: milestone.description.clone(),
            target_date: milestone.date.clone(),
        }
    }

    fn fields(&self) -> Map<String, Value> {
        // Linear takes no text for a description that is not there.
        let description = Some(&self.description).filter(|text| !text.is_empty());
        let fields = json!({ "name": self.name, "description": description, "targetDate": self.target_date });
        let Value::Object(fields) = fields else { unreachable!("it is one") };
        fields
    }
}

impl Milestone {
    fn is_in_step(&self) -> bool {
        self.known().is_some_and(|known| known.here == Content::of(self))
    }

    fn known(&self) -> Option<Known> {
        serde_json::from_str(self.known.as_ref()?).ok()
    }
}

/// The Linear project that gets the tasks of the project: its own, or that of the nearest project around it.
pub(super) fn link_of<'a>(reader: &Reader, links: &'a [Link], project: &str) -> Option<&'a Link> {
    let around = reader.way_out(project);
    around.into_iter().find_map(|id| links.iter().find(|link| link.project == id))
}

/// Brings the milestones of a Linear project that are not here yet, in their order. Those with the same name are one.
pub(super) fn bring(change: &mut Change, reader: &Reader, project: &str, mut found: Vec<There>) -> Result<usize> {
    found.sort_by(|one, other| one.sort_order.total_cmp(&other.sort_order));
    let before = milestones(change)?;
    let is_new = |there: &There| !before.iter().any(|one| one.linear.as_ref() == Some(&there.id));
    let new = found.iter().filter(|there| is_new(there)).count();
    for there in &found {
        join(change, reader, project, there)?;
    }
    if new > 0 {
        let mut own = milestones(change)?;
        own.retain(|milestone| milestone.project == project);
        let place = |one: &Milestone| found.iter().position(|there| one.linear.as_ref() == Some(&there.id));
        own.sort_by_key(|one| (place(one).unwrap_or(usize::MAX), one.position));
        put_in_order(change, own.iter())?;
    }
    Ok(new)
}

/// The name here of a milestone of Linear. At the first time, one that has the same name or a new one belongs to it, and
/// gets the texts that it lacks.
pub(super) fn join(change: &mut Change, reader: &Reader, project: &str, there: &There) -> Result<String> {
    let own = milestones(change)?;
    if let Some(known) = own.iter().find(|milestone| milestone.linear.as_ref() == Some(&there.id)) {
        return Ok(known.name.clone());
    }
    let same = find_milestone(&own, reader, project, &there.content.name);
    let (id, mut here) = match same {
        // Two of Linear can have one name.
        Some(same) if same.linear.is_some() => return Ok(same.name.clone()),
        Some(same) => (same.id.clone(), Content::of(same)),
        None => {
            let name = there.content.name.trim();
            (add(change, project, name)?, Content { name: name.to_owned(), ..Content::default() })
        }
    };
    if here.description.is_empty() {
        here.description = there.content.description.trim().to_owned();
    }
    here.target_date = here.target_date.or_else(|| there.content.target_date.clone());
    let name = here.name.clone();
    let set = "UPDATE task_milestones SET description = ?, date = ? WHERE id = ?";
    change.execute(set, params![here.description, here.target_date, id])?;
    // Whatever is another one here goes to Linear with the next round.
    let filled = |ours: &str, theirs: &str| ours.trim() == theirs.trim();
    let synced = Content {
        name: there.content.name.clone(),
        description: if filled(&here.description, &there.content.description) {
            here.description
        } else {
            there.content.description.clone()
        },
        target_date: there.content.target_date.clone(),
    };
    note(change, &id, &there.id, &Known { here: synced, there: there.content.clone() })?;
    Ok(name)
}

fn note(change: &mut Change, id: &str, linear: &str, known: &Known) -> Result<()> {
    let set = "UPDATE task_milestones SET linear = ?, known = ? WHERE id = ?";
    change.execute(set, params![linear, serde_json::to_string(known)?, id])?;
    touch(change, "task_milestones", id)
}

/// Gives a task the parent that its issue has, once: Circus is the main place from then on. The import made a link of the
/// parent before, and this link goes. Returns whether the task has a parent now that it did not have.
pub(super) fn place(change: &mut Change, reader: &Reader, issue: &Issue, task: &str) -> Result<bool> {
    let find = "SELECT known FROM task_linear WHERE id = ?";
    let known: Option<String> = change.query_row(find, [task], |row| row.get(0))?;
    let Some(mut known) = known.and_then(|known| serde_json::from_str::<InStep>(&known).ok()) else {
        return Ok(false);
    };
    if known.placed.is_some() {
        return Ok(false);
    }
    let there = issue.place();
    let mut is_new = false;
    if let Some(wanted) = &there.parent
        && let Some(parent) = task_of(change, wanted)?
        && !is_above(change, task, &parent)?
        && lets_have(change, reader, task, &parent)?
    {
        let set = "UPDATE tasks SET parent = ? WHERE id = ? AND parent IS NULL";
        is_new = change.execute(set, [&parent, task])? > 0;
        let unlink = "DELETE FROM task_links WHERE kind = ?1 AND (task, other) IN (VALUES (?2, ?3), (?3, ?2))";
        let is_related = issue.related().any(|other| other == wanted);
        let was_linked = !is_related && change.execute(unlink, [RELATED, task, &parent])? > 0;
        if is_new || was_linked {
            // Linear knows both of them like this.
            touch_in_step(change, task)?;
            touch_in_step(change, &parent)?;
        }
    }
    let own = of_task(change, reader, &links(change)?, task)?;
    // The place here counts as sent only where Linear has the same one.
    let same = |here: Option<String>, there: &Option<String>| here.filter(|here| Some(here) == there.as_ref());
    let here = Place {
        parent: same(own.parent.clone(), &there.parent),
        milestone: same(own.milestone.clone(), &there.milestone),
    };
    if here != own {
        change.execute("UPDATE task_linear SET sent = 0 WHERE id = ?", [task])?;
    }
    known.placed = Some(Placed { here, there });
    change.execute("UPDATE task_linear SET known = ? WHERE id = ?", [&serde_json::to_string(&known)?, task])?;
    Ok(is_new)
}

/// A task that everyone sees has no parent in a private project.
fn lets_have(database: &Connection, reader: &Reader, task: &str, parent: &str) -> Result<bool> {
    let is_open = |id: &str| -> Result<bool> {
        let find = "SELECT project FROM tasks WHERE id = ?";
        Ok(reader.is_open(&database.query_row(find, [id], |row| row.get::<_, String>(0))?))
    };
    Ok(!is_open(task)? || is_open(parent)?)
}

/// The place of the task as Linear can have it: in the same workspace, and a milestone only of the same project there.
pub(super) fn of_task(database: &Connection, reader: &Reader, links: &[Link], task: &str) -> Result<Place> {
    let find = "SELECT project, milestone FROM tasks WHERE id = ?";
    let (project, name): (String, String) = database.query_row(find, [task], |row| Ok((row.get(0)?, row.get(1)?)))?;
    let Some(link) = link_of(reader, links, &project) else { return Ok(Place::default()) };
    let find = "SELECT issue, parents.project FROM tasks JOIN tasks AS parents ON parents.id = tasks.parent
        JOIN task_linear ON task_linear.id = parents.id WHERE tasks.id = ? AND url IS NOT NULL";
    let parent: Option<(String, String)> =
        database.query_row(find, [task], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
    let is_there = |project: &str| {
        let other = link_of(reader, links, project);
        reader.can_see(project) && other.is_some_and(|other| other.workspace == link.workspace)
    };
    let parent = parent.filter(|(_, project)| is_there(project)).map(|(issue, _)| issue);
    if name.is_empty() {
        return Ok(Place { parent, milestone: None });
    }
    let own = milestones(database)?;
    let milestone = find_milestone(&own, reader, &project, &name)
        .filter(|one| link_of(reader, links, &one.project).is_some_and(|other| other.linear == link.linear));
    Ok(Place { parent, milestone: milestone.and_then(|milestone| milestone.linear.clone()) })
}

/// Sends the tasks again whose copy lacks this part of their place, because Linear has it only now.
fn send_again(change: &Change, part: &str, tasks: &[String]) -> Result<()> {
    let forget = format!(
        "UPDATE task_linear SET sent = 0
        WHERE id = ? AND json_type(known, '$.placed') = 'object' AND json_extract(known, '$.placed.here.{part}') IS NULL"
    );
    for task in tasks {
        change.execute(&forget, [task])?;
    }
    Ok(())
}

pub(super) fn send_parts_again(change: &Change, parent: &str) -> Result<()> {
    let mut find = change.prepare_cached("SELECT id FROM tasks WHERE parent = ?")?;
    let parts = find.query_map([parent], |row| row.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    send_again(change, "parent", &parts)
}

impl Tasks {
    pub(super) async fn milestones_there(&self, account: &Account, project: &str) -> Result<Vec<There>> {
        #[derive(Deserialize)]
        struct Data {
            project: Found,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Found {
            project_milestones: Nodes<There>,
        }
        let query = format!(
            "query($id: String!) {{ project(id: $id) {{ projectMilestones(first: 250) {{ nodes {{ {FIELDS} }} }} }} }}"
        );
        let answer = self.linear.ask::<Data>(account, &query, json!({ "id": project })).await?;
        Ok(answer.data.project.project_milestones.nodes)
    }

    /// Sends the new and the changed milestones of the projects with a copy. It comes before the tasks, because they name
    /// their milestones.
    pub(super) async fn copy_milestones(self: Arc<Self>) -> Result<()> {
        let tasks = self.clone();
        let waits = waiting(move || {
            // It sees no private project.
            let reader = tasks.agent(None)?;
            tasks.work.read(|database| {
                let links = links(database)?;
                let mut waits = Vec::new();
                for link in links.iter().filter(|link| link.copies && !is_private(&reader, &link.project)) {
                    let mut changed = milestones(database)?;
                    changed.retain(|milestone| {
                        let goes_to = link_of(&reader, &links, &milestone.project);
                        !milestone.is_in_step() && goes_to.is_some_and(|other| other.project == link.project)
                    });
                    if !changed.is_empty() {
                        waits.push((link.account(), link.linear.clone(), changed));
                    }
                }
                Ok(waits)
            })
        })
        .await?;
        for (account, project, milestones) in waits {
            let there = self.milestones_there(&account, &project).await?;
            for milestone in milestones {
                match self.clone().send_milestone(&account, &project, &there, milestone).await {
                    Err(error) if error.is::<Declined>() => println!("Linear did not take a milestone: {error:#}"),
                    result => result?,
                }
            }
        }
        Ok(())
    }

    async fn send_milestone(
        self: Arc<Self>,
        account: &Account,
        project: &str,
        there: &[There],
        milestone: Milestone,
    ) -> Result<()> {
        let here = Content::of(&milestone);
        let own = there.iter().find(|there| milestone.linear.as_ref() == Some(&there.id));
        let same_name = || there.iter().find(|there| is_same_name(there.content.name.trim(), &milestone.name));
        let (id, content) = match own {
            Some(own) => {
                let known =
                    milestone.known().unwrap_or_else(|| Known { here: here.clone(), there: own.content.clone() });
                (own.id.clone(), self.update_milestone(account, own, &here, &known).await?)
            }
            // The names meet here for the first time. A difference goes with the next round.
            None if same_name().is_some() => {
                let there = same_name().expect("it was there a moment ago").clone();
                return waiting(move || {
                    let reader = self.user()?;
                    self.work.change(&TASKS, |change| join(change, &reader, &milestone.project, &there).map(drop))
                })
                .await;
            }
            None => {
                let mut fields = here.fields();
                let id = Uuid::new_v4().to_string();
                fields.insert("id".to_owned(), json!(id));
                fields.insert("projectId".to_owned(), json!(project));
                let query = format!(
                    "mutation($fields: ProjectMilestoneCreateInput!) {{
                        changed: projectMilestoneCreate(input: $fields) {{ projectMilestone {{ {FIELDS} }} }}
                    }}"
                );
                (id, self.change_milestone(account, &query, json!({ "fields": fields })).await?)
            }
        };
        let is_new = own.is_none();
        waiting(move || {
            let reader = self.user()?;
            self.work.change(&TASKS, |change| {
                note(change, &milestone.id, &id, &Known { here, there: content })?;
                if is_new {
                    let tree = Tree::whole(change)?;
                    let owners = tree.owners(&reader, &milestone);
                    let owners: Vec<_> = owners.into_iter().map(|(id, _)| id.to_owned()).collect();
                    send_again(change, "milestone", &owners)?;
                }
                Ok(())
            })
        })
        .await
    }

    /// Changes only what changed here, and nothing that somebody changed in Linear. Returns what Linear has now, with the
    /// old value of each field that the copy left alone, so it is still newer the next time.
    async fn update_milestone(&self, account: &Account, own: &There, here: &Content, known: &Known) -> Result<Content> {
        let (now, before, last) = (own.content.fields(), known.there.fields(), known.here.fields());
        let mut fields = here.fields();
        fields.retain(|name, value| *value != last[name] && *value != now[name]);
        let newer: Vec<_> = fields.keys().filter(|name| now[*name] != before[*name]).cloned().collect();
        fields.retain(|name, _| !newer.contains(name));
        let mut content = own.content.fields();
        if !fields.is_empty() {
            let query = format!(
                "mutation($id: String!, $fields: ProjectMilestoneUpdateInput!) {{
                    changed: projectMilestoneUpdate(id: $id, input: $fields) {{ projectMilestone {{ {FIELDS} }} }}
                }}"
            );
            let variables = json!({ "id": own.id, "fields": fields });
            content = self.change_milestone(account, &query, variables).await?.fields();
        }
        for name in newer {
            content[&name] = before[&name].clone();
        }
        Ok(serde_json::from_value(Value::Object(content))?)
    }

    async fn change_milestone(&self, account: &Account, query: &str, variables: Value) -> Result<Content> {
        #[derive(Deserialize)]
        struct Data {
            changed: Payload,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Payload {
            project_milestone: Option<There>,
        }
        let answer = self.linear.ask::<Data>(account, query, variables).await?;
        Ok(answer.data.changed.project_milestone.context("Linear did not confirm the milestone")?.content)
    }
}
