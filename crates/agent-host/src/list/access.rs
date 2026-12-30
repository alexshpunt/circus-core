//! Who can read the projects of the user. A private project closes itself and all that is in it to every agent outside
//! of it. The memory, the search and all copies ask only here.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use rusqlite::Row;
use serde_json::json;

use super::List;
use crate::{
    history::{ClosedChat, Owner},
    keeper::{Helper, Keepers, Knock},
};

/// An answer to an agent has this text when [View::has_closed_to] says so. It is the same whether a private project has
/// what the agent looked for or not, and it names nothing.
pub const LEFT_OUT: &str = "Private projects were left out.";

/// The later one of two rows with the same chat counts: the one in the list, or else the one that was removed last.
const PLACES: &str = "
    SELECT id, parent, identity, private, 0 AS is_there, rev FROM removed
    UNION ALL
    SELECT id, parent, identity, kind = 'project' AND COALESCE(fields ->> 'private' = 1, 0), 1, rev FROM rows
    ORDER BY is_there, rev
";

/// A chat of this computer.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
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
    /// Reads the usual projects, and the private ones that the user named for it.
    Clown { private: HashSet<String> },
    /// Counts as an agent of another project.
    Unknown,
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
}

struct Place {
    parent: Option<String>,
    /// Nothing for a row that an older host removed, because it kept only the ID.
    is_private: Option<bool>,
}

impl From<Knock> for Chat {
    fn from(Knock { agent, session, .. }: Knock) -> Self {
        Self { agent, session }
    }
}

impl Chat {
    /// How the windows name it in the list. The empty text is this computer.
    fn identity(&self) -> String {
        json!(["", self.agent, self.session]).to_string()
    }

    /// Nothing for a chat of another computer.
    pub(super) fn named(identity: &str) -> Option<Self> {
        let (machine, agent, session): (String, String, String) = serde_json::from_str(identity).ok()?;
        machine.is_empty().then_some(Self { agent, session })
    }
}

impl Caller {
    /// The agent that calls from this terminal.
    pub fn in_terminal(keepers: &Keepers, terminal: Option<&str>) -> Self {
        let chat = terminal.and_then(|terminal| keepers.session_in(terminal));
        chat.map_or(Self::Unknown, |chat| Self::Agent(chat.into()))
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
            let mut view = View { places: HashMap::new(), chats: HashMap::new(), owners };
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
    fn take(&mut self, row: &Row) -> Result<()> {
        let id: String = row.get(0)?;
        if let Some(identity) = row.get(2)? {
            self.chats.insert(identity, id.clone());
        }
        self.places.insert(id, Place { parent: row.get(1)?, is_private: row.get(3)? });
        Ok(())
    }

    /// `id` is the row of the project in the list.
    pub fn project(&self, caller: &Caller, id: &str) -> Access {
        self.access(caller, self.way_up(id))
    }

    pub fn chat(&self, caller: &Caller, chat: &Chat) -> Access {
        if matches!(caller, Caller::Agent(own) if own == chat) {
            Access::Open
        } else {
            self.access(caller, self.way_to(chat))
        }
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
            Caller::Clown { private } => Box::new(|id| private.contains(id)),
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
