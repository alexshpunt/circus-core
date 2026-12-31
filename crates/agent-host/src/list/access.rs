//! Who can read the projects of the user. A private project closes itself and all that is in it to every agent outside
//! of it. The memory, the search and all copies ask only here.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use rusqlite::Row;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::List;
use crate::{
    clowns::{Clown, Clowns},
    history::{ClosedChat, Owner},
    keeper::{Helper, Keepers, Knock},
};

/// An answer to an agent has this text when [View::has_closed_to] says so. It is the same whether a private project has
/// what the agent looked for or not, and it names nothing.
pub const LEFT_OUT: &str = "Private projects were left out.";

/// The later one of two rows with the same chat counts: the one in the list, or else the one that was removed last.
const PLACES: &str = "
    SELECT id, parent, identity, private, 0 AS is_there, rev, 0 AS is_project, NULL AS name,
        0 AS personal_memory, NULL AS recall
    FROM removed
    UNION ALL
    SELECT id, parent, identity, kind = 'project' AND COALESCE(fields ->> 'private' = 1, 0), 1, rev, kind = 'project',
        fields ->> 'name', COALESCE(fields ->> 'personal_memory' = 1, 0), fields ->> 'recall' = 'on'
    FROM rows
    ORDER BY is_there, rev
";

/// A chat of this computer.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Chat {
    pub agent: String,
    pub session: String,
}

/// Who wants to read something.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Caller {
    /// Reads everything.
    User,
    /// Reads what an agent of its project can read, and always itself.
    Agent(Chat),
    /// A clown, in its own chat or in one of its routines. Reads all but the private projects that the user closed for it.
    Clown {
        chat: Chat,
        id: String,
        /// The rows of these projects. One of them that is not private any more is open, as for every agent.
        closed: HashSet<String>,
        personal_memory: bool,
    },
    /// Counts as an agent of another project.
    Unknown,
}

/// Which chats the user lets the agents read. A private project stays closed with each of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reads {
    /// Only the own chat of the agent.
    Own,
    /// All chats in the project of the agent, and in the projects inside of it.
    Project,
    #[default]
    All,
}

/// Whether the caller can read it. Only `Open` is a yes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Open,
    Private,
    /// Nobody knows its project, so it can be in a private one.
    Unknown,
}

/// The projects as they are now. Make a new one for each request, because the user can move a chat at any time.
pub struct View {
    places: HashMap<String, Place>,
    chats: HashMap<String, String>,
    /// The owner of each helper.
    owners: HashMap<Chat, Chat>,
    /// The project of a chat that can have no row.
    homes: HashMap<Chat, String>,
}

struct Place {
    parent: Option<String>,
    /// Nothing for a row that an older host removed, because it kept only the ID.
    is_private: Option<bool>,
    /// Whether the row is in the list now.
    is_there: bool,
    is_project: bool,
    name: Option<String>,
    /// Whether its agents, and those in the projects inside of it, use the personal memory.
    personal_memory: bool,
    /// Whether the agent of this chat gets records with each message of the user. Without a choice, the settings decide.
    recall: Option<bool>,
}

/// Where the agent of a chat works.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Home<'a> {
    /// The row of the nearest project.
    Project(&'a str),
    /// The chat is in the list, but in no project.
    Alone,
    Unknown,
}

impl From<Knock> for Chat {
    fn from(Knock { agent, session, .. }: Knock) -> Self {
        Self { agent, session }
    }
}

impl Chat {
    /// How the windows name it in the list. The empty text is this computer.
    pub(super) fn identity(&self) -> String {
        json!(["", self.agent, self.session]).to_string()
    }

    /// Nothing for a chat of another computer.
    pub(super) fn of_identity(text: &str) -> Option<Self> {
        let (computer, agent, session): (String, String, String) = serde_json::from_str(text).ok()?;
        computer.is_empty().then_some(Self { agent, session })
    }
}

impl Caller {
    /// The agent that calls from this terminal.
    pub fn in_terminal(keepers: &Keepers, clowns: &Clowns, terminal: Option<&str>) -> Result<Self> {
        let chat = terminal.and_then(|terminal| keepers.session_in(terminal));
        chat.map_or(Ok(Self::Unknown), |chat| Self::in_chat(clowns, chat.into()))
    }

    /// The agent of this chat.
    pub fn in_chat(clowns: &Clowns, chat: Chat) -> Result<Self> {
        Ok(match clowns.working_in(&chat.agent, &chat.session)? {
            None => Self::Agent(chat),
            // In a project it is an agent as each other one.
            Some(Clown { about, .. }) if about.project.is_some() => Self::Agent(chat),
            Some(Clown { id, about, .. }) => Self::Clown {
                chat,
                id,
                closed: about.closed_projects.into_iter().collect(),
                personal_memory: about.personal_memory,
            },
        })
    }

    pub fn chat(&self) -> Option<&Chat> {
        match self {
            Self::Agent(chat) | Self::Clown { chat, .. } => Some(chat),
            Self::User | Self::Unknown => None,
        }
    }
}

