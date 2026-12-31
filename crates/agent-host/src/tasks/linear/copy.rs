//! The copy of the tasks in Linear, for the projects where the user wants it. It goes in one direction and is never in the
//! way of an agent: a change waits here until Linear takes it.

use std::{
    collections::{HashMap, HashSet},
    fmt::Write,
    sync::Arc,
};

use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    Account, Link, Nodes,
    client::Declined,
    is_private,
    issue::{Content, InStep},
    links,
    milestones::{Place, Placed, of_task, send_parts_again},
};
use crate::{
    tasks::{
        Full, Priority, Reader, Status, TASKS, Tasks, now,
        read::{Linked, full},
        steps::{Step, StepState},
    },
    waiting::waiting,
};

const FIRST_PAUSE: SignedDuration = SignedDuration::from_mins(2);
const LONGEST_PAUSE: SignedDuration = SignedDuration::from_hours(6);

/// A task that Linear does not have as it is now.
struct Waiting {
    id: String,
    /// The version of the task that goes to Linear.
    version: i64,
    issue: String,
    imported: bool,
    /// Whether the issue is there for sure.
    is_there: bool,
    in_step: Option<InStep>,
    tries: u32,
    team: String,
    project: String,
    account: Account,
    task: Full,
    place: Place,
}

/// A status of a team in Linear.
#[derive(Clone, Deserialize)]
struct State {
    id: String,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    position: f64,
}

/// An issue as it is in Linear now.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Known {
    url: String,
    #[serde(flatten)]
    content: Content,
    parent: Option<Id>,
    project_milestone: Option<Id>,
    /// The services that get each change of the issue, such as GitHub.
    synced_with: Option<Vec<Service>>,
    /// Only the request for one issue asks for it.
    document_content: Option<Document>,
}

#[derive(Deserialize)]
struct Id {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Document {
    content_state: Option<String>,
}

impl Known {
    fn place(&self) -> Place {
        let id = |place: &Option<Id>| place.as_ref().map(|place| place.id.clone());
        Place { parent: id(&self.parent), milestone: id(&self.project_milestone) }
    }

    /// The text that Linear gives has only the name of a mentioned person. If it goes back, the mention is gone.
    fn mentions_person(&self) -> bool {
        let state = self.document_content.as_ref().and_then(|document| document.content_state.as_ref());
        let state = state.and_then(|state| STANDARD.decode(state).ok()).unwrap_or_default();
        state.windows(PERSON.len()).any(|part| part == PERSON)
    }
}

const PERSON: &[u8] = b"suggestion_userMentions";

#[derive(Deserialize)]
struct Service {
    service: String,
}

const KNOWN: &str =
    "url title description priority state { id } syncedWith { service } parent { id } projectMilestone { id }";

struct Sent {
    url: String,
    in_step: InStep,
    /// The fields that somebody changed in Linear. The copy leaves them as they are.
    newer: Vec<&'static str>,
    /// The text of the issue mentions a person, so it stays as it is.
    keeps_text: bool,
}

/// A task that Linear does not have, or not as it is now.
pub(super) struct Unsent {
    id: String,
    version: i64,
    pub number: String,
    pub title: String,
    pub is_new: bool,
    /// Linear refused it a short time ago.
    is_later: bool,
    fault: Option<String>,
}

impl Unsent {
    pub fn refusal(&self) -> Option<String> {
        self.fault.as_ref().map(|fault| format!("{} {}: {fault}", self.number, self.title))
    }
}

/// A task goes to the Linear project of its own project, or of the nearest one around it. Those that failed before come last,
/// so one that always fails keeps no other one back. A task comes before its parts, because their issues name its issue.
pub(super) fn unsent(database: &Connection, reader: &Reader, links: &[Link], to: &str) -> Result<Vec<Unsent>> {
    let goes_there = |project: &str| {
        let shared = reader.view.shared_projects(project);
        shared.into_iter().find(|id| links.iter().any(|link| link.project == **id)) == Some(to)
    };
    let mut find = database.prepare_cached(
        "SELECT project, tasks.id, tasks.version, number, title, issue IS NULL, later IS NOT NULL AND later > ?, fault
        FROM tasks LEFT JOIN task_linear ON task_linear.id = tasks.id
        WHERE tasks.version IS NOT sent ORDER BY coalesce(tries, 0), parent IS NOT NULL, tasks.id",
    )?;
    let read = |row: &Row| {
        let task = Unsent {
            id: row.get(1)?,
            version: row.get(2)?,
            number: row.get(3)?,
            title: row.get(4)?,
            is_new: row.get(5)?,
            is_later: row.get(6)?,
            fault: row.get(7)?,
        };
        Ok((row.get::<_, String>(0)?, task))
    };
    let found = find.query_map([now()], read)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(found.into_iter().filter(|(project, _)| goes_there(project)).map(|(_, task)| task).collect())
}

impl Tasks {
    /// Sends each changed task once, with everything that changed since the last time.
    pub async fn copy_changes(self: Arc<Self>, also_refused: bool) -> Result<()> {
        self.clone().copy_milestones().await?;
        let (mut done, mut states) = (HashSet::new(), HashMap::new());
        loop {
            let (tasks, skipped) = (self.clone(), done.clone());
            // The user can make a project private at any time, so each task looks again.
            let Some(next) = waiting(move || tasks.next_to_copy(&skipped, also_refused)).await? else { return Ok(()) };
            done.insert(next.id.clone());
            let result = self.send(&next, &mut states).await;
            // Linear is not there or wants a pause, and the next task would find the same.
            let failure = result.as_ref().err().filter(|error| !error.is::<Declined>()).map(ToString::to_string);
            let tasks = self.clone();
            waiting(move || tasks.note_copy(&next, result)).await?;
            if let Some(failure) = failure {
                anyhow::bail!(failure);
            }
        }
    }

