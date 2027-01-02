//! Which chat works on a task. The task becomes free when its chat is closed or its agent is lost. The chat gets the
//! task back if it comes again and nobody took the task meanwhile.

use std::sync::Arc;

use anyhow::Result;
use rusqlite::{OptionalExtension, Row};
use tokio::sync::broadcast::error::RecvError;

use super::{
    Full, Reader, Refused, Status, TASKS, Tasks, Why, chat_of_record, head, log,
    read::full,
    record_of,
    spent::{end_period, move_period},
    steps, text_of, touch,
};
use crate::{
    keeper::Life,
    list::{Chat, Known, Standing},
    waiting::waiting,
    work::Change,
};

/// Speaks in the log for the host.
const CIRCUS: &str = "Circus";
const CLOSED: &str = "closed";
const DEAD: &str = "dead";
/// Another chat took the task meanwhile, so it does not come back by itself, also when it is free again.
const TAKEN: &str = "taken";
const HELPER: &str = "You have no task of your own. The one of the agent that you work for stays with that agent: \
    tell it what you found. For a task that is only yours, use `circus work --task NUMBER`";

/// A chat that has a task, had one or has steps of its own.
struct Record {
    id: String,
    known: Known,
    /// The task that it has.
    task: Option<String>,
    lost: Option<Lost>,
}

struct Lost {
    task: String,
    because: String,
}

impl Record {
    fn read(row: &Row) -> rusqlite::Result<Self> {
        let lost: Option<String> = row.get(5)?;
        let because: Option<String> = row.get(6)?;
        Ok(Self {
            id: row.get(0)?,
            known: Known { chat: Chat { agent: row.get(1)?, session: row.get(2)? }, row: row.get(3)? },
            task: row.get(4)?,
            lost: lost.map(|task| Lost { task, because: because.unwrap_or_default() }),
        })
    }
}