impl List {
    /// A window can be away, and then a helper has no row in the list. So `helpers` of the keepers and `closed` of the
    /// history tell the owners.
    pub fn view(&self, helpers: Vec<Helper>, closed: Vec<ClosedChat>) -> Result<View> {
        let closed = closed.into_iter().filter_map(|chat| {
            let Owner { agent, session } = chat.about.owner?;
            Some((Chat { agent: chat.agent, session: chat.session }, Chat { agent, session }))
        });
        let helpers = helpers.into_iter().filter_map(|helper| Some((helper.session.into(), helper.owner?.into())));
        // A helper that works again counts as it is now.
        let owners = closed.chain(helpers).collect();
        self.file.with(|database| {
            let mut view = View { places: HashMap::new(), chats: HashMap::new(), owners, homes: HashMap::new() };
            let mut find = database.prepare_cached(PLACES)?;
            let mut rows = find.query([])?;
            while let Some(row) = rows.next()? {
                view.take(row)?;
            }
            Ok(view)
        })
    }
}

impl View {
    /// `homes`: chats with the row of their project. One that has a row of its own is where this row is.
    pub fn with_homes(self, homes: Vec<(Chat, String)>) -> Self {
        Self { homes: homes.into_iter().collect(), ..self }
    }

    fn take(&mut self, row: &Row) -> Result<()> {
        let id: String = row.get(0)?;
        if let Some(identity) = row.get(2)? {
            self.chats.insert(identity, id.clone());
        }
        let place = Place {
            parent: row.get(1)?,
            is_private: row.get(3)?,
            is_there: row.get(4)?,
            is_project: row.get(6)?,
            name: row.get(7)?,
            personal_memory: row.get(8)?,
            recall: row.get(9)?,
        };
        self.places.insert(id, place);
        Ok(())
    }

    /// `id` is the row of the project in the list.
    pub fn project(&self, caller: &Caller, id: &str) -> Access {
        self.access(caller, self.way_up(id))
    }

    pub fn chat(&self, caller: &Caller, chat: &Chat) -> Access {
        if caller.chat() == Some(chat) { Access::Open } else { self.access(caller, self.way_to(chat)) }
    }

    /// Whether the caller can read the chat when the user lets the agents read only so much. This does not limit a clown,
    /// because the user closes and opens the projects of each one.
    pub fn lets_read(&self, caller: &Caller, chat: &Chat, reads: Reads) -> bool {
        let is_within = match (reads, caller) {
            (Reads::All, _) | (_, Caller::User | Caller::Clown { .. }) => true,
            (_, Caller::Agent(own)) if own == chat => true,
            (Reads::Project, Caller::Agent(own)) => self
                .project_of(own)
                .is_some_and(|(project, _)| self.way_to(chat).is_some_and(|way| way.contains(&project))),
            _ => false,
        };
        is_within && self.chat(caller, chat) == Access::Open
    }

    /// The row of the nearest project around the chat, and its name.
    pub fn project_of(&self, chat: &Chat) -> Option<(&str, &str)> {
        let way = self.way_to(chat)?;
        let id = way.into_iter().find(|id| self.places[*id].is_project)?;
        Some((id, self.places[id].name.as_deref().unwrap_or_default()))
    }

    /// The project and those around it, the nearest one first. They end at a private one: what is in it does not get into
    /// the projects around it. The last one shares its tasks with all of them.
    pub fn shared_projects(&self, id: &str) -> Vec<&str> {
        let mut shared = Vec::new();
        for id in self.way_up(id).unwrap_or_default().into_iter().filter(|id| self.places[*id].is_project) {
            shared.push(id);
            if self.places[id].is_private == Some(true) {
                break;
            }
        }
        shared
    }

    /// The outermost project that shares with this one.
    pub fn whole_of<'a>(&'a self, id: &'a str) -> &'a str {
        self.shared_projects(id).last().copied().unwrap_or(id)
    }

    pub fn is_part_of(&self, id: &str, whole: &str) -> bool {
        id == whole || self.shared_projects(id).contains(&whole)
    }