    fn next_to_copy(&self, skipped: &HashSet<String>, also_refused: bool) -> Result<Option<Waiting>> {
        // It sees no private project, so the links of the task name nothing from there.
        let reader = self.agent(None)?;
        self.work.change(&TASKS, |change| {
            let links = links(change)?;
            for link in links.iter().filter(|link| link.copies) {
                if is_private(&reader, &link.project) {
                    // It stays off when the project is open again: the user turns a copy on, and nothing else does.
                    let stop = "UPDATE task_linear_projects SET copies = 0 WHERE project = ?";
                    change.execute(stop, [&link.project])?;
                    continue;
                }
                let next = unsent(change, &reader, &links, &link.project)?
                    .into_iter()
                    .find(|task| (also_refused || !task.is_later) && !skipped.contains(&task.id));
                let Some(Unsent { id, version, .. }) = next else { continue };
                // The ID is here before Linear hears of it, so a lost answer makes no second issue.
                let add = "INSERT OR IGNORE INTO task_linear (id, version, issue, imported) VALUES (?, 1, ?, 0)";
                change.execute(add, [&id, &Uuid::new_v4().to_string()])?;
                let find = "SELECT issue, imported, url IS NOT NULL, tries, team, known FROM task_linear WHERE id = ?";
                let task = full(change, &reader, &id)?;
                let place = of_task(change, &reader, &links, &id)?;
                let Link { team, linear, .. } = link;
                return Ok(Some(change.query_row(find, [&id], |row| {
                    Ok(Waiting {
                        issue: row.get(0)?,
                        imported: row.get(1)?,
                        is_there: row.get(2)?,
                        tries: row.get(3)?,
                        in_step: row.get::<_, Option<String>>(5)?.and_then(|known| serde_json::from_str(&known).ok()),
                        team: row.get::<_, Option<String>>(4)?.unwrap_or_else(|| team.clone()),
                        project: linear.clone(),
                        account: link.account(),
                        id: id.clone(),
                        version,
                        task,
                        place,
                    })
                })?));
            }
            Ok(None)
        })
    }