impl Tasks {
    /// Frees and gives back the tasks until the host ends.
    pub async fn follow(self: Arc<Self>) {
        let mut lives = self.keepers.as_ref().map(|keepers| keepers.lives());
        let mut changes = self.list.follow();
        self.clone().quietly(Self::forget_work).await;
        loop {
            // The list can change while no host runs, so this comes first.
            self.clone().quietly(Self::settle).await;
            let life = async {
                match &mut lives {
                    Some(lives) => lives.recv().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                change = changes.changed() => if change.is_err() { return },
                life = life => match life {
                    Ok(Life::Lost(session)) => self.clone().quietly(move |tasks| tasks.lose(&session)).await,
                    Ok(Life::Back(session)) => self.clone().quietly(move |tasks| tasks.welcome(&session)).await,
                    Err(RecvError::Lagged(missed)) => println!("The tasks missed {missed} news about agents"),
                    Err(RecvError::Closed) => return,
                },
            }
        }
    }

    /// A task that stays with its chat must not stop the host.
    async fn quietly(self: Arc<Self>, work: impl FnOnce(&Self) -> Result<()> + Send + 'static) {
        waiting(move || {
            if let Err(error) = work(&self) {
                println!("The tasks do not follow their chats: {error:#}");
            }
        })
        .await;
    }

    /// Brings the tasks in line with the list of chats.
    pub(super) fn settle(&self) -> Result<()> {
        self.adopt_milestones()?;
        let records = self.records("")?;
        let known: Vec<_> = records.iter().map(|record| record.known.clone()).collect();
        for (record, standing) in records.into_iter().zip(self.list.standing(&known)?) {
            match (standing, &record.lost) {
                (Standing::Closed, _) if record.task.is_some() => self.free(&record, CLOSED)?,
                (Standing::Moved(chat), _) => self.move_to(&record, &chat)?,
                (Standing::Open { .. }, Some(lost)) if lost.because == CLOSED => self.give_back(&record, &lost.task)?,
                (Standing::Open { row }, _) if record.known.row.as_ref() != Some(&row) => {
                    self.work.change(&TASKS, |change| {
                        change.execute("UPDATE task_chats SET row = ? WHERE id = ?", [&row, &record.id])?;
                        Ok(())
                    })?
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn lose(&self, session: &str) -> Result<()> {
        self.records(session)?
            .iter()
            .filter(|record| record.task.is_some())
            .try_for_each(|record| self.free(record, DEAD))
    }

    /// A chat in the archive can open too, when the user only looks at it.
    fn welcome(&self, session: &str) -> Result<()> {
        for record in self.records(session)? {
            let Some(Lost { task, .. }) = record.lost.as_ref().filter(|lost| lost.because != TAKEN) else { continue };
            let standing = self.list.standing(std::slice::from_ref(&record.known))?;
            if standing != [Standing::Closed] {
                self.give_back(&record, task)?;
            }
        }
        Ok(())
    }

    /// Of one session, or of all.
    fn records(&self, session: &str) -> Result<Vec<Record>> {
        self.work.read(|database| {
            let mut find = database.prepare_cached(
                "SELECT chats.id, agent, session, row, tasks.id, lost, lost_because
                    FROM task_chats AS chats LEFT JOIN tasks ON tasks.chat = chats.id
                    WHERE (?1 = '' OR session = ?1) AND (
                        tasks.id IS NOT NULL OR lost IS NOT NULL
                        OR EXISTS (SELECT 1 FROM task_steps WHERE owner = chats.id)
                    )",
            )?;
            let records = find.query_map([session], Record::read)?;
            Ok(records.collect::<rusqlite::Result<_>>()?)
        })
    }

    fn free(&self, record: &Record, because: &str) -> Result<()> {
        let Some(task) = &record.task else { return Ok(()) };
        let user = self.user()?;
        let why = if because == DEAD { "Its agent stopped working" } else { "Its chat was closed" };
        self.work.change(&TASKS, |change| {
            // The agent can have left it in this moment.
            let free = "UPDATE tasks SET chat = NULL, status = ? WHERE id = ? AND chat = ?";
            if change.execute(free, [&text_of(Status::Next), task, &record.id])? == 0 {
                return Ok(());
            }
            let lose = "UPDATE task_chats SET lost = ?, lost_because = ? WHERE id = ?";
            change.execute(lose, [task, because, &record.id])?;
            let name = user.name_in(change, task, &record.known.chat)?;
            end_period(change, task)?;
            log(change, task, CIRCUS, &format!("Free again. {why}: {name}"))?;
            touch(change, "tasks", task)?;
            touch(change, "task_chats", &record.id)
        })
    }

    /// Does nothing if another chat has the task or if it is finished.
    fn give_back(&self, record: &Record, task: &str) -> Result<()> {
        let user = self.user()?;
        self.work.change(&TASKS, |change| {
            let give = "UPDATE tasks SET chat = ?1, status = ?2 WHERE id = ?3 AND chat IS NULL AND ended IS NULL
                AND NOT EXISTS (SELECT 1 FROM tasks WHERE chat = ?1)";
            if change.execute(give, [&record.id, &text_of(Status::Working), task])? == 0 {
                return Ok(());
            }
            change.execute("UPDATE task_chats SET lost = NULL, lost_because = NULL WHERE id = ?", [&record.id])?;
            // The agent can have made steps while it had no task.
            steps::hand_over(change, &record.id, task)?;
            let name = user.name_in(change, task, &record.known.chat)?;
            self.begin_period(change, task, &record.known.chat)?;
            log(change, task, CIRCUS, &format!("Its chat came back: {name}"))?;
            touch(change, "tasks", task)?;
            touch(change, "task_chats", &record.id)
        })
    }

    /// The same chat of the user goes on in another session.
    fn move_to(&self, record: &Record, chat: &Chat) -> Result<()> {
        let new = self.work.read(|database| record_of(database, chat))?;
        if let Some((new, Some(number))) = new {
            // The new session took another task already, so nobody works on the old one.
            self.free(record, CLOSED)?;
            return self.work.change(&TASKS, |change| {
                let task = "SELECT id FROM tasks WHERE number = ?";
                let task: String = change.query_row(task, [number], |row| row.get(0))?;
                steps::hand_over(change, &record.id, &task)?;
                change.execute("DELETE FROM task_chats WHERE id = ?", [&record.id])?;
                touch(change, "tasks", &task)?;
                touch(change, "task_chats", &new)
            });
        }
        self.work.change(&TASKS, |change| {
            if let Some((new, _)) = new {
                steps::hand_over(change, &new, record.task.as_ref().unwrap_or(&record.id))?;
                change.execute("DELETE FROM task_chats WHERE id = ?", [&new])?;
            }
            let rename = "UPDATE task_chats SET agent = ?, session = ? WHERE id = ?";
            change.execute(rename, [&chat.agent, &chat.session, &record.id])?;
            move_period(change, &record.known.chat, chat)?;
            if let Some(task) = &record.task {
                touch(change, "tasks", task)?;
            }
            touch(change, "task_chats", &record.id)
        })
    }

    /// The agent begins to work on the task.
    pub fn take(&self, reader: &Reader, number: &str) -> Result<Full> {
        let chat = need_chat(reader)?;
        // The former agent can be gone since a moment.
        self.settle()?;
        self.work.change(&TASKS, |change| {
            let task = head(change, reader, number)?;
            let id = self.need_record(change, chat)?;
            if let Some((_, Some(own))) = record_of(change, chat)? {
                if own == task.number {
                    return Ok(());
                }
                let way = "Finish it with `circus work done`, or let it go with `circus tasks leave`";
                return Err(Refused::wrong(format!("You work on {own}, and a chat has one task at most. {way}")));
            }
            if let Some(holder) = &task.chat {
                let name = reader.name_of(&chat_of_record(change, holder)?);
                let message = format!("“{name}” works on {}. A task has one chat at most", task.number);
                return Err(Refused { why: Why::Stale, message }.into());
            }
            if !task.status.is_open() {
                let way = format!("Open it again with `circus tasks edit {} --status next`", task.number);
                return Err(Refused::wrong(format!("{} is finished. {way}", task.number)));
            }
            change.execute(
                "UPDATE tasks SET chat = ?, status = ? WHERE id = ?",
                [&id, &text_of(Status::Working), &task.id],
            )?;
            change.execute("UPDATE task_chats SET lost_because = ? WHERE lost = ?", [TAKEN, &task.id])?;
            change.execute("UPDATE task_chats SET lost = NULL, lost_because = NULL WHERE id = ?", [&id])?;
            steps::hand_over(change, &id, &task.id)?;
            self.begin_period(change, &task.id, chat)?;
            log(change, &task.id, &reader.author(change, &task.id)?, "Took the task")?;
            touch(change, "tasks", &task.id)?;
            touch(change, "task_chats", &id)
        })?;
        self.show(reader, number)
    }

    /// The agent stops to work on its task, which is not finished.
    pub fn leave(&self, reader: &Reader) -> Result<Full> {
        self.work.change(&TASKS, |change| {
            let (id, _) = own_task(change, reader)?;
            change.execute("UPDATE tasks SET chat = NULL, status = ? WHERE id = ?", [&text_of(Status::Next), &id])?;
            end_period(change, &id)?;
            log(change, &id, &reader.author(change, &id)?, "Left the task")?;
            touch(change, "tasks", &id)?;
            full(change, reader, &id)
        })
    }
}

fn need_chat(reader: &Reader) -> Result<&Chat> {
    reader.chat().ok_or_else(|| Refused::wrong("You are not in a chat of Circus, so you cannot work on a task"))
}

/// The ID and the number. An agent that became a helper later can still have a task of its own.
pub fn own_task(change: &Change, reader: &Reader) -> Result<(String, String)> {
    let chat = need_chat(reader)?;
    let find = "SELECT tasks.id, number FROM tasks JOIN task_chats ON tasks.chat = task_chats.id
        WHERE agent = ? AND session = ?";
    let own = change.query_row(find, [&chat.agent, &chat.session], |row| Ok((row.get(0)?, row.get(1)?)));
    let none =
        if reader.owner.is_some() { HELPER } else { "You have no task. Take one with `circus work --task NUMBER`" };
    own.optional()?.ok_or_else(|| Refused::wrong(none))
}