    pub fn home_of(&self, chat: &Chat) -> Home<'_> {
        match self.way_to(chat) {
            None => Home::Unknown,
            Some(_) => self.project_of(chat).map_or(Home::Alone, |(id, _)| Home::Project(id)),
        }
    }

    pub fn name_of_project(&self, id: &str) -> Option<&str> {
        self.places.get(id)?.name.as_deref()
    }

    /// Whether the caller can read what the agents know about the project. A narrow `reads` leaves the own project and
    /// those inside of it, because the memory is there for all chats of a project. It does not limit a clown, as in
    /// [Self::lets_read].
    pub fn lets_read_memory(&self, caller: &Caller, id: &str, reads: Reads) -> bool {
        let is_within = match (reads, caller) {
            (Reads::All, _) | (_, Caller::User | Caller::Clown { .. }) => true,
            (_, Caller::Agent(own)) => self
                .project_of(own)
                .is_some_and(|(project, _)| self.way_up(id).is_some_and(|way| way.contains(&project))),
            (_, Caller::Unknown) => false,
        };
        is_within && self.project(caller, id) == Access::Open
    }

    /// Whether a search of the caller looks into the memory of this project by itself. What it can read is more, but most
    /// projects have nothing to do with each other. A clown is in no project more than in another.
    pub fn searches_memory(&self, caller: &Caller, id: &str) -> bool {
        match caller {
            Caller::User | Caller::Clown { .. } => true,
            Caller::Agent(chat) => {
                self.project_of(chat).is_some_and(|(own, _)| self.is_part_of(id, self.whole_of(own)))
            }
            Caller::Unknown => false,
        }
    }

    /// Whether the caller uses the personal memory. `without_project` is the switch for the chats in no project.
    pub fn uses_personal_memory(&self, caller: &Caller, without_project: bool) -> bool {
        match caller {
            Caller::User => true,
            Caller::Clown { personal_memory, .. } => *personal_memory,
            Caller::Unknown => false,
            Caller::Agent(chat) => match self.home_of(chat) {
                Home::Unknown => false,
                Home::Alone => without_project,
                Home::Project(id) => {
                    self.way_up(id).is_some_and(|way| way.iter().any(|id| self.places[*id].personal_memory))
                }
            },
        }
    }

    /// The names of all projects around the chat. The nearest one is the first.
    pub fn projects_of(&self, chat: &Chat) -> Vec<&str> {
        let way = self.way_to(chat).unwrap_or_default();
        way.into_iter()
            .filter_map(|id| Some(&self.places[id]).filter(|place| place.is_project)?.name.as_deref())
            .collect()
    }

    /// The row and the name of each project in the list.
    pub fn projects(&self) -> impl Iterator<Item = (&str, &str)> {
        let there = self.places.iter().filter(|(_, place)| place.is_there && place.is_project);
        there.map(|(id, place)| (id.as_str(), place.name.as_deref().unwrap_or_default()))
    }

    /// The name of the chat, if it is in the list.
    pub fn name_of(&self, chat: &Chat) -> Option<&str> {
        self.places[self.chats.get(&chat.identity())?].name.as_deref()
    }

    /// What the user chose for this chat alone, see [Place::recall].
    pub fn recalls(&self, chat: &Chat) -> Option<bool> {
        self.places[self.chats.get(&chat.identity())?].recall
    }

    /// Whether the user turned the records on for a chat, also when the settings have them off.
    pub fn has_recall(&self) -> bool {
        self.places.values().any(|place| place.is_there && place.recall == Some(true))
    }

    /// Whether the list has or had a row for the chat.
    pub fn was_listed(&self, chat: &Chat) -> bool {
        self.chats.contains_key(&chat.identity())
    }

    pub fn is_listed(&self, chat: &Chat) -> bool {
        self.chats.get(&chat.identity()).is_some_and(|id| self.places[id].is_there)
    }

    /// Whether the answer to this caller must say [LEFT_OUT].
    pub fn has_closed_to(&self, caller: &Caller) -> bool {
        let mut private = self.places.iter().filter(|(_, place)| place.is_private == Some(true));
        private.any(|(id, _)| self.project(caller, id) != Access::Open)
    }

    fn access(&self, caller: &Caller, way: Option<Vec<&str>>) -> Access {
        let is_open_to: Box<dyn Fn(&str) -> bool> = match caller {
            Caller::User => return Access::Open,
            Caller::Agent(chat) => {
                let around = self.way_to(chat).unwrap_or_default();
                Box::new(move |id| around.contains(&id))
            }
            Caller::Clown { closed, .. } => Box::new(|id| !closed.contains(id)),
            Caller::Unknown => Box::new(|_| false),
        };
        let Some(way) = way else { return Access::Unknown };
        let mut private = way.into_iter().filter(|id| self.places[*id].is_private == Some(true));
        if private.all(is_open_to) { Access::Open } else { Access::Private }
    }

    /// The row of the chat, or of the nearest owner that has one, and all rows around it.
    fn way_to(&self, chat: &Chat) -> Option<Vec<&str>> {
        let (mut chat, mut seen) = (chat, HashSet::new());
        loop {
            if let Some(row) = self.chats.get(&chat.identity()) {
                return self.way_up(row);
            }
            if let Some(project) = self.homes.get(chat) {
                return self.way_up(project);
            }
            if !seen.insert(chat) {
                return None;
            }
            chat = self.owners.get(chat)?;
        }
    }

    /// The row and all rows around it. Nothing if one of them is not known.
    fn way_up<'a>(&'a self, id: &str) -> Option<Vec<&'a str>> {
        let (mut way, mut next) = (Vec::new(), Some(id));
        while let Some(id) = next {
            let (id, place) = self.places.get_key_value(id)?;
            // Rows that were removed at different times can make a circle.
            if place.is_private.is_none() || way.contains(&id.as_str()) {
                return None;
            }
            way.push(id.as_str());
            next = place.parent.as_deref();
        }
        Some(way)
    }
}
