//! A clown can change its agent. The new one goes on in a session of its own, and the first message there brings it the
//! conversation so far.

use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde_json::Value;

use super::{CLOWNS, Clowns};
use crate::{
    asides::{self, prompt_of},
    context::CHARACTERS_PER_TOKEN,
    history::Store,
    list::Chat,
};

/// An interface names with it the former chats of the clown, the oldest first, when it opens a session for a new agent.
pub const FOLLOWS: &str = "app.circus/follows";
/// The size of a context if nobody knows it. The smallest of the models that the agents of clowns have by default is
/// larger.
pub const UNKNOWN_SIZE: u64 = 128_000;

/// `clown_follows` has the sessions that still need the conversation. `context_sizes` has the last size that an agent
/// told for each model.
pub(super) const TABLE: &str = "CREATE TABLE clown_follows (
        agent TEXT NOT NULL,
        session TEXT NOT NULL,
        follows TEXT NOT NULL,
        PRIMARY KEY (agent, session)
    ) STRICT;
    CREATE TABLE context_sizes (
        agent TEXT NOT NULL,
        model TEXT NOT NULL,
        size INTEGER NOT NULL,
        PRIMARY KEY (agent, model)
    ) STRICT;";

impl Clowns {
    /// Adds the conversation so far to the first message of a session that still needs it, at most half of a context of
    /// `size` tokens. It stays owed until the agent takes a message with it.
    pub fn add_history(&self, agent: &str, message: &mut Value, store: &Store, size: u64) -> Result<()> {
        let Some(session) = message["params"]["sessionId"].as_str().map(str::to_owned) else {
            return Ok(());
        };
        if prompt_of(message).is_none() || self.told.has_history(agent, &session) {
            return Ok(());
        }
        let Some(follows) = self.follows(agent, &session)? else {
            return Ok(());
        };
        #[expect(clippy::cast_possible_truncation, reason = "no context is that long")]
        let half = (size / 2) as usize * CHARACTERS_PER_TOKEN as usize;
        let room = half.saturating_sub(asides::HISTORY.block("").chars().count());
        match store.carried(&follows, room)? {
            Some(text) => {
                asides::HISTORY.add(message, &text);
                self.told.send_history((agent.to_owned(), message["id"].to_string()), session);
                Ok(())
            }
            None => self.forget_follows(agent, &session),
        }
    }

    pub(super) fn follows(&self, agent: &str, session: &str) -> Result<Option<Vec<Chat>>> {
        let text: Option<String> = self.work.read(|database| {
            let find = "SELECT follows FROM clown_follows WHERE agent = ? AND session = ?";
            Ok(database.query_row(find, [agent, session], |row| row.get(0)).optional()?)
        })?;
        Ok(text.map(|text| serde_json::from_str(&text)).transpose()?)
    }

    pub(super) fn forget_follows(&self, agent: &str, session: &str) -> Result<()> {
        self.work.change(&CLOWNS, |change| {
            change.execute("DELETE FROM clown_follows WHERE agent = ? AND session = ?", [agent, session])?;
            Ok(())
        })
    }

    /// The last size that this agent told for this model.
    pub fn context_size(&self, agent: &str, model: &str) -> Result<Option<u64>> {
        self.work.read(|database| {
            let find = "SELECT size FROM context_sizes WHERE agent = ? AND model = ?";
            let size = database.query_row(find, [agent, model], |row| row.get::<_, i64>(0)).optional()?;
            Ok(size.map(i64::unsigned_abs))
        })
    }

    pub fn keep_context_size(&self, agent: &str, model: &str, size: u64) -> Result<()> {
        if self.context_size(agent, model)? == Some(size) {
            return Ok(());
        }
        self.work.change(&CLOWNS, |change| {
            change.execute(
                "INSERT INTO context_sizes (agent, model, size) VALUES (?, ?, ?)
                 ON CONFLICT DO UPDATE SET size = excluded.size",
                params![agent, model, size.cast_signed()],
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests;
