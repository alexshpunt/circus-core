//! A fork has only its own items, and a link to the last item that it shares with its source. So a source that has many
//! forks is in the file once. An agent can give the shared messages other IDs in the fork. There they keep the ones of the
//! source, but the cursors must be the ones of the fork, because the agent takes no others.

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::{
    item::{Anchor, Item, Role, is_cursor},
    pictures,
    rewind::cursor_key,
    store::{Conversation, item_of, read},
    told::Outline,
};

/// `last` is an item of `source` itself, never one that the source shares with its own source.
pub const FORKS_TABLES: &str = "
    CREATE TABLE IF NOT EXISTS forks (
        agent TEXT NOT NULL,
        session TEXT NOT NULL,
        source TEXT NOT NULL,
        last TEXT NOT NULL,
        PRIMARY KEY (agent, session)
    ) STRICT;
    CREATE INDEX IF NOT EXISTS forks_of_a_source ON forks (agent, source);
    CREATE TABLE IF NOT EXISTS fork_cursors (
        agent TEXT NOT NULL,
        session TEXT NOT NULL,
        key TEXT NOT NULL,
        anchor TEXT NOT NULL,
        item TEXT NOT NULL,
        PRIMARY KEY (agent, session, key)
    ) STRICT;
";

/// The items of one session that belong to a conversation.
#[derive(Debug)]
pub struct Part {
    pub session: String,
    /// The position of the last one.
    pub until: i64,
}

/// A place in the parts of a conversation: right before the item at this position.
#[derive(Clone, Copy, Debug)]
pub struct Spot {
    pub part: usize,
    pub position: i64,
}

impl Spot {
    pub const END: Self = Self { part: 0, position: i64::MAX };

    /// The first position of this part that is not before the spot. An older part is before it as a whole.
    pub fn end_in(self, part: usize) -> i64 {
        if part == self.part { self.position } else { i64::MAX }
    }
}

/// The last item that a fork shares with its source.
#[derive(Clone, Debug, PartialEq)]
pub struct Last {
    pub session: String,
    pub key: String,
}

/// The parts of a conversation. The first one is its own, and the last one has its start.
pub fn parts(database: &Connection, of: Conversation) -> Result<Vec<Part>> {
    let mut query = database.prepare_cached(
        "SELECT source, position FROM forks JOIN items
            ON items.agent = forks.agent AND items.session = forks.source AND items.key = forks.last
        WHERE forks.agent = ? AND forks.session = ?",
    )?;
    let mut parts = vec![Part { session: of.session.to_owned(), until: i64::MAX }];
    loop {
        let session = &parts[parts.len() - 1].session;
        let source = query
            .query_row(params![of.agent, session], |row| Ok(Part { session: row.get(0)?, until: row.get(1)? }))
            .optional()?;
        match source {
            Some(source) => parts.push(source),
            None => return Ok(parts),
        }
    }
}

/// The cursors that the agent offers in the shared part, by the keys of the items next to them.
pub fn cursors(database: &Connection, of: Conversation) -> Result<HashMap<String, Vec<Item>>> {
    let mut query = database
        .prepare_cached("SELECT anchor, key, item FROM fork_cursors WHERE agent = ? AND session = ? ORDER BY rowid")?;
    let mut rows = query.query(params![of.agent, of.session])?;
    let mut cursors: HashMap<_, Vec<_>> = HashMap::new();
    while let Some(row) = rows.next()? {
        cursors.entry(row.get(0)?).or_default().push(read(row.get(1)?, &row.get::<_, String>(2)?)?);
    }
    Ok(cursors)
}

pub fn put_cursor(change: &Transaction, of: Conversation, anchor: &str, cursor: &Item) -> Result<()> {
    change
        .prepare_cached(
            "INSERT INTO fork_cursors (agent, session, key, anchor, item) VALUES (?, ?, ?, ?, ?)
            ON CONFLICT DO UPDATE SET anchor = excluded.anchor, item = excluded.item",
        )?
        .execute(params![of.agent, of.session, cursor.key, anchor, cursor.update.to_string()])?;
    Ok(())
}

pub fn delete_cursor(change: &Transaction, of: Conversation, key: &str) -> Result<()> {
    change
        .prepare_cached("DELETE FROM fork_cursors WHERE agent = ? AND session = ? AND key = ?")?
        .execute(params![of.agent, of.session, key])?;
    Ok(())
}