    async fn send(&self, task: &Waiting, states: &mut HashMap<String, Vec<State>>) -> Result<Sent> {
        if !states.contains_key(&task.team) {
            let found = self.states(task).await?;
            states.insert(task.team.clone(), found);
        }
        let state = state_for(&states[&task.team], task.task.brief.status);
        // A try before can have made it, and only its answer got lost.
        let there = if task.is_there || task.tries > 0 { self.issue(task).await? } else { None };
        match there {
            // A public issue of GitHub would show the State of the task to everyone.
            Some(Known { synced_with: Some(services), .. }) if !services.is_empty() => {
                let names: Vec<_> = services.iter().map(|service| service.service.as_str()).collect();
                let message =
                    format!("Linear sends each change of this issue to {}, so it gets no copy", names.join(", "));
                Err(Declined(message).into())
            }
            Some(there) => self.update(task, state, there).await,
            None if task.is_there => Err(Declined("The issue is not in Linear any more".to_owned()).into()),
            None => self.create(task, state).await,
        }
    }

    async fn create(&self, task: &Waiting, state: Option<&str>) -> Result<Sent> {
        let brief = &task.task.brief;
        let mut fields = json!({
            "id": task.issue,
            "teamId": task.team,
            "projectId": task.project,
            "title": title_of(task),
            "description": text_for_linear(&task.task),
            "priority": priority_in_linear(brief.priority),
        });
        let Place { parent, milestone } = &task.place;
        for (field, value) in
            [("stateId", state), ("parentId", parent.as_deref()), ("projectMilestoneId", milestone.as_deref())]
        {
            if let Some(value) = value {
                fields[field] = json!(value);
            }
        }
        let query = format!(
            "mutation($fields: IssueCreateInput!) {{ changed: issueCreate(input: $fields) {{ issue {{ {KNOWN} }} }} }}"
        );
        let made = self.change(task, &query, json!({ "fields": fields })).await?;
        let placed = Some(Placed { here: task.place.clone(), there: made.place() });
        let in_step = InStep { linear: made.content, status: brief.status, priority: brief.priority, placed };
        Ok(Sent { url: made.url, in_step, newer: Vec::new(), keeps_text: false })
    }

