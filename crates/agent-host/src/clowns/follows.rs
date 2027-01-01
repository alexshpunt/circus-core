//! A chat can change its agent, that of a clown too. A new agent goes on in a session of its own, and an agent that was
//! there before in its former one. The first message there brings it what it does not know of the conversation.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use super::{CLOWNS, Clowns};
use crate::{
    asides::{self, prompt_of},
    context::CHARACTERS_PER_TOKEN,
    history::Store,
    list::{Chat, Former},
};

/// An interface names with it the former sessions of the chat, the oldest first, when it opens or resumes a session for
/// another agent. Each is a [Former]. A session that goes on is in the list itself, and it gets what came after it.
pub const FOLLOWS: &str = "app.circus/follows";
/// The size of a context if nobody knows it. The smallest of the models that the agents have by default is larger.
pub const UNKNOWN_SIZE: u64 = 128_000;
/// Codex refuses a message with more than 2^20 characters, and the user wrote a part of it.
const MAX_CHARS: usize = 900_000;

/// `clown_follows` has the sessions that still need the conversation, of all chats. `context_sizes` has the last size that an agent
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
        let own = Chat { agent: agent.to_owned(), session: session.clone() };
        let known = follows.iter().rposition(|former| former.chat == own).map_or(0, |last| last + 1);
        let aside = if known > 0 { asides::MEANTIME } else { asides::HISTORY };
        let room = half.min(MAX_CHARS).saturating_sub(aside.block("").chars().count());
        match store.carried(&follows, known, room)? {
            Some(text) => {
                aside.add(message, &text);
                self.told.send_history((agent.to_owned(), message["id"].to_string()), session);
                Ok(())
            }
            None => self.forget_follows(agent, &session),
        }
    }

    /// The agent goes on with a session that it had in the chat before. `params` are the ones of the request.
    pub fn resumes(&self, agent: &str, session: &str, params: &Value) -> Result<()> {
        let follows = follows_in(params);
        if follows.is_empty() {
            return Ok(());
        }
        self.work.change(&CLOWNS, |change| owe(change, agent, session, &follows))
    }

    pub(super) fn follows(&self, agent: &str, session: &str) -> Result<Option<Vec<Former>>> {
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

/// A wrong list counts as none: the session opens without the past.
pub(super) fn follows_in(params: &Value) -> Vec<Former> {
    serde_json::from_value(params["_meta"][FOLLOWS].clone()).unwrap_or_default()
}

pub(super) fn owe(database: &Connection, agent: &str, session: &str, follows: &[Former]) -> Result<()> {
    database.execute(
        "INSERT OR REPLACE INTO clown_follows (agent, session, follows) VALUES (?, ?, ?)",
        params![agent, session, serde_json::to_string(follows)?],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