/// The key of the item next to a cursor of the shared part. The stored cursor names the same one.
pub fn anchor_of(database: &Connection, of: Conversation, cursor: &str) -> Result<Option<String>> {
    let mut query =
        database.prepare_cached("SELECT anchor FROM fork_cursors WHERE agent = ? AND session = ? AND key = ?")?;
    Ok(query.query_row(params![of.agent, of.session, cursor], |row| row.get(0)).optional()?)
}

/// Where the item with this key is.
pub fn spot_of(database: &Connection, of: Conversation, parts: &[Part], key: &str) -> Result<Option<Spot>> {
    if let Some(anchor) = anchor_of(database, of, key)? {
        let next = |spot: Spot| Spot { position: spot.position + 1, ..spot };
        return Ok(spot_of(database, of, parts, &anchor)?.map(next));
    }
    // The cursors of a source are none of the fork.
    let parts = if is_cursor(key) { &parts[..1] } else { parts };
    let mut query = database
        .prepare_cached("SELECT position FROM items WHERE agent = ? AND session = ? AND key = ? AND position <= ?")?;
    for (part, Part { session, until }) in parts.iter().enumerate() {
        let position = query.query_row(params![of.agent, session, key, until], |row| row.get(0)).optional()?;
        if let Some(position) = position {
            return Ok(Some(Spot { part, position }));
        }
    }
    Ok(None)
}

pub fn find(database: &Connection, of: Conversation, key: &str) -> Result<Option<Item>> {
    let cursor: Option<String> = database
        .prepare_cached("SELECT item FROM fork_cursors WHERE agent = ? AND session = ? AND key = ?")?
        .query_row(params![of.agent, of.session, key], |row| row.get(0))
        .optional()?;
    if let Some(text) = cursor {
        return read(key.to_owned(), &text).map(Some);
    }
    let parts = parts(database, of)?;
    let Some(Spot { part, .. }) = spot_of(database, of, &parts, key)? else {
        return Ok(None);
    };
    item_of(database, Conversation { session: &parts[part].session, ..of }, key)
}

/// The last item before the spot that a fork can share.
pub fn last_before(database: &Connection, of: Conversation, parts: &[Part], spot: Spot) -> Result<Option<Last>> {
    let mut query = database.prepare_cached(
        "SELECT key FROM items
        WHERE agent = ? AND session = ? AND position <= ? AND position < ? AND key NOT GLOB 'cursorId/*'
        ORDER BY position DESC LIMIT 1",
    )?;
    for (part, Part { session, until }) in parts.iter().enumerate().skip(spot.part) {
        let key = query.query_row(params![of.agent, session, until, spot.end_in(part)], |row| row.get(0)).optional()?;
        if let Some(key) = key {
            return Ok(Some(Last { session: session.clone(), key }));
        }
    }
    Ok(None)
}

/// What a fork of the conversation shares with it: everything up to the cursor, or everything that is settled. What
/// changes at this moment can be different in the fork. Nothing if the cursor is not here or if nothing is before it.
pub fn last_shared(
    database: &Connection,
    of: Conversation,
    cursor: Option<&str>,
    is_working: bool,
) -> Result<Option<Last>> {
    let parts = parts(database, of)?;
    let spot = match cursor {
        Some(cursor) => {
            let Some(Anchor { key, is_before }) =
                find(database, of, &cursor_key(cursor))?.and_then(|cursor| cursor.anchor())
            else {
                return Ok(None);
            };
            let Some(spot) = spot_of(database, of, &parts, &key)? else {
                return Ok(None);
            };
            if is_before { spot } else { Spot { position: spot.position + 1, ..spot } }
        }
        None => settled_end(database, of, is_working)?,
    };
    last_before(database, of, &parts, spot)
}

