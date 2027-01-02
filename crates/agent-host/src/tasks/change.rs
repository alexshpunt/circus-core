//! What an agent changes in a task.

use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{
    Full, Head, Priority, Reader, Refused, Status, TASKS, Tasks, Why, chat_of_record, head,
    holder::own_task,
    log,
    milestones::{NONE, no_milestone},
    now, numbers,
    read::{Brief, full},
    spent::end_period,
    text_of, touch,
    tree::{find_milestone, is_above, is_same_name, milestones},
};
use crate::work::Change;

pub(super) const BLOCKS: &str = "blocks";
pub(super) const RELATED: &str = "related";

/// Everything that is there changes. An empty text removes a reason, and also `none` removes a milestone or a parent.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Edit {
    title: Option<String>,
    status: Option<Status>,
    /// Why the task ends without a result. The status `canceled` needs it.
    because: Option<String>,
    priority: Option<Priority>,
    reason: Option<String>,
    /// The name or the ID of one that is there.
    milestone: Option<String>,
    /// The number of the task that this one is a part of.
    parent: Option<String>,
    /// The name or the ID, or `none`.
    project: Option<String>,
    label: Vec<String>,
    unlabel: Vec<String>,
    /// The numbers of other tasks, as the next ones.
    blocks: Vec<String>,
    blocked_by: Vec<String>,
    related: Vec<String>,
    unlink: Vec<String>,
    description: Option<String>,
    state: Option<String>,
    findings: Option<String>,
    deviations: Option<String>,
    verification: Option<String>,
    /// The version of the texts that the agent read. A text that is there changes only with it.
    version: Option<i64>,
    /// The texts go to the end of those that are there.
    append: bool,
}

/// A field that is another one now. A link has only one of the two values, and a text of the task is not here.
#[derive(Debug, Serialize)]
pub struct Changed {
    pub field: &'static str,
    pub from: Option<String>,
    pub to: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Edited<T = Full> {
    #[serde(flatten)]
    pub task: T,
    pub changes: Vec<Changed>,
}

#[derive(Debug, Serialize)]
pub struct EditedAll {
    pub changed: Vec<Edited<Brief>>,
    /// The numbers of the tasks that were like this already.
    pub same: Vec<String>,
}

/// How an agent ends its task.
#[derive(Debug, Deserialize)]
#[serde(tag = "as", rename_all = "snake_case")]
pub enum End {
    Done {
        /// Replaces the one of the task.
        verification: Option<String>,
    },
    Canceled {
        reason: String,
    },
}

impl Edit {
    fn texts(&self) -> impl Iterator<Item = (&'static str, &String)> {
        let texts = [
            ("description", &self.description),
            ("state", &self.state),
            ("findings", &self.findings),
            ("deviations", &self.deviations),
            ("verification", &self.verification),
        ];
        texts.into_iter().filter_map(|(name, text)| Some((name, text.as_ref()?)))
    }
}

impl Tasks {
    pub fn add(&self, reader: &Reader, edit: &Edit) -> Result<Full> {
        let title = edit.title.as_deref().map(str::trim).filter(|title| !title.is_empty());
        let title = title.ok_or_else(|| Refused::wrong("The title is empty"))?;
        if edit.status.is_some_and(|status| !matches!(status, Status::Backlog | Status::Next)) {
            return Err(Refused::wrong("A new task is next or backlog. With `--take` you begin to work on it at once"));
        }
        let project = reader.project(edit.project.as_deref())?;
        let name = reader.view.projects().find(|(id, _)| *id == project).map_or("", |(_, name)| name);
        let number = self.work.change(&TASKS, |change| {
            let number = numbers::next(change, &project, name)?;
            let new = change.add();
            let add =
                "INSERT INTO tasks (id, version, number, project, title, status, priority, texts, created, changed)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?2, ?8, ?8)";
            let (status, priority) = (text_of(Status::Next), text_of(Priority::default()));
            change.execute(add, params![new.id, new.version, number, project, title, status, priority, now()])?;
            log(change, &new.id, &reader.author(change, &new.id)?, "Made the task")?;
            apply(change, reader, &head(change, reader, &number)?, edit)?;
            Ok(number)
        })?;
        self.show(reader, &number)
    }

    pub fn edit(&self, reader: &Reader, number: &str, edit: &Edit) -> Result<Edited> {
        let changes = self.work.change(&TASKS, |change| {
            let task = head(change, reader, number)?;
            edit_one(change, reader, &task, edit)
        })?;
        Ok(Edited { task: self.show(reader, number)?, changes })
    }