    /// Changes only what is different, and nothing that is newer in Linear.
    async fn update(&self, task: &Waiting, state: Option<&str>, there: Known) -> Result<Sent> {
        let brief = &task.task.brief;
        let mentions_person = there.mentions_person();
        let mut place = there.place();
        let Known { mut url, content: mut now, .. } = there;
        let mut in_step = task.in_step.clone().unwrap_or_else(|| InStep {
            linear: now.clone(),
            status: brief.status,
            priority: brief.priority,
            placed: None,
        });
        // The import still has to bring this parent.
        let waits_for_import = in_step.placed.is_none() && place.parent.is_some() && task.place.parent.is_none();
        let mut placed =
            in_step.placed.take().unwrap_or_else(|| Placed { here: Place::default(), there: place.clone() });
        let is_first = task.in_step.is_none();
        let (title, text, priority) =
            (title_of(task), text_for_linear(&task.task), f64::from(priority_in_linear(brief.priority)));
        let old = &in_step.linear;
        // The name, the field of the request, whether it needs a change, and whether Linear has what it had before.
        let is_same = |one: f64, other: f64| (one - other).abs() < 0.5;
        let is_other_text = now.description.as_ref() != Some(&text);
        let parts = [
            ("title", "title", json!(title), now.title != title, now.title == old.title),
            (
                "text",
                "description",
                json!(text),
                is_other_text && !mentions_person,
                now.description.as_deref().unwrap_or_default() == old.description.as_deref().unwrap_or_default(),
            ),
            (
                "priority",
                "priority",
                json!(priority_in_linear(brief.priority)),
                (is_first || in_step.priority != brief.priority) && !is_same(now.priority, priority),
                is_same(now.priority, old.priority),
            ),
            (
                "status",
                "stateId",
                json!(state),
                (is_first || in_step.status != brief.status) && state.is_some_and(|state| state != now.state.id),
                now.state == old.state,
            ),
            (
                "parent",
                "parentId",
                json!(task.place.parent),
                placed.here.parent != task.place.parent && place.parent != task.place.parent,
                place.parent == placed.there.parent,
            ),
            (
                "milestone",
                "projectMilestoneId",
                json!(task.place.milestone),
                placed.here.milestone != task.place.milestone && place.milestone != task.place.milestone,
                place.milestone == placed.there.milestone,
            ),
        ];
        let (mut fields, mut newer) = (serde_json::Map::new(), Vec::new());
        for (name, field, value, _, is_old) in parts.into_iter().filter(|(_, _, _, is_wanted, _)| *is_wanted) {
            if is_old {
                fields.insert(field.to_owned(), value);
            } else {
                newer.push(name);
            }
        }
        if !fields.is_empty() {
            let query = format!(
                "mutation($id: String!, $fields: IssueUpdateInput!) {{
                    changed: issueUpdate(id: $id, input: $fields) {{ issue {{ {KNOWN} }} }}
                }}"
            );
            let changed = self.change(task, &query, json!({ "id": task.issue, "fields": fields })).await?;
            place = changed.place();
            (url, now) = (changed.url, changed.content);
        }
        // What the copy left alone keeps its old value here, so it is still newer the next time.
        if !newer.contains(&"title") {
            in_step.linear.title = now.title;
        }
        if !newer.contains(&"text") {
            in_step.linear.description = now.description;
        }
        if !newer.contains(&"priority") && in_step.priority != brief.priority {
            (in_step.linear.priority, in_step.priority) = (now.priority, brief.priority);
        }
        if !newer.contains(&"status") && in_step.status != brief.status {
            (in_step.linear.state, in_step.status) = (now.state, brief.status);
        }
        if !newer.contains(&"parent") {
            (placed.here.parent, placed.there.parent) = (task.place.parent.clone(), place.parent);
        }
        if !newer.contains(&"milestone") {
            (placed.here.milestone, placed.there.milestone) = (task.place.milestone.clone(), place.milestone);
        }
        in_step.placed = Some(placed).filter(|_| !waits_for_import);
        Ok(Sent { url, in_step, newer, keeps_text: is_other_text && mentions_person })
    }

    async fn change(&self, task: &Waiting, query: &str, variables: Value) -> Result<Known> {
        #[derive(Deserialize)]
        struct Changed {
            changed: Payload,
        }
        #[derive(Deserialize)]
        struct Payload {
            issue: Option<Known>,
        }
        let answer = self.linear.ask::<Changed>(&task.account, query, variables).await?;
        answer.data.changed.issue.context("Linear did not confirm the copy")
    }

    async fn states(&self, task: &Waiting) -> Result<Vec<State>> {
        #[derive(Deserialize)]
        struct Data {
            team: Team,
        }
        #[derive(Deserialize)]
        struct Team {
            states: Nodes<State>,
        }
        let query = "query($id: String!) { team(id: $id) { states { nodes { id name type position } } } }";
        Ok(self.linear.ask::<Data>(&task.account, query, json!({ "id": task.team })).await?.data.team.states.nodes)
    }

    async fn issue(&self, task: &Waiting) -> Result<Option<Known>> {
        #[derive(Deserialize)]
        struct Data {
            issues: Nodes<Known>,
        }
        let query = format!(
            "query($id: ID!) {{
                issues(filter: {{ id: {{ eq: $id }} }}, includeArchived: true) {{
                    nodes {{ {KNOWN} documentContent {{ contentState }} }}
                }}
            }}"
        );
        let mut answer = self.linear.ask::<Data>(&task.account, &query, json!({ "id": task.issue })).await?;
        Ok(answer.data.issues.nodes.pop())
    }

    fn note_copy(&self, task: &Waiting, result: Result<Sent>) -> Result<()> {
        self.work.change(&TASKS, |change| {
            let find = "SELECT version FROM task_linear WHERE id = ?";
            let from = change.query_row(find, [&task.id], |row| row.get(0)).optional()?;
            let version = change.replace("task_linear", &task.id, from.context("the copy has a record")?)?;
            match result {
                // A change that came meanwhile has another version and goes next time.
                Ok(Sent { url, in_step, newer, keeps_text }) => {
                    let mut left = Vec::new();
                    if !newer.is_empty() {
                        left.push(format!("somebody changed the {} there", newer.join(" and the ")));
                    }
                    if keeps_text {
                        left.push("its text mentions a person, and a copy would break that".to_owned());
                    }
                    let fault = (!left.is_empty()).then(|| format!("{}. The copy left it as it is", left.join(". ")));
                    let set = "UPDATE task_linear SET version = ?, url = ?, team = ?, sent = ?, copied = ?, fault = ?,
                        known = ?, tries = 0, later = NULL WHERE id = ?";
                    change.execute(
                        set,
                        params![
                            version,
                            url,
                            task.team,
                            task.version,
                            now(),
                            fault,
                            serde_json::to_string(&in_step)?,
                            task.id
                        ],
                    )?;
                    if !task.is_there {
                        send_parts_again(change, &task.id)?;
                    }
                }
                // Linear did not answer, so it said nothing about the task.
                Err(error) if !error.is::<Declined>() => {
                    let set = "UPDATE task_linear SET version = ?, tries = tries + 1 WHERE id = ?";
                    change.execute(set, params![version, task.id])?;
                }
                Err(error) => {
                    let pause = FIRST_PAUSE.saturating_mul(1_i32 << task.tries.min(10)).min(LONGEST_PAUSE);
                    let later = format!("{:.3}", Timestamp::now() + pause);
                    let set =
                        "UPDATE task_linear SET version = ?, fault = ?, tries = tries + 1, later = ? WHERE id = ?";
                    change.execute(set, params![version, format!("{error:#}"), later, task.id])?;
                }
            }
            Ok(())
        })
    }
}

