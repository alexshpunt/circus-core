//! Reads a step with the steps around it, for the agents. They do not get whole pages, because a step can be long.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use super::{
    Store,
    item::Item,
    search::{Writer, output_of, writer_of},
    store::{Conversation, core_messages, read},
};
use crate::convert::meta::TIME;

/// The items that an agent can name. The others, such as a cursor, show nothing.
const NAMED: &str = "(key GLOB 'messageId/*' OR key GLOB 'toolCallId/*' OR key GLOB 'compactionId/*')";

/// What an agent sees of a message, a call or a compaction.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub id: String,
    pub from: Writer,
    /// Only a call has one.
    pub title: Option<String>,
    /// What the agent gave to the tool.
    pub input: Value,
    pub text: String,
    pub failed: bool,
    /// Nothing if the agent did not tell it.
    pub time: Value,
}

pub struct Around {
    pub before: Vec<Step>,
    pub step: Step,
    pub after: Vec<Step>,
}

impl Store {
    /// All conversations of the file, also those that no window shows.
    pub fn conversations(&self) -> Result<Vec<(String, String)>> {
        let database = self.reader()?;
        // One jump in the index for each conversation. DISTINCT reads the keys of all items.
        let mut query = database.prepare(
            "SELECT agent, session FROM items WHERE (agent, session) > (?, ?) ORDER BY agent, session LIMIT 1",
        )?;
        let mut found = Vec::new();
        let mut last = (String::new(), String::new());
        while let Some(next) =
            query.query_row(params![last.0, last.1], |row| Ok((row.get(0)?, row.get(1)?))).optional()?
        {
            found.push(next);
            last.clone_from(found.last().expect("it has the new one"));
        }
        Ok(found)
    }

    /// The first words of the user. They name a chat that has no title any more.
    pub fn first_request(&self, of: Conversation) -> Result<Option<String>> {
        let database = self.reader()?;
        let from_core = core_messages(&database, of)?;
        let mut query = database.prepare(
            "SELECT key, item FROM items WHERE agent = ? AND session = ? AND key GLOB 'messageId/*' ORDER BY position",
        )?;
        let mut rows = query.query(params![of.agent, of.session])?;
        while let Some(row) = rows.next()? {
            let item = read(row.get(0)?, &row.get::<_, String>(1)?)?;
            if writer_of(&item, &from_core) == Writer::User {
                return Ok(Some(item.text()));
            }
        }
        Ok(None)
    }

    /// The step with this ID of the agent, and so many steps before and after it. Nothing if it is not there.
    pub fn around(&self, of: Conversation, id: &str, before: usize, after: usize) -> Result<Option<Around>> {
        let database = self.reader()?;
        let mut find = database.prepare(
            "SELECT position, key, item FROM items WHERE agent = ?1 AND session = ?2
            AND key IN ('messageId/' || ?3, 'toolCallId/' || ?3, 'compactionId/' || ?3)",
        )?;
        let found: Option<(i64, String, String)> = find
            .query_row(params![of.agent, of.session, id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .optional()?;
        let Some((position, key, item)) = found else {
            return Ok(None);
        };
        let step = step_of(&database, of, &read(key, &item)?)?;
        let mut earlier = neighbors(&database, of, "position < ?", "DESC", position, before)?;
        earlier.reverse();
        let later = neighbors(&database, of, "position > ?", "ASC", position, after)?;
        Ok(Some(Around { before: earlier, step, after: later }))
    }
}

fn neighbors(
    database: &Connection,
    of: Conversation,
    side: &str,
    order: &str,
    position: i64,
    count: usize,
) -> Result<Vec<Step>> {
    let mut query = database.prepare(&format!(
        "SELECT key, item FROM items WHERE agent = ? AND session = ? AND {side} AND {NAMED} ORDER BY position {order}"
    ))?;
    let mut rows = query.query(params![of.agent, of.session, position])?;
    let mut steps = Vec::new();
    while steps.len() < count
        && let Some(row) = rows.next()?
    {
        let step = step_of(database, of, &read(row.get(0)?, &row.get::<_, String>(1)?)?)?;
        // A thought can be empty when its agent hides it.
        if step.title.is_some() || !step.text.trim().is_empty() {
            steps.push(step);
        }
    }
    Ok(steps)
}

fn step_of(database: &Connection, of: Conversation, item: &Item) -> Result<Step> {
    let mut text = if item.is_compaction() { item.summary() } else { item.text() };
    for terminal in item.terminals() {
        text.push_str(&output_of(database, of, &terminal)?);
    }
    Ok(Step {
        id: item.id().to_owned(),
        from: writer_of(item, &core_messages(database, of)?),
        title: item.title().map(str::to_owned),
        input: item.update["rawInput"].clone(),
        text,
        failed: item.has_failed(),
        time: item.update["_meta"][TIME].clone(),
    })
}
