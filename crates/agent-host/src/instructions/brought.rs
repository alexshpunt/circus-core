//! The instructions of projects for the chats on another machine. The list and the texts are on the computer of the user.
//! So the host there gives the part that a machine needs, an interface brings it, and the host of the machine keeps it.

use std::{
    collections::{BTreeMap, HashMap},
    sync::PoisonError,
    time::{Duration, Instant},
};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::{INSTRUCTIONS, Instructions, Part, Text, tables};
use crate::{
    home::Belongs,
    list::{Chat, Home, View},
};

/// The list has a chat as soon as it has a message. Until then, each share has the project in which it begins.
const OPENING: Duration = Duration::from_secs(60 * 60);

/// The machines and the projects in which a chat began there, each with the time.
pub(super) type Openings = HashMap<(String, String), Instant>;

/// What one computer of the user has for the chats on one machine. Nothing else of its projects gets there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Share {
    /// The list of the computer. Several computers can work on one machine.
    pub list: String,
    /// By their rows. Those without a text too, because their names and places count.
    pub projects: BTreeMap<String, Project>,
    pub chats: Vec<Placed>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    /// The rows of the projects around it, the nearest one first.
    pub around: Vec<String>,
    pub version: i64,
    pub text: String,
}

/// A chat on the machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placed {
    #[serde(flatten)]
    pub chat: Chat,
    /// The row of its nearest project. Nothing for a chat in no project.
    pub project: Option<String>,
}

impl Share {
    /// The texts of the project and of those around it, the nearest one first.
    fn parts(&self, id: &str) -> Vec<Part> {
        let around = self.projects.get(id).map(|project| &*project.around).unwrap_or_default();
        let rows = [id].into_iter().chain(around.iter().map(String::as_str));
        let part = |id: &str| {
            let Project { name, version, text, .. } = self.projects.get(id)?;
            let text = Text { place: id.to_owned(), version: *version, text: text.clone() };
            Some(Part { text, name: Some(name.clone()), is_brought: true })
        };
        rows.filter_map(part).collect()
    }

    /// Nothing if the computer does not know the chat.
    fn place_of(&self, chat: &Chat) -> Option<&Placed> {
        self.chats.iter().find(|placed| placed.chat == *chat)
    }
}

/// All that came to this machine, the newest first.
pub(super) struct Brought(pub Vec<Share>);

impl Brought {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The parts for a chat, or for its nearest owner that one of the computers knows. Nothing if none knows it, and
    /// empty for a chat in no project.
    pub fn of_chat(&self, view: &View, chat: &Chat) -> Option<Vec<Part>> {
        let (share, project) = self.find(view, chat)?;
        Some(project.map(|id| share.parts(id)).unwrap_or_default())
    }

    /// The parts for the project with this row.
    pub fn of_project(&self, id: &str) -> Vec<Part> {
        self.0.iter().map(|share| share.parts(id)).find(|parts| !parts.is_empty()).unwrap_or_default()
    }

    pub fn project_of(&self, view: &View, chat: &Chat) -> Option<&str> {
        self.find(view, chat)?.1
    }

    fn find(&self, view: &View, chat: &Chat) -> Option<(&Share, Option<&str>)> {
        view.with_owners(chat)
            .into_iter()
            .find_map(|chat| self.0.iter().find_map(|share| Some((share, share.place_of(chat)?.project.as_deref()))))
    }
}

impl Instructions {
    /// What the chats on this machine need from here. `opening` are the rows of projects in which a chat begins there. Two
    /// interfaces can ask for the same machine, and only one of them knows of this chat.
    pub fn share(&self, machine: &str, opening: &[String]) -> Result<Share> {
        let opening: Vec<_> = {
            let mut all = self.openings.lock().unwrap_or_else(PoisonError::into_inner);
            all.retain(|_, began| began.elapsed() < OPENING);
            all.extend(opening.iter().map(|id| ((machine.to_owned(), id.clone()), Instant::now())));
            all.keys().filter(|(of, _)| of == machine).map(|(_, id)| id.clone()).collect()
        };
        let view = self.view()?;
        let chats: Vec<_> =
            view.chats_on(machine).into_iter().map(|(chat, project)| Placed { chat, project }).collect();
        let mut projects = BTreeMap::new();
        for id in chats.iter().filter_map(|placed| placed.project.as_ref()).chain(&opening) {
            let above = view.projects_above(id);
            for (index, id) in above.iter().enumerate() {
                if projects.contains_key(id) {
                    continue;
                }
                let Text { version, text, .. } = self.text(id)?;
                let name = view.name_of_project(id).unwrap_or_default().to_owned();
                let project = Project { name, around: above[index + 1..].to_vec(), version, text };
                projects.insert(id.clone(), project);
            }
        }
        Ok(Share { list: self.list.about()?.list, projects, chats })
    }

    /// Keeps what came from another computer, in place of what it brought before.
    pub fn bring(&self, share: &Share) -> Result<()> {
        if self.brought()?.0.contains(share) {
            return Ok(());
        }
        self.work.change(&INSTRUCTIONS, |change| tables::bring(change, share))?;
        self.changed.send_replace(());
        Ok(())
    }

    /// Whether another computer of the user has the chat in a project.
    pub fn is_placed_elsewhere(&self, view: &View, chat: &Chat) -> Result<bool> {
        Ok(self.brought()?.project_of(view, chat).is_some())
    }

    /// Where the chat belongs, and the chat with the agents that started it, the nearest one first.
    pub fn belongs(&self, chat: &Chat) -> Result<(Vec<Chat>, Belongs)> {
        let view = self.view()?;
        let chats: Vec<_> = view.with_owners(chat).into_iter().cloned().collect();
        let belongs = if view.home_of(chat) != Home::Unknown {
            Belongs::Here
        } else if chats.iter().any(|chat| self.has_owner_afar(chat)) || self.brought()?.find(&view, chat).is_some() {
            Belongs::Elsewhere
        } else {
            Belongs::Unknown
        };
        Ok((chats, belongs))
    }

    fn has_owner_afar(&self, chat: &Chat) -> bool {
        self.keepers.as_ref().is_some_and(|keepers| keepers.has_owner_afar(&chat.session))
    }

    pub(super) fn brought(&self) -> Result<Brought> {
        self.work.read(tables::brought).map(Brought)
    }
}