    /// Gives several tasks the same place, priority, labels or links. All of them change, or none.
    pub fn edit_all(&self, reader: &Reader, numbers: &[String], edit: &Edit) -> Result<EditedAll> {
        if edit.title.is_some() || edit.texts().next().is_some() {
            return Err(Refused::wrong("A title and the texts belong to one task. Name only one"));
        }
        self.work.change(&TASKS, |change| {
            let mut tasks: Vec<Head> = Vec::new();
            for number in numbers {
                let task = head(change, reader, number)?;
                if !tasks.iter().any(|other| other.id == task.id) {
                    tasks.push(task);
                }
            }
            let (mut changed, mut same) = (Vec::new(), Vec::new());
            for task in tasks {
                let changes = edit_one(change, reader, &task, edit)?;
                if changes.is_empty() { same.push(task.number) } else { changed.push((task.id, changes)) }
            }
            let brief = |(id, changes): (String, _)| Ok(Edited { task: full(change, reader, &id)?.brief, changes });
            Ok(EditedAll { changed: changed.into_iter().map(brief).collect::<Result<_>>()?, same })
        })
    }

    /// Writes a line into the log.
    pub fn note(&self, reader: &Reader, number: &str, text: &str) -> Result<Full> {
        let text = Some(text.trim()).filter(|text| !text.is_empty());
        let text = text.ok_or_else(|| Refused::wrong("The text is empty"))?;
        self.work.change(&TASKS, |change| {
            let task = head(change, reader, number)?;
            log(change, &task.id, &reader.author(change, &task.id)?, text)?;
            touch(change, "tasks", &task.id)
        })?;
        self.show(reader, number)
    }

    /// The agent ends the task that it works on.
    pub fn end(&self, reader: &Reader, end: &End) -> Result<Full> {
        self.work.change(&TASKS, |change| {
            let (id, number) = own_task(change, reader)?;
            match end {
                End::Done { verification } => {
                    if let Some(text) = verification {
                        change.execute("UPDATE tasks SET verification = ? WHERE id = ?", [text.trim(), &id])?;
                        renew_texts(change, &id)?;
                    }
                    finish(change, reader, &id, &number, "circus work done")?;
                }
                End::Canceled { reason } => cancel(change, reader, &id, &number, reason)?,
            }
            touch(change, "tasks", &id)?;
            full(change, reader, &id)
        })
    }
}

/// `way` is the command that takes the missing Verification.
fn finish(change: &Change, reader: &Reader, id: &str, number: &str, way: &str) -> Result<()> {
    let find = "SELECT trim(verification) = '' FROM tasks WHERE id = ?";
    if change.query_row(find, [id], |row| row.get(0))? {
        let way = format!("Write how you checked the work: `{way} --verification TEXT`");
        return Err(Refused::wrong(format!("The Verification of {number} is empty. {way}")));
    }
    close(change, reader, id, Status::Done, "Finished the task")
}

fn cancel(change: &Change, reader: &Reader, id: &str, number: &str, reason: &str) -> Result<()> {
    let reason = reason.trim();
    if reason.is_empty() {
        let way = format!("`circus tasks cancel {number} --reason TEXT`");
        return Err(Refused::wrong(format!("Tell why {number} ends without a result: {way}")));
    }
    close(change, reader, id, Status::Canceled, &format!("Canceled the task: {reason}"))
}

fn close(change: &Change, reader: &Reader, id: &str, status: Status, what: &str) -> Result<()> {
    let close = "UPDATE tasks SET status = ?, chat = NULL, ended = ?, ended_by = ? WHERE id = ?";
    let author = reader.author(change, id)?;
    change.execute(close, [&text_of(status), &now(), &author, id])?;
    end_period(change, id)?;
    log(change, id, &author, what)
}

/// Also writes a line into the log of the task.
fn edit_one(change: &mut Change, reader: &Reader, task: &Head, edit: &Edit) -> Result<Vec<Changed>> {
    let changes = apply(change, reader, task, edit)?;
    if let Some(line) = describe(&changes) {
        log(change, &task.id, &reader.author(change, &task.id)?, &line)?;
    }
    Ok(changes)
}

/// For everyone who sees the task, so it names no other end of a link and no former project.
fn describe(changes: &[Changed]) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for Changed { field, to, .. } in changes {
        let part = match *field {
            // The end of a task has a line of its own, with the reason.
            "status" if [Status::Done, Status::Canceled].map(text_of).iter().any(|end| to.as_ref() == Some(end)) => {
                continue;
            }
            "status" | "priority" | "project" | "milestone" | "parent" => {
                format!("{field} to {}", to.as_deref().unwrap_or(NONE))
            }
            "title" | "reason" => (*field).to_owned(),
            "label" => "labels".to_owned(),
            _ => "links".to_owned(),
        };
        if !parts.contains(&part) {
            parts.push(part);
        }
    }
    (!parts.is_empty()).then(|| format!("Changed {}", parts.join(", ")))
}

