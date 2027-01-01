//! The steps of the work. They belong to the task of the chat, or to the chat while it has none.

use anyhow::Result;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Reader, Refused, TASKS, Tasks, log, record_of, text_of, touch, word};
use crate::{list::Chat, work::Change};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    Next,
    /// The agent works on it. Only one step at a time is this.
    Now,
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Step {
    /// Its place, from 1.
    pub number: usize,
    pub text: String,
    pub state: StepState,
}

/// The numbers are those that the agent saw the last time.
#[derive(Debug, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum StepsChange {
    Add {
        texts: Vec<String>,
        /// They stand after this step. Without it they go to the end.
        after: Option<usize>,
    },
    Start {
        step: usize,
    },
    Done {
        steps: Vec<usize>,
    },
    /// Takes the mark away.
    Undone {
        steps: Vec<usize>,
    },
    DoneAll,
    Edit {
        step: usize,
        text: String,
    },
    Remove {
        steps: Vec<usize>,
    },
    /// Removes the finished ones.
    Clear,
}

struct Stored {
    id: String,
    text: String,
    state: StepState,
}

impl Stored {
    fn is_done(&self) -> bool {
        self.state == StepState::Done
    }
}

pub fn list(database: &Connection, owner: &str) -> Result<Vec<Step>> {
    let steps = stored(database, owner)?.into_iter().zip(1..);
    Ok(steps.map(|(Stored { text, state, .. }, number)| Step { number, text, state }).collect())
}

fn stored(database: &Connection, owner: &str) -> Result<Vec<Stored>> {
    let find = "SELECT id, text, state FROM task_steps WHERE owner = ? ORDER BY position";
    let mut find = database.prepare_cached(find)?;
    let steps =
        find.query_map([owner], |row| Ok(Stored { id: row.get(0)?, text: row.get(1)?, state: word(row, 2)? }))?;
    Ok(steps.collect::<rusqlite::Result<_>>()?)
}

/// The steps go to the end of those of the new owner. The step that the agent works on now is one of its own.
pub fn hand_over(change: &Connection, from: &str, to: &str) -> Result<()> {
    let stop_other = "UPDATE task_steps SET state = ?3 WHERE owner = ?2 AND state = ?4
        AND EXISTS (SELECT 1 FROM task_steps WHERE owner = ?1 AND state = ?4)";
    change.execute(stop_other, [from, to, &text_of(StepState::Next), &text_of(StepState::Now)])?;
    let move_all = "UPDATE task_steps SET owner = ?2,
            position = position + (SELECT COALESCE(max(position), 0) FROM task_steps WHERE owner = ?2)
        WHERE owner = ?1";
    change.execute(move_all, [from, to])?;
    Ok(())
}

impl Tasks {
    pub fn steps(&self, reader: &Reader) -> Result<Vec<Step>> {
        let chat = need_chat(reader)?;
        self.work.read(|database| match owner_of(database, chat)? {
            Some((owner, _)) => list(database, &owner),
            None => Ok(Vec::new()),
        })
    }

    pub fn change_steps(&self, reader: &Reader, wanted: StepsChange) -> Result<Vec<Step>> {
        let chat = need_chat(reader)?;
        self.work.change(&TASKS, |change| {
            self.need_record(change, chat)?;
            let (owner, table) = owner_of(change, chat)?.expect("the chat has a record");
            let before = stored(change, &owner)?;
            // New work begins. Agents forget to clear the steps of the earlier one.
            let begins = matches!(wanted, StepsChange::Add { .. }) && before.iter().all(Stored::is_done);
            let clears = begins || matches!(wanted, StepsChange::Clear);
            let (gone, steps): (Vec<_>, Vec<_>) =
                apply(before, wanted)?.into_iter().partition(|step| clears && step.is_done());
            save(change, &owner, &steps)?;
            if table == "tasks" && !gone.is_empty() {
                let texts: Vec<_> = gone.iter().map(|step| step.text.replace('\n', " ")).collect();
                let line = format!("Cleared finished steps: {}", texts.join("; "));
                log(change, &owner, &reader.author(change, &owner)?, &line)?;
            }
            touch(change, table, &owner)?;
            list(change, &owner)
        })
    }
}

fn need_chat(reader: &Reader) -> Result<&Chat> {
    reader.chat().ok_or_else(|| Refused::wrong("You are not in a chat of Circus, so you have no steps"))
}

/// The ID of the owner and its table.
fn owner_of(database: &Connection, chat: &Chat) -> Result<Option<(String, &'static str)>> {
    let Some((record, number)) = record_of(database, chat)? else { return Ok(None) };
    Ok(Some(match number {
        Some(number) => {
            let find = "SELECT id FROM tasks WHERE number = ?";
            (database.query_row(find, [number], |row| row.get(0))?, "tasks")
        }
        None => (record, "task_chats"),
    }))
}

fn apply(mut steps: Vec<Stored>, wanted: StepsChange) -> Result<Vec<Stored>> {
    let count = steps.len();
    let place = |number: usize| match number {
        1.. if number <= count => Ok(number - 1),
        _ => Err(Refused::wrong(format!("There is no step {number}. `circus todo` shows all {count}"))),
    };
    let places = |numbers: Vec<usize>| numbers.into_iter().map(place).collect::<Result<Vec<_>>>();
    let filled = |text: String| match text.trim() {
        "" => Err(Refused::wrong("The text of a step is empty")),
        text => Ok(text.to_owned()),
    };
    match wanted {
        StepsChange::Add { texts, after } => {
            let at =
                after.map_or(Ok(count), |number| if number == 0 { Ok(0) } else { place(number).map(|at| at + 1) })?;
            let new = |text| Ok(Stored { id: Uuid::now_v7().to_string(), text: filled(text)?, state: StepState::Next });
            let new = texts.into_iter().map(new).collect::<Result<Vec<_>>>()?;
            steps.splice(at..at, new);
        }
        StepsChange::Start { step } => {
            let at = place(step)?;
            for step in steps.iter_mut().filter(|step| step.state == StepState::Now) {
                step.state = StepState::Next;
            }
            steps[at].state = StepState::Now;
        }
        StepsChange::Done { steps: done } => {
            places(done)?.into_iter().for_each(|at| steps[at].state = StepState::Done);
        }
        StepsChange::Undone { steps: open } => {
            places(open)?.into_iter().for_each(|at| steps[at].state = StepState::Next);
        }
        // The caller takes them out, as for new work.
        StepsChange::Clear => {}
        StepsChange::DoneAll => steps.iter_mut().for_each(|step| step.state = StepState::Done),
        StepsChange::Edit { step, text } => steps[place(step)?].text = filled(text)?,
        StepsChange::Remove { steps: gone } => {
            let gone = places(gone)?;
            steps = steps.into_iter().enumerate().filter(|(at, _)| !gone.contains(at)).map(|(_, step)| step).collect();
        }
    }
    Ok(steps)
}

fn save(change: &Change, owner: &str, steps: &[Stored]) -> Result<()> {
    change.execute("DELETE FROM task_steps WHERE owner = ?", [owner])?;
    let mut add =
        change.prepare_cached("INSERT INTO task_steps (id, owner, position, text, state) VALUES (?, ?, ?, ?, ?)")?;
    for (position, Stored { id, text, state }) in (1_i64..).zip(steps) {
        add.execute(params![id, owner, position, text, text_of(state)])?;
    }
    Ok(())
}
