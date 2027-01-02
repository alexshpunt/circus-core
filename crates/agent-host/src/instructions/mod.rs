//! The instructions of the user for the agents: one text for all projects, and one for each project. Every change keeps
//! the version before it, so the user can undo what an agent did.
//!
//! The settings have the present text for all projects, because windows and hosts from before this module know it only
//! there. [`Instructions::adopt`] makes a version from each text that comes into the settings another way.

mod brought;
mod delivery;
mod tables;

use std::{
    error::Error,
    fmt::{self, Debug, Display, Formatter},
    sync::{Arc, Mutex},
};

use anyhow::Result;
use jiff::Timestamp;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use self::brought::Openings;
pub use self::{
    brought::{Placed, Project, Share},
    delivery::{Instructed, Opening, Origin, PROJECT, Part, for_projects},
    tables::INSTRUCTIONS,
};
use crate::{
    asides,
    clowns::Clowns,
    extensions::Switches,
    history::Store,
    keeper::Keepers,
    list::{Chat, List},
    summaries::SettingsFile,
    told::Told,
    work::{Change, Stale, Work},
};

/// Stands for all projects where else the row of a project is.
pub const GLOBAL: &str = "global";
/// Each agent of the project gets the whole text.
const MAX_CHARS: usize = 100_000;

pub struct Instructions {
    work: Arc<Work>,
    settings: Arc<SettingsFile>,
    list: Arc<List>,
    store: Arc<Store>,
    keepers: Option<Keepers>,
    clowns: Arc<Clowns>,
    told: Told<Origin>,
    changed: watch::Sender<()>,
    openings: Mutex<Openings>,
    /// For the agents that hear of the extensions only in messages.
    switches: Option<Switches>,
}

/// The text of a place as it is now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Text {
    /// The row of the project in the list, or [`GLOBAL`].
    pub place: String,
    /// 0 for a place that never had a text.
    pub version: i64,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum What {
    Changed,
    Undone,
}

/// One change of a text.
#[derive(Clone, Debug, Serialize)]
pub struct Step {
    /// The version that it made.
    pub version: i64,
    pub time: Timestamp,
    pub what: What,
    /// Nothing if it was the user.
    pub by: Option<Chat>,
    pub text: String,
    pub before: String,
}

/// Why nothing changed, in words for the caller.
#[derive(Debug)]
pub struct Refused(pub String);

impl Display for Refused {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Error for Refused {}

/// An agent of the host has the instructions.
impl Debug for Instructions {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        formatter.debug_struct("Instructions").finish_non_exhaustive()
    }
}

impl Instructions {
    pub fn new(
        work: Arc<Work>,
        settings: Arc<SettingsFile>,
        list: Arc<List>,
        store: Arc<Store>,
        keepers: Option<Keepers>,
        clowns: Arc<Clowns>,
    ) -> Self {
        let told = Told::new(work.clone(), &INSTRUCTIONS, tables::TOLD, asides::INSTRUCTIONS);
        let instructions = Self {
            work,
            settings,
            list,
            store,
            keepers,
            clowns,
            told,
            changed: watch::Sender::new(()),
            openings: Mutex::default(),
            switches: None,
        };
        if let Err(error) = instructions.remember_former_chats() {
            eprintln!("The chats from before can get the instructions once more: {error:#}");
        }
        instructions
    }

    pub fn with_extensions(self, switches: Switches) -> Self {
        Self { switches: Some(switches), ..self }
    }

    /// Hears each change of a text of a project. The settings tell those of the text for all projects.
    pub fn follow(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }

    /// All texts that are not empty, and the one for all projects.
    pub fn texts(&self) -> Result<Vec<Text>> {
        self.adopt()?;
        self.work.read(tables::texts)
    }

    pub fn text(&self, place: &str) -> Result<Text> {
        self.adopt()?;
        self.work.read(|database| tables::text(database, place))
    }

    /// The newest first.
    pub fn steps(&self, place: &str) -> Result<Vec<Step>> {
        self.adopt()?;
        self.work.read(|database| tables::steps(database, place))
    }

    /// `from` is the version that the caller read.
    pub fn change(&self, by: Option<&Chat>, place: &str, from: i64, text: &str) -> Result<Text> {
        if text.chars().count() > MAX_CHARS {
            return Err(Refused(format!("Instructions can have at most {MAX_CHARS} characters")).into());
        }
        self.replace(by, place, from, What::Changed, |_| Ok(text.to_owned()))
    }

    /// Takes back the change that made this version. It is a change too, so a second undo brings the first one back.
    pub fn undo(&self, by: Option<&Chat>, place: &str, version: i64) -> Result<Text> {
        self.replace(by, place, version, What::Undone, |database| tables::text_before(database, place, version))
    }

    fn replace(
        &self,
        by: Option<&Chat>,
        place: &str,
        from: i64,
        what: What,
        text: impl FnOnce(&Connection) -> Result<String>,
    ) -> Result<Text> {
        self.adopt()?;
        let new = self.work.change(&INSTRUCTIONS, |change| {
            let version = next(change, place, from)?;
            let text = text(change)?;
            if text == tables::text(change, place)?.text {
                return Err(Refused("The instructions have this text already".to_owned()).into());
            }
            let new = Text { place: place.to_owned(), version, text };
            tables::save(change, &new, what, by)?;
            if place == GLOBAL {
                // The last step, so that a failure of it stores nothing.
                self.settings.set_instructions(&new.text)?;
            }
            Ok(new)
        })?;
        self.changed.send_replace(());
        Ok(new)
    }

    /// An older window, an older host or the user with an editor can change the text in the settings.
    fn adopt(&self) -> Result<()> {
        let is_known = |database: &Connection| {
            let text = self.settings.get().instructions;
            Ok((text == tables::text(database, GLOBAL)?.text, text))
        };
        if self.work.read(is_known)?.0 {
            return Ok(());
        }
        self.work.change(&INSTRUCTIONS, |change| {
            let (false, text) = is_known(change)? else { return Ok(()) };
            let from = tables::text(change, GLOBAL)?.version;
            let version = next(change, GLOBAL, from)?;
            tables::save(change, &Text { place: GLOBAL.to_owned(), version, text }, What::Changed, None)
        })
    }

    /// An older window sends the settings as it read them, and an agent can have changed the text since then. Whether the
    /// window only brings back what the agent replaced.
    pub fn is_outdated(&self, sent: &str) -> Result<bool> {
        let steps = self.steps(GLOBAL)?;
        let (newest, former) = match steps.split_first() {
            Some((newest, former)) => (newest, former),
            None => return Ok(false),
        };
        let was_there = newest.before == sent || former.iter().any(|step| step.text == sent);
        Ok(newest.by.is_some() && newest.text != sent && was_there)
    }

    /// Removes the texts of these projects with all their versions.
    pub fn remove(&self, projects: &[String]) -> Result<()> {
        self.work.change(&INSTRUCTIONS, |change| {
            for project in projects {
                let Text { version, .. } = tables::text(change, project)?;
                if version != 0 {
                    change.replace("instructions", project, version)?;
                }
                tables::remove(change, project)?;
            }
            Ok(())
        })?;
        self.changed.send_replace(());
        Ok(())
    }
}

/// Permits the change of a text only if the caller read the present one.
fn next(change: &mut Change, place: &str, from: i64) -> Result<i64> {
    match tables::text(change, place)?.version {
        0 if from == 0 => Ok(change.add_as(place)),
        0 => Err(Stale { id: place.to_owned(), current: None }.into()),
        _ => change.replace("instructions", place, from),
    }
}
