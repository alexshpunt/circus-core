//! Which texts the agent of a chat gets, and when. The agent gets them when its session opens, if it takes instructions
//! then. After that, a new text comes once with the next message. Pi takes the present ones in each turn.

use std::{collections::BTreeMap, path::Path};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{GLOBAL, INSTRUCTIONS, Instructions, Text, brought::Brought, tables};
use crate::{
    extensions::{
        Switches,
        projects::{Around, Place},
    },
    list::{Caller, Chat, View},
    told::{self, News, mark},
};

/// An interface names with it the row of the project in which it opens a session. The list has the chat only later.
pub const PROJECT: &str = "app.circus/project";
/// The chats from before the instructions of projects. Their agents have the text for all projects of that time.
const FORMER: Chat = Chat { agent: String::new(), session: String::new() };

/// The place of the instructions of the extensions. No row of the list has such an ID.
const EXTENSIONS: &str = "extensions";

/// How a session begins.
pub type Opening = told::Opening<Origin>;

/// Where a chat began. It counts as long as the list does not have the chat in a project.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Origin {
    /// The row of the project.
    pub project: Option<String>,
    pub folder: Option<String>,
}

/// The text of one place for an agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Part {
    #[serde(flatten)]
    pub text: Text,
    /// The name of the project. Nothing for the text for all projects.
    pub name: Option<String>,
    /// It came from another computer of the user, and only there it can change.
    pub is_brought: bool,
}

/// Which of the texts an agent gets with its messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Instructed {
    /// It has the one for all projects from a file.
    ForProjects,
    Whole,
    /// It gets also those of the extensions so.
    WithExtensions,
}

/// The marks of the texts that a conversation has, by their places.
type Known = BTreeMap<String, Mark>;

#[derive(Serialize, Deserialize)]
struct Mark {
    mark: String,
    heading: String,
}

impl Origin {
    /// `params` are the ones of the request that opens the session.
    pub fn new(params: &Value) -> Self {
        let text = |value: &Value| value.as_str().map(str::to_owned);
        Self { project: text(&params["_meta"][PROJECT]), folder: text(&params["cwd"]) }
    }
}

impl Part {
    pub fn for_all(text: Text) -> Self {
        Self { text, name: None, is_brought: false }
    }

    fn heading(&self) -> String {
        match &self.name {
            None if self.text.place == EXTENSIONS => "# How you work in Circus, the program of your user".to_owned(),
            None => "# Instructions of your user for all projects".to_owned(),
            Some(name) => format!("# Instructions of your user for the project “{name}”"),
        }
    }

    /// As an agent reads it. The agent has to know which text counts if two of them disagree.
    fn with_heading(&self) -> String {
        let order = if self.name.is_some() {
            "Where others for all projects or for a project around this one disagree, these count.\n\n"
        } else {
            ""
        };
        format!("{}\n\n{order}{}", self.heading(), self.text.text.trim())
    }
}

/// The projects that count for a chat.
enum Rows {
    /// The nearest one first.
    Here(Vec<String>),
    /// Another computer of the user has them, and gave their texts.
    Brought(Vec<Part>),
}

/// The texts of the projects as one, the nearest project last.
fn for_projects(parts: &[Part]) -> String {
    let parts: Vec<_> = parts.iter().filter(|part| part.name.is_some()).map(Part::with_heading).collect();
    parts.join("\n\n")
}

impl Instructions {
    /// The present texts for the agent of a chat: the one for all projects, and then those of the projects around it, the
    /// nearest one last. Empty ones are not there. `origin` is for a session that is not stored yet.
    pub fn for_chat(&self, chat: Option<&Chat>, origin: Option<&Origin>) -> Result<Vec<Part>> {
        let texts = self.texts()?;
        let brought = self.brought()?;
        let global = texts.iter().find(|text| text.place == GLOBAL).cloned();
        let mut parts: Vec<_> = global.map(Part::for_all).into_iter().collect();
        if texts.iter().any(|text| text.place != GLOBAL) || !brought.is_empty() {
            let around = self.parts_around(&texts, &brought, chat, origin)?;
            parts.extend(around.into_iter().rev());
        }
        parts.retain(|part| !part.text.text.trim().is_empty());
        Ok(parts)
    }

    /// What a session gets from its projects. `parts` are its texts.
    pub fn around(&self, chat: Option<&Chat>, origin: Option<&Origin>, parts: &[Part]) -> Result<Around> {
        Ok(Around { instructions: for_projects(parts), projects: self.projects_around(chat, origin)? })
    }