/// Linear gives a copy a number of its own, so the title has the one of Circus. An imported task has only one number.
fn title_of(task: &Waiting) -> String {
    let brief = &task.task.brief;
    if task.imported { brief.title.clone() } else { format!("{} {}", brief.number, brief.title) }
}

const fn priority_in_linear(priority: Priority) -> u8 {
    match priority {
        Priority::Urgent => 1,
        Priority::High => 2,
        Priority::Medium => 3,
        Priority::Low => 4,
    }
}

/// The first status of the kind. A team can have more of them, such as "In Review" and "Blocked".
fn state_for(states: &[State], status: Status) -> Option<&str> {
    let kind = match status {
        Status::Backlog => "backlog",
        Status::Next => "unstarted",
        Status::Working => "started",
        Status::Done => "completed",
        Status::Canceled => "canceled",
    };
    let is_usual = |state: &State| state.name.to_lowercase().starts_with("cancel");
    let of_kind = states.iter().filter(|state| state.kind == kind);
    let first = of_kind.min_by(|one, other| {
        let usual = is_usual(other).cmp(&is_usual(one));
        usual.then(one.position.total_cmp(&other.position))
    });
    first.map(|state| state.id.as_str())
}

/// Everything of the task that Linear has no field for.
fn text_for_linear(task: &Full) -> String {
    let mut text = task.description.clone();
    let step_line = |step: &Step| {
        let mark = if step.state == StepState::Done { "x" } else { " " };
        format!("- [{mark}] {}", step.text)
    };
    let steps: Vec<_> = task.todo.iter().map(step_line).collect();
    let numbers = |tasks: &[Linked]| {
        tasks.iter().map(|task| format!("- {} {}", task.number, task.title)).collect::<Vec<_>>().join("\n")
    };
    let parts = [
        ("State", task.state.clone()),
        ("Steps", steps.join("\n")),
        ("Findings", task.findings.clone()),
        ("Deviations", task.deviations.clone()),
        ("Verification", task.verification.clone()),
        ("Blocked by", numbers(&task.blocked_by)),
        ("Blocks", numbers(&task.blocks)),
        ("Related", numbers(&task.related)),
        ("Why this priority", task.brief.reason.clone()),
    ];
    for (name, part) in parts.iter().filter(|(_, part)| !part.is_empty()) {
        write!(text, "\n\n## {name}\n\n{part}").expect("a text takes everything");
    }
    text.push_str("\n\n---\n\nA copy from Circus. A change here does not go back to Circus.");
    text.trim_start().to_owned()
}