/// Leaves a task without a new version if nothing changes.
fn apply(change: &mut Change, reader: &Reader, task: &Head, edit: &Edit) -> Result<Vec<Changed>> {
    let id = &task.id;
    let mut changes = Vec::new();
    if let Some(title) = &edit.title {
        if title.trim().is_empty() {
            return Err(Refused::wrong("The title is empty"));
        }
        changes.extend(set(change, id, "title", title.trim())?);
    }
    if let Some(priority) = edit.priority {
        changes.extend(set(change, id, "priority", &text_of(priority))?);
    }
    if let Some(reason) = &edit.reason {
        changes.extend(set(change, id, "reason", reason.trim())?);
    }
    changes.extend(change_project(change, reader, id, edit)?);
    changes.extend(change_milestone(change, reader, id, edit)?);
    changes.extend(change_parent(change, reader, task, edit)?);
    // The end of a task needs its Verification, which can come with the same edit.
    change_texts(change, task, edit)?;
    changes.extend(change_status(change, reader, task, edit)?);
    changes.extend(change_labels(change, id, edit)?);
    changes.extend(change_links(change, reader, task, edit)?);
    if !changes.is_empty() || edit.texts().next().is_some() {
        touch(change, "tasks", id)?;
    }
    Ok(changes)
}

/// Nothing if the field has this value already.
fn set(change: &Change, id: &str, field: &'static str, value: &str) -> Result<Option<Changed>> {
    let find = format!("SELECT {field} FROM tasks WHERE id = ?");
    let old: String = change.query_row(&find, [id], |row| row.get(0))?;
    if old == value {
        return Ok(None);
    }
    change.execute(&format!("UPDATE tasks SET {field} = ? WHERE id = ?"), [value, id])?;
    let some = |text: &str| Some(text.to_owned()).filter(|text| !text.is_empty());
    Ok(Some(Changed { field, from: some(&old), to: some(value) }))
}

fn change_project(change: &Change, reader: &Reader, id: &str, edit: &Edit) -> Result<Option<Changed>> {
    let Some(name) = &edit.project else { return Ok(None) };
    let changed = set(change, id, "project", &reader.project(Some(name))?)?;
    let name = |id: String| {
        let is_seen = reader.can_see(&id);
        reader.view.name_of_project(&id).filter(|_| is_seen).map(ToOwned::to_owned)
    };
    Ok(changed.map(|Changed { field, from, to }| Changed { field, from: from.and_then(name), to: to.and_then(name) }))
}

/// A task that moves away from the project of its milestone loses it.
fn change_milestone(change: &Change, reader: &Reader, id: &str, edit: &Edit) -> Result<Option<Changed>> {
    let find = "SELECT project, milestone FROM tasks WHERE id = ?";
    let (project, own): (String, String) = change.query_row(find, [id], |row| Ok((row.get(0)?, row.get(1)?)))?;
    let wanted = match &edit.milestone {
        Some(wanted) => wanted.trim(),
        None if edit.project.is_some() => own.as_str(),
        None => return Ok(None),
    };
    if wanted.is_empty() || wanted == NONE {
        return set(change, id, "milestone", "");
    }
    let there = milestones(change)?;
    match find_milestone(&there, reader, &project, wanted) {
        Some(milestone) => set(change, id, "milestone", &milestone.name),
        None if edit.milestone.is_none() => set(change, id, "milestone", ""),
        None => {
            let around = reader.way_out(&project);
            Err(no_milestone(wanted, there.iter().filter(|one| around.contains(&one.project.as_str()))))
        }
    }
}

