//! What the conversation of a session knows of a text of Circus that can change. Some agents keep the instructions that a
//! conversation began with, and some take none. So the agent gets a new text with the next message.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{
    asides::{Aside, prompt_of},
    work::{Topic, Work},
};

/// The columns of its table. `began` is the mark of the text that the agent itself has for the conversation, and `told`
/// the mark of the last one that came with a message.
macro_rules! told_table {
    ($name:literal) => {
        concat!(
            "CREATE TABLE ",
            $name,
            " (
    agent TEXT NOT NULL,
    session TEXT NOT NULL,
    began TEXT,
    told TEXT,
    PRIMARY KEY (agent, session)
) STRICT;"
        )
    };
}
pub(crate) use told_table;

/// `T` is what the owner of the text has to know about a new session when the agent has named it.
pub struct Told<T> {
    work: Arc<Work>,
    topic: &'static Topic,
    /// See [`told_table`].
    table: &'static str,
    aside: Aside,
    /// The messages that the agent did not answer yet, by the agent and the ID of the request.
    sent: Mutex<HashMap<(String, String), Sent<T>>>,
}

enum Sent<T> {
    /// It opens a new session.
    Opening(Opening<T>),
    /// It has a new text for this session.
    News { session: String, mark: String },
}

/// How a session begins.
#[derive(Default)]
pub struct Opening<T> {
    /// The session that a fork copies.
    pub source: Option<String>,
    /// The mark of the text that the agent takes.
    pub began: Option<String>,
    pub own: T,
}

/// A text for a message, and the mark of what the conversation knows after it.
pub struct News {
    pub text: String,
    pub mark: String,
}

impl<T> Told<T> {
    pub fn new(work: Arc<Work>, topic: &'static Topic, table: &'static str, aside: Aside) -> Self {
        Self { work, topic, table, aside, sent: Mutex::default() }
    }

    fn sent(&self) -> MutexGuard<'_, HashMap<(String, String), Sent<T>>> {
        self.sent.lock().expect("no code panics while it holds the messages")
    }

    /// The answer to this request has the name of the new session.
    pub fn opens(&self, agent: &str, request: &Value, opening: Opening<T>) {
        self.sent().insert((agent.to_owned(), request.to_string()), Sent::Opening(opening));
    }

    /// The agent has this session with this text now.
    pub fn opened(&self, agent: &str, session: &str, Opening { source, began, .. }: &Opening<T>) -> Result<()> {
        let source = source.as_deref().filter(|source| *source != session);
        if source.is_none() && began.is_none() {
            return Ok(());
        }
        let table = self.table;
        self.work.change(self.topic, |change| {
            if let Some(source) = source {
                change.execute(
                    &format!(
                        "INSERT INTO {table} (agent, session, began, told)
                         SELECT agent, ?2, began, told FROM {table} WHERE agent = ?1 AND session = ?3
                         ON CONFLICT DO NOTHING"
                    ),
                    params![agent, session, source],
                )?;
            }
            if began.is_some() {
                change.execute(
                    &format!(
                        "INSERT INTO {table} (agent, session, began) VALUES (?, ?, ?)
                         ON CONFLICT DO UPDATE SET began = excluded.began"
                    ),
                    params![agent, session, began],
                )?;
            }
            Ok(())
        })
    }

    /// Adds the text to a message for a conversation that has another one. `news` gets the mark of what it knows.
    pub fn add_news(
        &self,
        agent: &str,
        session: &str,
        message: &mut Value,
        news: impl FnOnce(Option<&str>) -> Result<Option<News>>,
    ) -> Result<()> {
        if prompt_of(message).is_none() {
            return Ok(());
        }
        let known = self.work.read(|database| self.known(database, agent, session))?;
        if let Some(News { text, mark }) = news(known.as_deref())? {
            self.aside.add(message, &text);
            let request = (agent.to_owned(), message["id"].to_string());
            self.sent().insert(request, Sent::News { session: session.to_owned(), mark });
        }
        Ok(())
    }

    /// Hears each answer of an agent, and returns the new session if it opened one. After an error, the next message of the
    /// user has the text again.
    pub fn hear(&self, agent: &str, message: &Value) -> Result<Option<(String, Opening<T>)>> {
        if message.get("method").is_some() {
            return Ok(None);
        }
        let sent = self.sent().remove(&(agent.to_owned(), message["id"].to_string()));
        match sent.filter(|_| message.get("error").is_none()) {
            Some(Sent::Opening(opening)) => {
                let Some(session) = message["result"]["sessionId"].as_str() else { return Ok(None) };
                self.opened(agent, session, &opening)?;
                Ok(Some((session.to_owned(), opening)))
            }
            Some(Sent::News { session, mark }) => self.work.change(self.topic, |change| {
                let table = self.table;
                change.execute(
                    &format!(
                        "INSERT INTO {table} (agent, session, told) VALUES (?, ?, ?)
                         ON CONFLICT DO UPDATE SET told = excluded.told"
                    ),
                    params![agent, session, mark],
                )?;
                Ok(None)
            }),
            None => Ok(None),
        }
    }

    /// A compaction can take the messages with the text out of the conversation.
    pub fn compacted(&self, agent: &str, session: &str) -> Result<()> {
        self.work.change(self.topic, |change| {
            let forget = format!("UPDATE {} SET told = NULL WHERE agent = ? AND session = ?", self.table);
            change.execute(&forget, [agent, session])?;
            Ok(())
        })
    }

    /// Nobody writes into this session any more.
    pub fn forget_session(&self, agent: &str, session: &str) -> Result<()> {
        self.work.change(self.topic, |change| {
            let forget = format!("DELETE FROM {} WHERE agent = ? AND session = ?", self.table);
            change.execute(&forget, [agent, session])?;
            Ok(())
        })
    }

    /// The mark of the text that the conversation has now.
    pub fn known(&self, database: &Connection, agent: &str, session: &str) -> Result<Option<String>> {
        let find = format!("SELECT coalesce(told, began) FROM {} WHERE agent = ? AND session = ?", self.table);
        Ok(database.query_row(&find, [agent, session], |row| row.get(0)).optional()?.flatten())
    }
}

pub fn mark(text: &str) -> String {
    format!("{:x}", Sha256::digest(text))
}
