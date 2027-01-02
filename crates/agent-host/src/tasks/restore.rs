//! The texts and the log that tasks had in an earlier tool. They come from a file, also more than once, and nothing that
//! is here already changes.

use anyhow::Result;
use jiff::Timestamp;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use uuid::{NoContext, Uuid};

use super::{
    Reader, Refused, TASKS, Tasks, Why,
    change::renew_texts,
    head,
    spent::{self, EarlierPeriod},
    touch,
};
use crate::work::Change;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Earlier {
    tasks: Vec<EarlierTask>,
    /// A line of the log with one of these texts goes away: a copy of the same texts that came with an import.
    #[serde(default)]
    copies: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EarlierTask {
    number: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    findings: String,
    #[serde(default)]
    deviations: String,
    #[serde(default)]
    verification: String,
    #[serde(default)]
    log: Vec<EarlierLine>,
    /// When chats worked on it, and what they used.
    #[serde(default)]
    periods: Vec<EarlierPeriod>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EarlierLine {
    time: Timestamp,
    author: String,
    text: String,
}

#[derive(Debug, Default, Serialize)]
pub struct Restored {
    pub texts: usize,
    pub lines: usize,
    /// How many tasks got their periods. One that has some already keeps them.
    pub periods: usize,
    /// How many lines went away.
    pub copies: usize,
    /// The task and the name of each text that is another one here. It stays.
    pub different: Vec<(String, String)>,
    /// The caller does not see a task with such a number.
    pub missing: Vec<String>,
}

impl Tasks {
    pub fn restore(&self, reader: &Reader, earlier: &Earlier) -> Result<Restored> {
        if earlier.copies.iter().any(|copy| copy.trim().is_empty()) {
            return Err(Refused::wrong("A text in `copies` is empty, so it is in each line"));
        }
        self.work.change(&TASKS, |change| {
            let mut restored = Restored::default();
            for task in &earlier.tasks {
                let id = match head(change, reader, &task.number) {
                    Ok(head) => head.id,
                    Err(error) if error.downcast_ref::<Refused>().is_some_and(|why| why.why == Why::Missing) => {
                        restored.missing.push(task.number.clone());
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                restore_task(change, &id, task, &earlier.copies, &mut restored)?;
            }
            Ok(restored)
        })
    }
}

fn restore_task(
    change: &mut Change,
    id: &str,
    task: &EarlierTask,
    copies: &[String],
    restored: &mut Restored,
) -> Result<()> {
    let (mut texts, mut lines, mut gone) = (0, 0, 0);
    let wanted = [
        ("state", &task.state),
        ("findings", &task.findings),
        ("deviations", &task.deviations),
        ("verification", &task.verification),
    ];
    for (name, text) in wanted {
        let text = text.trim();
        let find = format!("SELECT {name} FROM tasks WHERE id = ?");
        let here: String = change.query_row(&find, [id], |row| row.get(0))?;
        if here.is_empty() && !text.is_empty() {
            change.execute(&format!("UPDATE tasks SET {name} = ? WHERE id = ?"), [text, id])?;
            texts += 1;
        } else if !text.is_empty() && here != text {
            restored.different.push((task.number.clone(), name.to_owned()));
        }
    }
    for copy in copies {
        gone += change.execute("DELETE FROM task_log WHERE task = ? AND instr(text, ?) > 0", [id, copy])?;
    }
    for line in &task.log {
        let (time, text) = (format!("{:.3}", line.time), line.text.trim());
        let find = "SELECT EXISTS (SELECT 1 FROM task_log WHERE task = ? AND time = ? AND text = ?)";
        if text.is_empty() || change.query_row(find, [id, &time, text], |row| row.get(0))? {
            continue;
        }
        let add = "INSERT INTO task_log (id, task, time, author, text) VALUES (?, ?, ?, ?, ?)";
        change.execute(add, [&id_from(line.time), id, &time, &line.author, text])?;
        lines += 1;
    }
    if texts > 0 {
        renew_texts(change, id)?;
    }
    if texts + lines + gone > 0 {
        // The earlier tool gave Linear these texts.
        touch_in_step(change, id)?;
    }
    restored.periods += usize::from(spent::restore_periods(change, id, &task.periods)?);
    restored.texts += texts;
    restored.lines += lines;
    restored.copies += gone;
    Ok(())
}

/// Gives a task what Linear has already. So nobody worked on it now, and the copy has nothing to send if it had nothing before.
pub(super) fn touch_in_step(change: &mut Change, id: &str) -> Result<()> {
    let find =
        "SELECT changed, EXISTS (SELECT 1 FROM task_linear WHERE task_linear.id = tasks.id AND sent = tasks.version)
        FROM tasks WHERE id = ?";
    let (changed, is_in_step): (String, bool) = change.query_row(find, [id], |row| Ok((row.get(0)?, row.get(1)?)))?;
    touch(change, "tasks", id)?;
    change.execute("UPDATE tasks SET changed = ? WHERE id = ?", [&changed, id])?;
    if is_in_step {
        let keep = "UPDATE task_linear SET sent = (SELECT version FROM tasks WHERE tasks.id = ?1) WHERE id = ?1";
        change.execute(keep, params![id])?;
    }
    Ok(())
}

/// The log is in the order of its IDs, so an earlier line comes before the later ones.
pub(super) fn id_from(time: Timestamp) -> String {
    let seconds = u64::try_from(time.as_second()).unwrap_or_default();
    let part = u32::try_from(time.subsec_nanosecond()).unwrap_or_default();
    Uuid::new_v7(uuid::Timestamp::from_unix(NoContext, seconds, part)).to_string()
}