fn change_parent(change: &mut Change, reader: &Reader, task: &Head, edit: &Edit) -> Result<Option<Changed>> {
    let Some(wanted) = edit.parent.as_deref().map(str::trim) else { return Ok(None) };
    let find = "SELECT parents.id, parents.number, parents.project
        FROM tasks JOIN tasks AS parents ON parents.id = tasks.parent WHERE tasks.id = ?";
    let read = |row: &rusqlite::Row| Ok((row.get(0)?, row.get(1)?, row.get(2)?));
    let old: Option<(String, String, String)> = change.query_row(find, [&task.id], read).optional()?;
    let new = if wanted.is_empty() || wanted == NONE { None } else { Some(head(change, reader, wanted)?) };
    if old.as_ref().map(|(id, ..)| id) == new.as_ref().map(|parent| &parent.id) {
        return Ok(None);
    }
    if let Some(parent) = &new {
        if is_above(change, &task.id, &parent.id)? {
            let message = format!("{} is {} itself or a part of it", parent.number, task.number);
            return Err(Refused::wrong(format!("{message}, so it cannot be its parent")));
        }
        let project_of = |id| change.query_row("SELECT project FROM tasks WHERE id = ?", [id], |row| row.get(0));
        let (own, around): (String, String) = (project_of(&task.id)?, project_of(&parent.id)?);
        if reader.is_open(&own) && !reader.is_open(&around) {
            let message = format!("{} is in a private project, and everyone can see {}", parent.number, task.number);
            return Err(Refused::wrong(format!("{message}. So it cannot be its parent")));
        }
    }
    let id = new.as_ref().map(|parent| &parent.id);
    change.execute("UPDATE tasks SET parent = ? WHERE id = ?", params![id, task.id])?;
    let from = old.map(|(id, number, project)| {
        // It has a part less now.
        change.tell_again([id]);
        reader.can_see(&project).then_some(number)
    });
    Ok(Some(Changed { field: "parent", from: from.flatten(), to: new.map(|parent| parent.number) }))
}

/// From each status to each other one. Only the work of another chat stays as it is, because its agent would go on with a
/// task that is over.
fn change_status(change: &Change, reader: &Reader, task: &Head, edit: &Edit) -> Result<Option<Changed>> {
    let Some(status) = edit.status.filter(|status| *status != task.status) else { return Ok(None) };
    let Head { id, number, .. } = task;
    if let Some(holder) = &task.chat {
        let chat = chat_of_record(change, holder)?;
        if reader.chat() != Some(&chat) {
            let message = format!("“{}” works on {number}", reader.name_of(&chat));
            return Err(Refused::wrong(format!(
                "{message}. Its agent ends it or lets it go with `circus tasks leave`"
            )));
        }
    }
    match status {
        Status::Working => return Err(Refused::wrong(format!("Take it with `circus work --task {number}`"))),
        Status::Done => finish(change, reader, id, number, &format!("circus tasks edit {number} --status done"))?,
        Status::Canceled => cancel(change, reader, id, number, edit.because.as_deref().unwrap_or_default())?,
        Status::Backlog | Status::Next => {
            let open = "UPDATE tasks SET status = ?, chat = NULL, ended = NULL, ended_by = NULL WHERE id = ?";
            change.execute(open, [&text_of(status), id])?;
            end_period(change, id)?;
        }
    }
    Ok(Some(Changed { field: "status", from: Some(text_of(task.status)), to: Some(text_of(status)) }))
}

fn change_labels(change: &Change, id: &str, edit: &Edit) -> Result<Vec<Changed>> {
    let labels: String = change.query_row("SELECT labels FROM tasks WHERE id = ?", [id], |row| row.get(0))?;
    let mut labels: Vec<String> = serde_json::from_str(&labels)?;
    let is_gone = |label: &mut String| edit.unlabel.iter().any(|gone| is_same_name(gone.trim(), label));
    let gone = labels.extract_if(.., is_gone).map(|label| Changed { field: "label", from: Some(label), to: None });
    let mut changes: Vec<_> = gone.collect();
    for label in edit.label.iter().map(|label| label.trim()).filter(|label| !label.is_empty()) {
        if !labels.iter().any(|known| is_same_name(known, label)) {
            labels.push(label.to_owned());
            changes.push(Changed { field: "label", from: None, to: Some(label.to_owned()) });
        }
    }
    if !changes.is_empty() {
        change.execute("UPDATE tasks SET labels = ? WHERE id = ?", [&serde_json::to_string(&labels)?, id])?;
    }
    Ok(changes)
}