/// The place before the first call of the last turn that has no result. The text that the agent writes now is not
/// complete too. A turn of a source before this conversation is over.
fn settled_end(database: &Connection, of: Conversation, is_working: bool) -> Result<Spot> {
    let mut query = database.prepare_cached(
        "SELECT position, key, item FROM items
        WHERE agent = ? AND session = ? AND key NOT GLOB 'cursorId/*'
        ORDER BY position DESC",
    )?;
    let mut rows = query.query(params![of.agent, of.session])?;
    let mut end = Spot::END;
    let mut is_last = true;
    while let Some(row) = rows.next()? {
        let item = read(row.get(1)?, &row.get::<_, String>(2)?)?;
        if item.role() == Role::Request {
            break;
        }
        let is_open = if item.is_call() { !item.has_ended() } else { is_working && is_last };
        if is_open {
            end.position = row.get(0)?;
        }
        is_last = false;
    }
    Ok(end)
}

/// A session that has items or a source already stays as it is.
pub fn link(change: &Transaction, of: Conversation, last: &Last) -> Result<()> {
    change.execute(
        "INSERT INTO forks (agent, session, source, last)
        SELECT ?1, ?2, ?3, ?4
        WHERE ?2 != ?3 AND NOT EXISTS (SELECT 1 FROM items WHERE agent = ?1 AND session = ?2)
        ON CONFLICT DO NOTHING",
        params![of.agent, of.session, last.session, last.key],
    )?;
    Ok(())
}

/// Without a last item, the conversation has everything itself.
pub fn set_last(change: &Transaction, of: Conversation, last: Option<&Last>) -> Result<()> {
    match last {
        Some(last) => change.execute(
            "UPDATE forks SET source = ?3, last = ?4 WHERE agent = ?1 AND session = ?2",
            params![of.agent, of.session, last.session, last.key],
        )?,
        None => change.execute("DELETE FROM forks WHERE agent = ? AND session = ?", params![of.agent, of.session])?,
    };
    Ok(())
}

/// The items of the sources, the oldest first, with their places. They have no cursors.
pub fn shared(database: &Connection, of: Conversation, parts: &[Part]) -> Result<Vec<(Outline, Spot)>> {
    let mut query = database.prepare_cached(
        "SELECT key, item, position FROM items
        WHERE agent = ? AND session = ? AND position <= ? AND key NOT GLOB 'cursorId/*'
        ORDER BY position",
    )?;
    let mut items = Vec::new();
    for (part, Part { session, until }) in parts.iter().enumerate().skip(1).rev() {
        let mut rows = query.query(params![of.agent, session, until])?;
        while let Some(row) = rows.next()? {
            let item = read(row.get(0)?, &row.get::<_, String>(1)?)?;
            items.push((Outline::of(&item), Spot { part, position: row.get(2)? }));
        }
    }
    Ok(items)
}

/// Gives the fork the shared items from this spot on as its own, before the ones that it has.
pub fn take_over(change: &Transaction, of: Conversation, from: Spot) -> Result<()> {
    let parts = parts(change, of)?;
    for (part, Part { session, until }) in parts.iter().enumerate().take(from.part + 1).skip(1) {
        let start = if part == from.part { from.position } else { i64::MIN };
        change
            .prepare_cached(
                "INSERT INTO items (agent, session, key, item, position)
                SELECT agent, ?2, key, item, position - ?5 - 1 + (
                    SELECT COALESCE(MIN(position), 1) FROM items WHERE agent = ?1 AND session = ?2
                )
                FROM items
                WHERE agent = ?1 AND session = ?3 AND position BETWEEN ?4 AND ?5 AND key NOT GLOB 'cursorId/*'
                ON CONFLICT DO NOTHING",
            )?
            .execute(params![of.agent, of.session, session, start, until])?;
    }
    pictures::look_again(change, of)?;
    set_last(change, of, last_before(change, of, &parts, from)?.as_ref())
}

/// The forks keep the items from this position on, which the conversation loses now.
pub fn save_forks(change: &Transaction, of: Conversation, from: i64) -> Result<()> {
    let forks: Vec<String> = {
        let mut query = change.prepare_cached(
            "SELECT forks.session FROM forks JOIN items
                ON items.agent = forks.agent AND items.session = forks.source AND items.key = forks.last
            WHERE forks.agent = ? AND forks.source = ? AND position >= ?",
        )?;
        let rows = query.query_map(params![of.agent, of.session, from], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for fork in forks {
        take_over(change, Conversation { session: &fork, ..of }, Spot { part: 1, position: from })?;
    }
    Ok(())
}
