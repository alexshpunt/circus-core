//! The pictures in the steps of an agent are most of a history. They go away when the user closes the chat. The texts, the
//! calls and the pictures of the user stay. An agent that is opened again tells the pictures again, if it still has them.

use std::{sync::Arc, thread};

use anyhow::Result;
use rusqlite::{Connection, Transaction, TransactionBehavior, params};

use super::{
    item::Item,
    store::{Conversation, Store, item_of},
};

/// The closed conversations. With `is_clean` no step has a picture any more. Without it they still have to go: the host
/// ended too early, or an open fork reads them.
pub const PICTURES_TABLES: &str = "
    CREATE TABLE IF NOT EXISTS without_pictures (
        agent TEXT NOT NULL,
        session TEXT NOT NULL,
        is_clean INTEGER NOT NULL,
        PRIMARY KEY (agent, session)
    ) STRICT;
    CREATE TABLE IF NOT EXISTS finished_cleanups (name TEXT PRIMARY KEY) STRICT;
";
/// For the chats that an older host closed.
const OLD_CHATS: &str = "pictures of closed chats";

impl Store {
    /// The user closed the conversation for good. [`Self::empty_pictures`] does the work.
    pub fn let_pictures_go(&self, of: Conversation) -> Result<()> {
        let mut database = self.database();
        let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let_go(&change, of)?;
        Ok(change.commit()?)
    }

    /// Does the same once for all conversations that were closed before the host knew this table. No one wrote down which
    /// ones the user closed, so these are all that are not open.
    pub fn let_old_pictures_go(&self, is_open: impl Fn(Conversation) -> bool) -> Result<()> {
        let mut database = self.database();
        let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if change.execute("INSERT INTO finished_cleanups VALUES (?) ON CONFLICT DO NOTHING", [OLD_CHATS])? == 0 {
            return Ok(());
        }
        let stored: Vec<(String, String)> = {
            let mut query = change.prepare("SELECT DISTINCT agent, session FROM items")?;
            let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for of in stored.iter().map(|(agent, session)| Conversation { agent, session }).filter(|of| !is_open(*of)) {
            let_go(&change, of)?;
        }
        Ok(change.commit()?)
    }

    /// Removes the pictures of all closed conversations that still have some. It takes the store only for a moment at a
    /// time, because the other chats go on.
    pub fn empty_pictures(&self) -> Result<()> {
        let waiting: Vec<(String, String)> = {
            let database = self.database();
            let mut query = database.prepare("SELECT agent, session FROM without_pictures WHERE NOT is_clean")?;
            let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for (agent, session) in &waiting {
            let of = Conversation { agent, session };
            if !has_open_fork(&self.database(), of)? {
                self.empty_pictures_of(of)?;
            }
        }
        Ok(())
    }

    /// The caller does not wait for a long chat. If the process ends first, the next host goes on.
    pub fn empty_pictures_soon(self: &Arc<Self>) {
        let store = self.clone();
        thread::spawn(move || {
            if let Err(error) = store.empty_pictures() {
                eprintln!("The pictures of a closed chat are still in the history: {error:#}");
            }
        });
    }

    fn empty_pictures_of(&self, of: Conversation) -> Result<()> {
        for key in steps_with_pictures(&self.reader()?, of)? {
            let mut database = self.database();
            let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !is_without_pictures(&change, of)? {
                // The user opened it again meanwhile.
                return Ok(());
            }
            if let Some(mut item) = item_of(&change, of, &key)? {
                item.drop_pictures();
                change
                    .prepare_cached("UPDATE items SET item = ?4 WHERE agent = ?1 AND session = ?2 AND key = ?3")?
                    .execute(params![of.agent, of.session, key, item.update.to_string()])?;
            }
            change.commit()?;
        }
        let mut database = self.database();
        let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let is_closed = change.execute(
            "UPDATE without_pictures SET is_clean = 1 WHERE agent = ? AND session = ?",
            params![of.agent, of.session],
        )? > 0;
        if is_closed {
            // The next replay must compare all items, because the agent can bring the pictures back.
            change
                .execute("DELETE FROM cursor_marks WHERE agent = ? AND session = ?", params![of.agent, of.session])?;
        }
        Ok(change.commit()?)
    }
}

pub fn let_go(change: &Transaction, of: Conversation) -> Result<()> {
    change
        .prepare_cached(
            "INSERT INTO without_pictures (agent, session, is_clean) VALUES (?, ?, 0) ON CONFLICT DO NOTHING",
        )?
        .execute(params![of.agent, of.session])?;
    Ok(())
}

/// The conversation is open again, so its pictures stay from now on.
pub fn keep(database: &Connection, of: Conversation) -> Result<()> {
    database.execute("DELETE FROM without_pictures WHERE agent = ? AND session = ?", params![of.agent, of.session])?;
    Ok(())
}

/// A conversation got items of another one, which can have pictures.
pub fn look_again(change: &Transaction, of: Conversation) -> Result<()> {
    change
        .prepare_cached("UPDATE without_pictures SET is_clean = 0 WHERE agent = ? AND session = ?")?
        .execute(params![of.agent, of.session])?;
    Ok(())
}

/// The item as the file keeps it. An agent can still tell a picture after the close. An open fork can read it, so it stays
/// until the fork closes too.
pub fn text_of(database: &Connection, of: Conversation, item: &Item) -> Result<String> {
    let text = item.update.to_string();
    if item.is_call() && text.contains(PICTURE) && is_without_pictures(database, of)? && !has_open_fork(database, of)? {
        let mut item = item.clone();
        item.drop_pictures();
        return Ok(item.update.to_string());
    }
    Ok(text)
}

fn is_without_pictures(database: &Connection, of: Conversation) -> Result<bool> {
    let mut query = database.prepare_cached("SELECT 1 FROM without_pictures WHERE agent = ? AND session = ?")?;
    Ok(query.exists(params![of.agent, of.session])?)
}

/// Each picture in the JSON of an item has this text.
const PICTURE: &str = r#""type":"image""#;

/// Reads all steps of the conversation, so it needs a connection of its own.
fn steps_with_pictures(reader: &Connection, of: Conversation) -> Result<Vec<String>> {
    // The keys of the calls are next to each other in the index.
    let mut query = reader.prepare(
        "SELECT key FROM items
        WHERE agent = ? AND session = ? AND key >= 'toolCallId/' AND key < 'toolCallId0' AND instr(item, ?) > 0",
    )?;
    let keys = query.query_map(params![of.agent, of.session, PICTURE], |row| row.get(0))?;
    Ok(keys.collect::<rusqlite::Result<_>>()?)
}

/// Also a fork of a fork, because it reads the items of all its sources.
fn has_open_fork(database: &Connection, of: Conversation) -> Result<bool> {
    let mut query = database.prepare_cached(
        "WITH RECURSIVE below(session) AS (
            SELECT session FROM forks WHERE agent = ?1 AND source = ?2
            UNION
            SELECT forks.session FROM forks JOIN below ON forks.source = below.session WHERE forks.agent = ?1
        )
        SELECT 1 FROM below
        WHERE NOT EXISTS (SELECT 1 FROM without_pictures WHERE agent = ?1 AND session = below.session)",
    )?;
    Ok(query.exists(params![of.agent, of.session])?)
}