    /// The projects around a chat, the nearest one first. Those on another computer of the user are not among them.
    pub fn projects_around(&self, chat: Option<&Chat>, origin: Option<&Origin>) -> Result<Vec<Place>> {
        match self.rows_around(&self.view()?, &self.brought()?, chat, origin)? {
            Rows::Here(rows) => self.places_of(rows),
            Rows::Brought(_) => Ok(Vec::new()),
        }
    }

    /// The same for who runs a command in this folder.
    pub fn projects_around_caller(&self, caller: &Caller, folder: &Path) -> Result<Vec<Place>> {
        match caller {
            Caller::Agent(chat) => self.projects_around(Some(chat), None),
            Caller::Inside(project) => self.places_of(self.view()?.projects_above(project)),
            Caller::User | Caller::Unknown => {
                let project = self.list.project_with(folder)?;
                let view = self.view()?;
                self.places_of(project.map(|project| view.projects_above(&project)).unwrap_or_default())
            }
        }
    }

    fn places_of(&self, rows: Vec<String>) -> Result<Vec<Place>> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let mut folders = self.list.own_folders()?;
        Ok(rows.into_iter().map(|row| Place { folder: folders.remove(&row), row }).collect())
    }

    /// The parts of the projects that count for the chat, the nearest one first.
    fn parts_around(
        &self,
        texts: &[Text],
        brought: &Brought,
        chat: Option<&Chat>,
        origin: Option<&Origin>,
    ) -> Result<Vec<Part>> {
        let view = self.view()?;
        let rows = match self.rows_around(&view, brought, chat, origin)? {
            Rows::Here(rows) => rows,
            Rows::Brought(parts) => return Ok(parts),
        };
        let part = |id: String| {
            let text = texts.iter().find(|text| text.place == id)?.clone();
            let name = Some(view.name_of_project(&id).unwrap_or_default().to_owned());
            Some(Part { text, name, is_brought: false })
        };
        Ok(rows.into_iter().filter_map(part).collect())
    }

    /// What this computer knows itself comes before what came from another one.
    fn rows_around(
        &self,
        view: &View,
        brought: &Brought,
        chat: Option<&Chat>,
        origin: Option<&Origin>,
    ) -> Result<Rows> {
        let around = chat.map(|chat| view.projects_around(chat)).unwrap_or_default();
        if !around.is_empty() {
            return Ok(Rows::Here(around));
        }
        let placed = chat.and_then(|chat| brought.of_chat(view, chat));
        let is_in_list = placed.is_some() || chat.is_some_and(|chat| view.is_listed(chat));
        if let Some(parts) = placed.filter(|parts| !parts.is_empty()) {
            return Ok(Rows::Brought(parts));
        }

        let stored = chat.map(|chat| self.work.read(|database| tables::origin(database, chat))).transpose()?;
        let Origin { project, folder } = origin.cloned().or(stored).unwrap_or_default();
        if let Some(project) = project.filter(|_| !is_in_list) {
            let above = view.projects_above(&project);
            if !above.is_empty() {
                return Ok(Rows::Here(above));
            }
            let parts = brought.of_project(&project);
            if !parts.is_empty() {
                return Ok(Rows::Brought(parts));
            }
        }
        if let Some(folder) = folder
            && let Some(project) = self.list.project_with(Path::new(&folder))?
        {
            // A private project closes itself to each chat outside of it.
            let above = Some(view.projects_above(&project)).filter(|all| !view.has_private(all));
            return Ok(Rows::Here(above.unwrap_or_default()));
        }
        Ok(Rows::Here(Vec::new()))
    }

    pub(super) fn view(&self) -> Result<View> {
        let helpers = self.keepers.as_ref().map(|keepers| keepers.helpers()).transpose()?.unwrap_or_default();
        Ok(self.list.view(helpers, self.store.closed_chats()?)?.with_homes(self.clowns.homes()?))
    }

    /// The answer to this request has the name of the new session. `began` are the texts that the agent takes with it.
    pub fn opens(&self, agent: &str, request: &Value, params: &Value, began: Option<&[Part]>) -> Result<()> {
        self.told.opens(agent, request, opening(params, began)?);
        Ok(())
    }

    /// The agent opened this session, or goes on with it.
    pub fn opened(&self, agent: &str, session: &str, params: &Value) -> Result<()> {
        self.keep_origin(agent, session, params["sessionId"].as_str(), Origin::new(params))
    }

    /// A fork belongs to the project of its `source`, also as long as the list does not have it.
    fn keep_origin(&self, agent: &str, session: &str, source: Option<&str>, mut origin: Origin) -> Result<()> {
        let chat = |session: &str| Chat { agent: agent.to_owned(), session: session.to_owned() };
        let stored = |chat: &Chat| self.work.read(|database| tables::origin(database, chat));
        if origin.project.is_none()
            && let Some(source) = source.filter(|source| *source != session).map(chat)
        {
            let (view, brought) = (self.view()?, self.brought()?);
            let listed = view.project_of(&source).map(|(id, _)| id).or_else(|| brought.project_of(&view, &source));
            let listed = listed.map(str::to_owned);
            origin.project = if listed.is_some() { listed } else { stored(&source)?.project };
        }
        let chat = chat(session);
        if stored(&chat)? == origin {
            return Ok(());
        }
        self.work.change(&INSTRUCTIONS, |change| tables::keep_origin(change, &chat, &origin))
    }

    /// Adds to a message the texts that its conversation does not have.
    pub fn add_news(&self, agent: &str, message: &mut Value, instructed: Instructed) -> Result<()> {
        let Some(session) = message["params"]["sessionId"].as_str().map(str::to_owned) else {
            return Ok(());
        };
        let chat = Chat { agent: agent.to_owned(), session };
        self.told.add_news(agent, &chat.session, message, |known| {
            let mut known: Known = match known {
                Some(known) => serde_json::from_str(known)?,
                None => self.former_marks()?,
            };
            let mut parts = self.for_chat(Some(&chat), None)?;
            if instructed == Instructed::ForProjects {
                parts.retain(|part| part.name.is_some());
                known.remove(GLOBAL);
            }
            let projects = self.projects_around(Some(&chat), None)?;
            let of_extensions = self.switches.as_ref().and_then(|switches| match instructed {
                Instructed::ForProjects => switches.of_projects(&projects),
                Instructed::WithExtensions => switches.of_extensions(&projects),
                Instructed::Whole => None,
            });
            if let Some(text) = of_extensions {
                parts.insert(
                    0,
                    Part {
                        text: Text { place: EXTENSIONS.to_owned(), version: 0, text },
                        name: None,
                        is_brought: false,
                    },
                );
            }
            news(&known, &parts)
        })
    }

    /// Hears each message of an agent. After an error, the next message of the user has the texts again.
    pub fn hear(&self, agent: &str, message: &Value) -> Result<()> {
        match self.told.hear(agent, message)? {
            Some((session, Opening { source, own, .. })) => self.keep_origin(agent, &session, source.as_deref(), own),
            None => Ok(()),
        }
    }

    /// A compaction can take the messages with the texts out of the conversation.
    pub fn compacted(&self, agent: &str, session: &str) -> Result<()> {
        self.told.compacted(agent, session)
    }

    /// Nobody writes into this session any more.
    pub fn forget_session(&self, agent: &str, session: &str) -> Result<()> {
        self.told.forget_session(agent, session)?;
        self.work.change(&INSTRUCTIONS, |change| tables::forget_origin(change, agent, session))
    }

    pub(super) fn remember_former_chats(&self) -> Result<()> {
        let Chat { agent, session } = FORMER;
        if self.work.read(|database| self.told.known(database, &agent, &session))?.is_some() {
            return Ok(());
        }
        let parts = self.for_chat(None, None)?;
        let global: Vec<_> = parts.into_iter().filter(|part| part.name.is_none()).collect();
        self.told.opened(&agent, &session, &opening(&Value::Null, Some(&global))?)
    }

    fn former_marks(&self) -> Result<Known> {
        let known = self.work.read(|database| self.told.known(database, &FORMER.agent, &FORMER.session))?;
        Ok(known.map(|known| serde_json::from_str(&known)).transpose()?.unwrap_or_default())
    }
}

fn opening(params: &Value, began: Option<&[Part]>) -> Result<Opening> {
    Ok(Opening {
        source: params["sessionId"].as_str().map(str::to_owned),
        began: began.map(|parts| serde_json::to_string(&marks(parts))).transpose()?,
        own: Origin::new(params),
    })
}

fn marks(parts: &[Part]) -> Known {
    let mark_of = |part: &Part| Mark { mark: mark(&part.text.text), heading: part.heading() };
    parts.iter().map(|part| (part.text.place.clone(), mark_of(part))).collect()
}

fn news(known: &Known, parts: &[Part]) -> Result<Option<News>> {
    let now = marks(parts);
    let mut text = Vec::new();
    for (_, gone) in known.iter().filter(|(place, _)| !now.contains_key(*place)) {
        text.push(format!("{}\n\nThey do not count any more.", gone.heading));
    }
    for part in parts {
        let is_known = known.get(&part.text.place).is_some_and(|known| known.mark == now[&part.text.place].mark);
        if !is_known {
            text.push(part.with_heading());
        }
    }
    if text.is_empty() {
        return Ok(None);
    }
    Ok(Some(News { text: text.join("\n\n"), mark: serde_json::to_string(&now)? }))
}
