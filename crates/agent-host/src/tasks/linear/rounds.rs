//! When Circus talks to Linear. All changes since the last round go in one round, so Linear and its readers get one update
//! for many changes. The time of the last round is in the file, because a restart must not begin the pause again.

use std::{num::NonZeroU32, sync::Arc, time::Duration};

use anyhow::Result;
use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;
use tokio::time::sleep;

use super::links;
use crate::{
    tasks::{TASKS, Tasks, now},
    waiting::waiting,
};

pub const TABLE: &str = "
    CREATE TABLE task_linear_rounds (
        only INTEGER PRIMARY KEY CHECK (only = 1),
        minutes INTEGER NOT NULL,
        ended TEXT,
        fault TEXT
    ) STRICT;
";

const MINUTES: NonZeroU32 = NonZeroU32::new(30).unwrap();
/// How soon a new interval counts.
const LOOK_AGAIN: Duration = Duration::from_secs(60);

#[derive(Debug, Serialize)]
pub struct Rounds {
    /// The pause between two rounds.
    pub minutes: NonZeroU32,
    /// The end of the last round. Nothing before the first one.
    pub ended: Option<String>,
    /// Why the last round stopped early. The next one goes on.
    pub fault: Option<String>,
}

impl Rounds {
    pub(super) fn read(database: &Connection) -> Result<Self> {
        let mut find = database.prepare_cached("SELECT minutes, ended, fault FROM task_linear_rounds")?;
        let read = |row: &rusqlite::Row| Ok(Self { minutes: row.get(0)?, ended: row.get(1)?, fault: row.get(2)? });
        Ok(find.query_row([], read).optional()?.unwrap_or(Self { minutes: MINUTES, ended: None, fault: None }))
    }

    fn is_due(&self) -> bool {
        let Some(ended) = self.ended.as_ref().and_then(|ended| ended.parse::<Timestamp>().ok()) else { return true };
        // The clock can go back.
        let pause = Timestamp::now().duration_since(ended).abs();
        pause >= SignedDuration::from_mins(self.minutes.get().into())
    }
}

pub(super) fn set_minutes(database: &Connection, minutes: NonZeroU32) -> Result<()> {
    let set = "INSERT INTO task_linear_rounds (only, minutes) VALUES (1, ?)
        ON CONFLICT DO UPDATE SET minutes = excluded.minutes";
    database.execute(set, [minutes])?;
    Ok(())
}

impl Tasks {
    /// Makes the rounds until the host ends.
    pub async fn follow_linear(self: Arc<Self>) {
        loop {
            sleep(LOOK_AGAIN).await;
            if let Err(error) = self.clone().make_due_round().await {
                println!("The tasks wait for the next round with Linear: {error:#}");
            }
        }
    }

    /// Does nothing before the pause is over, or without a project in Linear.
    pub async fn make_due_round(self: Arc<Self>) -> Result<()> {
        let tasks = self.clone();
        let read =
            move || tasks.work.read(|database| Ok(!links(database)?.is_empty() && Rounds::read(database)?.is_due()));
        if waiting(read).await? { self.make_round(false).await } else { Ok(()) }
    }

    /// Sends the changes and brings the new tasks. `also_refused` tries those again that Linear refused a short time ago.
    pub(super) async fn make_round(self: Arc<Self>, also_refused: bool) -> Result<()> {
        // Two rounds at once would send a task twice.
        let _alone = self.linear.round.lock().await;
        let mut result = self.clone().copy_changes(also_refused).await;
        if result.is_ok() {
            result = self.clone().look_for_tasks().await;
        }
        let fault = result.as_ref().err().map(|error| format!("{error:#}"));
        let tasks = self.clone();
        waiting(move || {
            tasks.work.change(&TASKS, |database| {
                let set = "INSERT INTO task_linear_rounds (only, minutes, ended, fault) VALUES (1, ?, ?, ?)
                    ON CONFLICT DO UPDATE SET ended = excluded.ended, fault = excluded.fault";
                database.execute(set, (MINUTES, now(), fault))?;
                Ok(())
            })
        })
        .await?;
        result
    }
}
