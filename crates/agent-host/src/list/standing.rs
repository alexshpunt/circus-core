//! What became of a chat, for someone who holds a thing for it. The user archives, restores and deletes chats, and a
//! chat can go on in a new session.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension};

use super::{Chat, List};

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
    let find = "SELECT id, COALESCE(fields ->> 'parked' = 1, 0) FROM rows WHERE identity = ?";
    let found = database
        .query_row(find, [chat.identity()], |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)))
        .optional()?;
    if let Some((row, is_archived)) = found {
        return Ok(if is_archived { Standing::Closed } else { Standing::Open { row } });
    }
    if let Some(row) = row {
        let find = "SELECT identity FROM rows WHERE id = ?";
        let identity: Option<Option<String>> = database.query_row(find, [row], |row| row.get(0)).optional()?;
        return Ok(match identity {
            Some(identity) => {
                let chat = identity.as_deref().and_then(Chat::of_identity);
                // A row can be without a session for a moment.
                chat.map_or(Standing::Open { row: row.clone() }, Standing::Moved)
            }
            None => Standing::Closed,
        });
    }
    let find = "SELECT EXISTS (SELECT 1 FROM removed WHERE identity = ?)";
    let is_removed: bool = database.query_row(find, [chat.identity()], |row| row.get(0))?;
    Ok(if is_removed { Standing::Closed } else { Standing::Unlisted })
}