/// A link stands once, and both tasks show it.
fn change_links(change: &mut Change, reader: &Reader, task: &Head, edit: &Edit) -> Result<Vec<Changed>> {
    let mut changes = Vec::new();
    let wanted = [
        ("link", &edit.unlink, None),
        (BLOCKS, &edit.blocks, Some((BLOCKS, true))),
        ("blocked_by", &edit.blocked_by, Some((BLOCKS, false))),
        (RELATED, &edit.related, Some((RELATED, true))),
    ];
    for (field, numbers, link) in wanted {
        for number in numbers {
            let Head { id: other, number, .. } = head(change, reader, number)?;
            if other == task.id {
                return Err(Refused::wrong("A task has no link to itself"));
            }
            let count = match link {
                Some((kind, is_first)) => {
                    let (from, to) = if is_first { (&task.id, &other) } else { (&other, &task.id) };
                    let find = "SELECT EXISTS (SELECT 1 FROM task_links WHERE kind = ?1 AND task = ?3 AND other = ?2)";
                    let is_turned: bool = change.query_row(find, [kind, from, to], |row| row.get(0))?;
                    if is_turned && kind == BLOCKS {
                        let message = format!("{} and {number} would wait for each other", task.number);
                        return Err(Refused::wrong(format!("{message}. Take the other link away with --unlink")));
                    }
                    if is_turned {
                        0
                    } else {
                        let add = "INSERT OR IGNORE INTO task_links (task, kind, other) VALUES (?, ?, ?)";
                        change.execute(add, [from, kind, to])?
                    }
                }
                None => {
                    let remove =
                        "DELETE FROM task_links WHERE (task = ?1 AND other = ?2) OR (task = ?2 AND other = ?1)";
                    change.execute(remove, [&task.id, &other])?
                }
            };
            if count > 0 {
                touch(change, "tasks", &other)?;
                let (from, to) = if link.is_some() { (None, Some(number)) } else { (Some(number), None) };
                changes.push(Changed { field, from, to });
            }
        }
    }
    Ok(changes)
}

/// Two agents can write the same text. The second one must read what the first one wrote.
fn change_texts(change: &Change, task: &Head, edit: &Edit) -> Result<()> {
    if edit.texts().next().is_none() {
        return Ok(());
    }
    let again = format!("Read it with `circus tasks show {}`, and give the `version` from there", task.number);
    if edit.version.is_some_and(|version| version != task.texts) {
        let message = format!("The texts of {} changed after you read them. {again} with your new text", task.number);
        return Err(Refused { why: Why::Stale, message }.into());
    }
    let is_open = !matches!(edit.status.unwrap_or(task.status), Status::Done | Status::Canceled);
    if let Some(step) = edit.state.as_deref().filter(|_| is_open).and_then(first_step) {
        let rule = "State holds only facts, and the steps are in `circus todo`, where the user sees them";
        let way = "Add them to your task with `circus todo add \"STEP\" \"STEP\"`, and mark the finished ones with `circus todo done N`";
        let list = "Then write State without them. A list of things to clean up starts with `- ` and has no box";
        return Err(Refused::wrong(format!("State has a step: “{step}”. {rule}. {way}. {list}")));
    }
    for (name, text) in edit.texts() {
        let text = text.trim();
        let old: String =
            change.query_row(&format!("SELECT {name} FROM tasks WHERE id = ?"), [&task.id], |row| row.get(0))?;
        let new = match (old.as_str(), edit.append) {
            ("", _) => text.to_owned(),
            (old, true) => format!("{old}\n{text}"),
            (_, false) if edit.version.is_some() => text.to_owned(),
            (_, false) => {
                let message = format!("{} has a text in {name} already", task.number);
                return Err(Refused::wrong(format!("{message}. {again} as --version, or add to it with --append")));
            }
        };
        change.execute(&format!("UPDATE tasks SET {name} = ? WHERE id = ?"), [&new, &task.id])?;
    }
    renew_texts(change, &task.id)
}

/// The first line with a box to tick, such as `- [ ] Build`.
fn first_step(text: &str) -> Option<&str> {
    let is_step = |line: &&str| {
        let line = line.trim_start_matches(|sign: char| sign.is_ascii_digit() || "-*+.) \t".contains(sign));
        ["[ ]", "[x]", "[X]"].iter().any(|sign| {
            line.strip_prefix(sign).is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
        })
    };
    text.lines().map(str::trim).find(is_step)
}

pub(super) fn renew_texts(change: &Change, id: &str) -> Result<()> {
    let renew = "UPDATE tasks SET texts = max(texts + 1, CAST(unixepoch('subsec') * 1000000 AS INTEGER)) WHERE id = ?";
    change.execute(renew, [id])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_line_with_a_box_to_tick_is_a_step() {
        for step in ["[ ] Build", "[x] Build", "- [ ] Build", "  * [X] Build", "2. [x] Build", "[ ]"] {
            assert_eq!(first_step(&format!("Current: tests\n{step}\nMore")), Some(step.trim()));
        }
        for fact in [
            "- /tmp/build on the server",
            "[x](https://example.com) is the page",
            "The list has [ ] in it",
            "[docs] Build",
        ] {
            assert_eq!(first_step(fact), None, "{fact}");
        }
    }
}
