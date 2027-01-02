//! What became of a chat, for someone who holds a thing for it. The user archives, restores and deletes chats, and a
//! chat can go on in a new session.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension};

use super::{Chat, List};

/// Whether the identity is of this chat on some machine, by [`Chat::end_of_identity`]. It reads all rows.
const IS_AFAR: &str = "substr(identity, -length(?1)) = ?1";

/// A chat as it was the last time.
#[derive(Clone, Debug)]
pub struct Known {
    pub chat: Chat,
    /// Its row in the list, if it had one.
    pub row: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    Open {
        row: String,
    },
    /// The row has another session now.
    Moved(Chat),
    /// In the archive, or deleted.
    Closed,
    /// No window ever showed it.
    Unlisted,
}

impl List {
    /// In the order of the chats.
    pub fn standing(&self, chats: &[Known]) -> Result<Vec<Standing>> {
        self.file.with(|database| chats.iter().map(|known| standing(database, known)).collect())
    }
}

fn standing(database: &Connection, Known { chat, row }: &Known) -> Result<Standing> {
    let chat_afar = chat.end_of_identity();
    let find = |is_it: &str, chat: &str| {
        let find = format!("SELECT id, COALESCE(fields ->> 'parked' = 1, 0) FROM rows WHERE {is_it}");
        let found = database.query_row(&find, [chat], |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)));
        found.optional()
    };
    let found = match find("identity = ?", &chat.identity())? {
        None => find(IS_AFAR, &chat_afar)?,
        found => found,
    };
    if let Some((row, is_archived)) = found {
        return Ok(if is_archived { Standing::Closed } else { Standing::Open { row } });
    }
    if let Some(row) = row {
        let find = "SELECT identity FROM rows WHERE id = ?";
        let identity: Option<Option<String>> = database.query_row(find, [row], |row| row.get(0)).optional()?;
        return Ok(match identity {
            Some(identity) => {
                let chat = identity.as_deref().and_then(Chat::anywhere).map(|(_, chat)| chat);
                // A row can be without a session for a moment.
                chat.map_or(Standing::Open { row: row.clone() }, Standing::Moved)
            }
            None => Standing::Closed,
        });
    }
    let find = format!("SELECT EXISTS (SELECT 1 FROM removed WHERE identity = ?2 OR {IS_AFAR})");
    let is_removed: bool = database.query_row(&find, [chat_afar, chat.identity()], |row| row.get(0))?;
    Ok(if is_removed { Standing::Closed } else { Standing::Unlisted })
}
