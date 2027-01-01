//! The file with the conversations. It belongs to the machine with the project, as the agents do.

use std::{
    collections::BTreeMap,
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    delete,
    forks::{self, FORKS_TABLES, Last, Part, Spot},
    index,
    item::{Item, Role, is_cursor},
    merge::{Place, merge, tell_again},
    pictures::{self, PICTURES_TABLES},
    prompts,
    rewind::{cursor_key, removed},
    told::{Outline, Told},
    unused,
};
use crate::{convert::meta::TIME, name::Name};

const VERSION: u32 = 1;
const TABLES: &str = "
    CREATE TABLE items (
        agent TEXT NOT NULL,
        session TEXT NOT NULL,
        key TEXT NOT NULL,
        position INTEGER NOT NULL,
        item TEXT NOT NULL,
        PRIMARY KEY (agent, session, key)
    ) STRICT;
    CREATE INDEX items_in_order ON items (agent, session, position);
";
/// A host from before the extensions can use the file with it too, so the version stays.
const ENTRIES_TABLE: &str = "
    CREATE TABLE IF NOT EXISTS entries (
        agent TEXT NOT NULL,
        session TEXT NOT NULL,
        id TEXT NOT NULL,
        entry TEXT NOT NULL,
        PRIMARY KEY (agent, session, id)
    ) STRICT;
";
/// The items up to the mark are the same as the ones of the agent, and the agent does not change them any more. So a
/// replay needs only the part after it. A host that does not know the table leaves an older mark, which is true too.
/// A change of how we translate the stored entries of an agent must give the table a new name, or old items stay as they
/// are. The table `marks` is from the time before the cursors after answers. An older host can still use it.
const MARKS_TABLE: &str = "
    CREATE TABLE IF NOT EXISTS cursor_marks (
        agent TEXT NOT NULL,
        session TEXT NOT NULL,
        key TEXT NOT NULL,
        PRIMARY KEY (agent, session)
    ) STRICT;
";
/// The messages that Core wrote and not the user, by their words: no agent tells later who wrote a message.
const CORE_MESSAGES_TABLE: &str = "
    CREATE TABLE IF NOT EXISTS core_messages (
        agent TEXT NOT NULL,
        session TEXT NOT NULL,
        text TEXT NOT NULL,
        PRIMARY KEY (agent, session, text)
    ) STRICT;
";
/// What the voice messages say. An agent that does not hear got only the text, so it cannot tell the recording again.
const TRANSCRIPTS_TABLE: &str = "
    CREATE TABLE IF NOT EXISTS transcripts (
        agent TEXT NOT NULL,
        session TEXT NOT NULL,
        recording TEXT NOT NULL,
        transcript TEXT NOT NULL,
        PRIMARY KEY (agent, session, recording)
    ) STRICT;
";
/// The chats that the user deleted, and the helpers that their owners closed. A row stays, because nothing else tells
/// later that the conversation was closed.
const CLOSED_TABLE: &str = "
    CREATE TABLE IF NOT EXISTS closed (
        agent TEXT NOT NULL,
        session TEXT NOT NULL,
        time TEXT NOT NULL,
        PRIMARY KEY (agent, session)
    ) STRICT;
";
/// What a closed chat was, as JSON. The keeper and the windows forget it, and the search of the user still shows the chat.
/// A chat that an older host closed has no row.
const CLOSED_CHATS_TABLE: &str = "
    CREATE TABLE IF NOT EXISTS closed_chats (
        agent TEXT NOT NULL,
        session TEXT NOT NULL,
        about TEXT NOT NULL,
        PRIMARY KEY (agent, session)
    ) STRICT;
";
/// The chats whose agents finished the task of their user, until the next message of the user.
const DONE_TABLE: &str = "
    CREATE TABLE IF NOT EXISTS done (
        agent TEXT NOT NULL,
        session TEXT NOT NULL,
        time TEXT NOT NULL,
        PRIMARY KEY (agent, session)
    ) STRICT;
";
/// The messages of the user that wait in the host, for the next host. See `crate::outbox`.
const WAITING_TABLE: &str = "
    CREATE TABLE IF NOT EXISTS waiting (
        agent TEXT NOT NULL,
        session TEXT NOT NULL,
        machine_start TEXT NOT NULL,
        content TEXT NOT NULL,
        PRIMARY KEY (agent, session)
    ) STRICT;
";
/// How long a chat stays in the lists of the closed and of the done ones.
const KEEP_LISTED: &str = "-1 year";
/// Another host can write for a moment while one ends and the next one starts.
pub(super) const WAIT_FOR_LOCK: Duration = Duration::from_secs(5);

/// A page is long enough to fill several screens, and it begins with a message of the user.
const PAGE_ITEMS: usize = 100;
/// An agent can work for hours without a message of the user.
const MAX_PAGE_ITEMS: usize = 1500;

/// One conversation of the file.
#[derive(Clone, Copy, Debug)]
pub struct Conversation<'a> {
    pub agent: &'a str,
    pub session: &'a str,
}

/// What a chat was when its owner closed it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct About {
    pub title: Option<String>,
    pub folder: Option<String>,
    pub owner: Option<Owner>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Owner {
    pub agent: String,
    pub session: String,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct ClosedChat {
    pub agent: String,
    pub session: String,
    pub time: String,
    #[serde(flatten)]
    pub about: About,
}

/// A part of a conversation, in its order and without the pictures of the tools.
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Page {
    pub updates: Vec<Value>,
    /// Where the older part ends. Without it, this page has the start of the conversation.
    pub before: Option<String>,
    /// The data that extensions stored in the session. Only the last part of the conversation has it.
    pub entries: Vec<Value>,
    /// Of the voice messages in the whole conversation, in their order. Only the last part has them.
    pub transcripts: Vec<Value>,
}

/// A message of a conversation without its pictures.
#[derive(Debug, PartialEq, Serialize)]
pub struct Message {
    pub from_user: bool,
    pub id: String,
    pub text: String,
    /// Nothing if the agent did not tell it.
    pub time: Value,
}

impl From<Item> for Message {
    fn from(item: Item) -> Self {
        Self {
            from_user: item.is_user_message(),
            id: item.id().to_owned(),
            text: item.text(),
            time: item.update["_meta"][TIME].clone(),
        }
    }
}

pub struct Store {
    path: PathBuf,
    database: Mutex<Connection>,
    pub(super) clearing: Mutex<()>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder).with_context(|| format!("create {}", folder.display()))?;
        }
        let database = open_database(path).with_context(|| format!("open {}", path.display()))?;
        // A host that was killed can leave a log with a deleted chat. If another host uses the file now, it stays.
        delete::empty_log(path)?;
        Ok(Self { path: path.to_owned(), database: Mutex::new(database), clearing: Mutex::default() })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// Has the file. Other files that belong to a conversation for a while can be there too.
    pub(super) fn folder(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("."))
    }

    /// Another connection that only reads.
    pub(super) fn reader(&self) -> Result<Connection> {
        Ok(Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_ONLY)?)
    }

    pub fn find(&self, of: Conversation, key: &str) -> Result<Option<Item>> {
        forks::find(&self.database(), of, key)
    }

    /// What a new fork of the conversation shares with it. `cursor` is the place of the fork, or the end.
    pub fn last_shared(&self, of: Conversation, cursor: Option<&str>, is_working: bool) -> Result<Option<Last>> {
        forks::last_shared(&self.database(), of, cursor, is_working)
    }

    /// Remembers what a new fork shares with its source.
    pub fn link(&self, fork: Conversation, last: &Last) -> Result<()> {
        let mut database = self.database();
        let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        forks::link(&change, fork, last)?;
        Ok(change.commit()?)
    }

    /// Writes what only we know about an item. A shared one is still in the source, and it is the same for all.
    pub fn save_known(&self, of: Conversation, item: &Item) -> Result<()> {
        let database = self.database();
        let parts = forks::parts(&database, of)?;
        if let Some(Spot { part, .. }) = forks::spot_of(&database, of, &parts, &item.key)? {
            let holder = Conversation { session: &parts[part].session, ..of };
            database
                .prepare_cached("UPDATE items SET item = ?4 WHERE agent = ?1 AND session = ?2 AND key = ?3")?
                .execute(params![of.agent, holder.session, item.key, pictures::text_of(&database, holder, item)?])?;
        }
        Ok(())
    }

    /// Writes items. New ones stand at the end. A shared one belongs to the source, so it stays as it is.
    pub fn save(&self, of: Conversation, items: &[Item]) -> Result<()> {
        let mut database = self.database();
        let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let parts = forks::parts(&change, of)?;
        for item in items {
            if is_cursor(&item.key)
                && let Some(anchor) = forks::anchor_of(&change, of, &item.key)?
            {
                forks::put_cursor(&change, of, &anchor, &item.clone().with_anchor(&anchor))?;
                continue;
            }
            if parts.len() > 1 && forks::spot_of(&change, of, &parts, &item.key)?.is_some_and(|spot| spot.part > 0) {
                continue;
            }
            change
                .prepare_cached(
                    "INSERT INTO items (agent, session, key, item, position)
                    VALUES (?1, ?2, ?3, ?4, (
                        SELECT COALESCE(MAX(position), 0) + 1 FROM items WHERE agent = ?1 AND session = ?2
                    ))
                    ON CONFLICT DO UPDATE SET item = excluded.item",
                )?
                .execute(params![of.agent, of.session, item.key, pictures::text_of(&change, of, item)?])?;
        }
        Ok(change.commit()?)
    }

    /// Takes a whole replay in one step. `now` is for an agent that tells the times and never changes what it stored.
    /// With it, no new item stays without a time.
    pub fn merge(&self, of: Conversation, told: &Told, now: Option<&str>) -> Result<()> {
        let mut database = self.database();
        let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        while let Some(gap) = merge_into(&change, of, told, now)? {
            forks::take_over(&change, of, gap)?;
        }
        Ok(change.commit()?)
    }

    /// Deletes what comes after the cursor. Returns the keys of the deleted items.
    pub fn rewind(&self, of: Conversation, cursor: &str) -> Result<HashSet<String>> {
        let mut database = self.database();
        let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let parts = forks::parts(&change, of)?;
        let key = cursor_key(cursor);
        let Some(anchor) = forks::find(&change, of, &key)?.and_then(|cursor| cursor.anchor()) else {
            return Ok(HashSet::new());
        };
        let Some(place) = forks::spot_of(&change, of, &parts, &anchor.key)? else {
            return Ok(HashSet::new());
        };
        let end = if anchor.is_before { place } else { Spot { position: place.position + 1, ..place } };
        // A cursor can stand before the item next to it.
        let start = match forks::spot_of(&change, of, &parts, &key)? {
            _ if place.part > 0 => i64::MIN,
            Some(cursor) => place.position.min(cursor.position),
            None => place.position,
        };
        let own = outlines_from(&change, of, start)?;
        let shared = if place.part > 0 { forks::shared(&change, of, &parts)? } else { Vec::new() };
        let cursors = forks::cursors(&change, of)?.into_values().flatten().map(|cursor| Outline::of(&cursor));
        let first_lost = own.iter().find(|(item, position)| item.anchor.is_none() && *position >= end.position);
        let first_lost = if place.part > 0 { Some(i64::MIN) } else { first_lost.map(|(_, position)| *position) };
        let items: Vec<_> = shared
            .into_iter()
            .map(|(item, _)| item)
            .chain(own.into_iter().map(|(item, _)| item))
            .chain(cursors)
            .collect();
        let Some(removed) = removed(&items, cursor) else {
            return Ok(HashSet::new());
        };
        if let Some(first_lost) = first_lost {
            forks::save_forks(&change, of, first_lost)?;
        }
        for key in &removed {
            change
                .prepare_cached("DELETE FROM items WHERE agent = ? AND session = ? AND key = ?")?
                .execute(params![of.agent, of.session, key])?;
            forks::delete_cursor(&change, of, key)?;
        }
        if place.part > 0 {
            forks::set_last(&change, of, forks::last_before(&change, of, &parts, end)?.as_ref())?;
        }
        let first = items.iter().find(|item| item.anchor.is_none() && removed.contains(&item.key));
        if let Some(time) = first.and_then(|item| item.time) {
            for entry in entries_of(&change, of)? {
                let is_later =
                    entry["timestamp"].as_str().and_then(|text| text.parse().ok()).is_some_and(|at| time <= at);
                if is_later {
                    change
                        .prepare_cached("DELETE FROM entries WHERE agent = ? AND session = ? AND id = ?")?
                        .execute(params![of.agent, of.session, entry["id"].as_str().unwrap_or_default()])?;
                }
            }
        }
        change.commit()?;
        Ok(removed)
    }

    /// Keeps the new ones. An agent can forget old entries, and it never changes one.
    pub fn keep_entries(&self, of: Conversation, entries: &[Value]) -> Result<()> {
        let mut database = self.database();
        let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for entry in entries {
            change
                .prepare_cached(
                    "INSERT INTO entries (agent, session, id, entry) VALUES (?, ?, ?, ?)
                    ON CONFLICT DO NOTHING",
                )?
                .execute(params![of.agent, of.session, entry["id"].as_str().unwrap_or_default(), entry.to_string()])?;
        }
        Ok(change.commit()?)
    }

    /// The entries of this type, in the order in which they came.
    pub fn entries(&self, of: Conversation, kind: &str) -> Result<Vec<Value>> {
        let mut entries = entries_of(&self.database(), of)?;
        entries.retain(|entry| entry["customType"] == kind);
        Ok(entries)
    }

    /// What the agent has to know again after a compaction: the `context` of the last entry of each type that has one.
    pub fn context(&self, of: Conversation) -> Result<Option<String>> {
        let mut by_type = BTreeMap::new();
        for entry in entries_of(&self.database(), of)? {
            if let (Some(kind), Some(context)) = (entry["customType"].as_str(), entry["context"].as_str()) {
                by_type.insert(kind.to_owned(), context.to_owned());
            }
        }
        let texts: Vec<_> = by_type.into_values().filter(|text| !text.is_empty()).collect();
        Ok((!texts.is_empty()).then(|| texts.join("\n\n")))
    }

    /// Remembers that the conversation is closed, so that no window shows its chat. Its history stays without the pictures
    /// of its steps, and what its agent still tells goes there too. [`Self::empty_pictures`] removes the pictures.
    pub fn close(&self, of: Conversation, about: &About) -> Result<()> {
        self.close_chat(of, about, false)
    }

    /// The same for a chat that the user can still open from another place. [`Self::let_pictures_go`] ends that.
    pub fn close_with_pictures(&self, of: Conversation, about: &About) -> Result<()> {
        self.close_chat(of, about, true)
    }

    fn close_chat(&self, of: Conversation, about: &About, keeps_pictures: bool) -> Result<()> {
        let mut database = self.database();
        let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        change.execute("DELETE FROM done WHERE agent = ? AND session = ?", params![of.agent, of.session])?;
        change.execute(
            "INSERT OR REPLACE INTO closed (agent, session, time) VALUES (?, ?, datetime('now'))",
            params![of.agent, of.session],
        )?;
        change.execute(
            "INSERT OR REPLACE INTO closed_chats (agent, session, about) VALUES (?, ?, ?)",
            params![of.agent, of.session, serde_json::to_string(about)?],
        )?;
        if !keeps_pictures {
            pictures::let_go(&change, of)?;
        }
        Ok(change.commit()?)
    }

    /// Returns whether the conversation was closed.
    pub fn reopen(&self, of: Conversation) -> Result<bool> {
        let mut database = self.database();
        let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        pictures::keep(&change, of)?;
        let changed =
            change.execute("DELETE FROM closed WHERE agent = ? AND session = ?", params![of.agent, of.session])?;
        change.commit()?;
        Ok(changed > 0)
    }

    pub fn is_closed(&self, of: Conversation) -> Result<bool> {
        let database = self.database();
        let mut query = database.prepare_cached("SELECT 1 FROM closed WHERE agent = ? AND session = ?")?;
        Ok(query.exists(params![of.agent, of.session])?)
    }

    /// The agents and sessions of the conversations that were closed in the last year.
    pub fn closed(&self) -> Result<Vec<(String, String)>> {
        let database = self.database();
        let mut query = database
            .prepare_cached("SELECT agent, session FROM closed WHERE time >= datetime('now', ?) ORDER BY time")?;
        let rows = query.query_map([KEEP_LISTED], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// All that have a history, also from more than a year ago. The newest is the first.
    pub fn closed_chats(&self) -> Result<Vec<ClosedChat>> {
        let database = self.database();
        let mut query = database.prepare_cached(
            "SELECT agent, session, strftime('%Y-%m-%dT%H:%M:%SZ', time), about
            FROM closed LEFT JOIN closed_chats USING (agent, session)
            WHERE (agent, session) NOT IN (SELECT agent, session FROM deleted)
            ORDER BY time DESC",
        )?;
        let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?;
        rows.map(|row| {
            let (agent, session, time, about): (_, _, _, Option<String>) = row?;
            let about = about.map(|about| serde_json::from_str(&about)).transpose()?.unwrap_or_default();
            Ok(ClosedChat { agent, session, time, about })
        })
        .collect()
    }

    /// Another call gives the chat a new time.
    pub fn mark_done(&self, of: Conversation) -> Result<()> {
        let database = self.database();
        database.execute("DELETE FROM done WHERE time < datetime('now', ?)", [KEEP_LISTED])?;
        database.execute(
            "INSERT OR REPLACE INTO done (agent, session, time) VALUES (?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
            params![of.agent, of.session],
        )?;
        Ok(())
    }

    /// Returns whether the chat was done.
    pub fn forget_done(&self, of: Conversation) -> Result<bool> {
        let changed = self
            .database()
            .execute("DELETE FROM done WHERE agent = ? AND session = ?", params![of.agent, of.session])?;
        Ok(changed > 0)
    }

    /// The agents and sessions of the done chats, and since when they are done.
    pub fn done(&self) -> Result<Vec<(String, String, String)>> {
        let database = self.database();
        let mut query = database.prepare_cached("SELECT agent, session, time FROM done ORDER BY time")?;
        let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The items before the one with this key, or the last ones.
    pub fn page(&self, of: Conversation, before: Option<&str>) -> Result<Page> {
        let database = self.database();
        let (entries, transcripts) = match before {
            None => (entries_of(&database, of)?, transcripts_of(&database, of)?),
            Some(_) => Default::default(),
        };
        let parts = forks::parts(&database, of)?;
        let mut cursors = forks::cursors(&database, of)?;
        let end = match before {
            None => Some(Spot::END),
            Some(key) => forks::spot_of(&database, of, &parts, key)?,
        };
        let mut query = database.prepare_cached(
            "SELECT key, item FROM items
            WHERE agent = ?1 AND session = ?2 AND position <= ?3 AND position < ?4
                AND (?5 OR key NOT GLOB 'cursorId/*')
            ORDER BY position DESC",
        )?;

        let mut updates = Vec::new();
        let mut start = None;
        let mut is_complete = false;
        for (end, (index, Part { session, until })) in
            end.iter().flat_map(|end| parts.iter().enumerate().skip(end.part).map(move |part| (end, part)))
        {
            let mut rows = query.query(params![of.agent, session, until, end.end_in(index), index == 0])?;
            while let Some(row) = rows.next()? {
                if is_complete {
                    // There is one more, so the last item is not the first of the conversation.
                    updates.reverse();
                    return Ok(Page { updates, before: start, entries, transcripts });
                }
                let mut item = read(row.get(0)?, &row.get::<_, String>(1)?)?;
                item.empty_tool_pictures();
                let next_to = cursors.remove(&item.key).unwrap_or_default();
                updates.extend(next_to.into_iter().rev().map(|cursor| cursor.update));
                let count = updates.len() + 1;
                is_complete = count >= PAGE_ITEMS && item.is_user_message() || count >= MAX_PAGE_ITEMS;
                updates.push(item.update);
                start = Some(item.key);
            }
        }
        updates.reverse();
        Ok(Page { updates, before: None, entries, transcripts })
    }

    /// The items from the one with this key to the end, or all.
    pub fn since(&self, of: Conversation, start: Option<&str>) -> Result<Vec<Item>> {
        let mut rows: Vec<(String, String)> = Vec::new();
        let mut cursors = {
            let database = self.database();
            let parts = forks::parts(&database, of)?;
            let start = match start {
                None => Spot { part: parts.len() - 1, position: i64::MIN },
                Some(key) => match forks::spot_of(&database, of, &parts, key)? {
                    Some(start) => start,
                    None => return Ok(Vec::new()),
                },
            };
            let mut query = database.prepare_cached(
                "SELECT key, item FROM items
                WHERE agent = ?1 AND session = ?2 AND position <= ?3 AND position >= ?4
                    AND (?5 OR key NOT GLOB 'cursorId/*')
                ORDER BY position",
            )?;
            for (index, Part { session, until }) in parts.iter().enumerate().take(start.part + 1).rev() {
                let from = if index == start.part { start.position } else { i64::MIN };
                let found = query.query_map(params![of.agent, session, until, from, index == 0], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?;
                rows.extend(found.collect::<rusqlite::Result<Vec<_>>>()?);
            }
            forks::cursors(&database, of)?
        };
        // Other conversations can use the file while this one is read.
        let mut items = Vec::new();
        for (key, text) in rows {
            let next_to = cursors.remove(&key).unwrap_or_default();
            items.push(read(key, &text)?);
            items.extend(next_to);
        }
        Ok(items)
    }

    /// The messages of the agent that have a code block of this language, and each message of the user after the
    /// first of them, in their order. A message that an extension or Core wrote in the name of the user is none.
    /// The search is by text, so a language that only begins with this name counts too.
    pub fn blocks(&self, of: Conversation, language: &Name) -> Result<Vec<Message>> {
        let database = self.database();
        let mut messages = Vec::new();
        for Part { session, until } in forks::parts(&database, of)?.iter().rev() {
            let of = Conversation { session, ..of };
            let is_here = |(position, _): &(i64, Item)| position <= until;
            let answers =
                items_with(&database, of, &format!("blocks_{language}"), &format!("```{language}"), i64::MIN)?;
            let answers: Vec<_> =
                answers.into_iter().filter(is_here).filter(|(_, item)| item.role() == Role::Reply).collect();
            let start = match answers.first() {
                _ if !messages.is_empty() => i64::MIN,
                Some((first, _)) => *first,
                None => continue,
            };
            let replies = items_with(&database, of, "user_messages", r#""sessionUpdate":"user_message""#, start)?;
            let from_core = core_messages(&database, of)?;
            let is_from_user = |item: &Item| !item.is_from_extension() && !from_core.contains(item.text().trim());
            let replies = replies.into_iter().filter(is_here).filter(|(_, item)| is_from_user(item));
            let mut found: Vec<_> = answers.into_iter().chain(replies).collect();
            found.sort_by_key(|(position, _)| *position);
            messages.extend(found.into_iter().map(|(_, item)| Message::from(item)));
        }
        Ok(messages)
    }

    /// Keeps the messages that wait in the host. Without content nothing waits.
    pub fn keep_waiting(&self, of: Conversation, content: Option<&Value>, machine_start: &str) -> Result<()> {
        let database = self.database();
        match content {
            Some(content) => database.execute(
                "INSERT OR REPLACE INTO waiting (agent, session, machine_start, content) VALUES (?, ?, ?, ?)",
                params![of.agent, of.session, machine_start, content.to_string()],
            )?,
            None => database
                .execute("DELETE FROM waiting WHERE agent = ? AND session = ?", params![of.agent, of.session])?,
        };
        Ok(())
    }

    /// The sessions of an agent with messages that wait in the host: the session, the start of the machine, the content.
    pub fn waiting(&self, agent: &str) -> Result<Vec<(String, String, Value)>> {
        let database = self.database();
        let mut query =
            database.prepare_cached("SELECT session, machine_start, content FROM waiting WHERE agent = ?")?;
        let rows = query.query_map([agent], |row| Ok((row.get(0)?, row.get(1)?, row.get::<_, String>(2)?)))?;
        let rows: Vec<(String, String, String)> = rows.collect::<rusqlite::Result<_>>()?;
        rows.into_iter()
            .map(|(session, start, content)| Ok((session, start, serde_json::from_str(&content)?)))
            .collect()
    }

    /// Remembers that Core wrote the message with these words.
    pub fn keep_core_message(&self, of: Conversation, text: &str) -> Result<()> {
        self.database()
            .prepare_cached("INSERT INTO core_messages (agent, session, text) VALUES (?, ?, ?) ON CONFLICT DO NOTHING")?
            .execute(params![of.agent, of.session, text.trim()])?;
        Ok(())
    }

    /// Keeps what the interface knows about the text of a recording. A later one stands in its place.
    pub fn keep_transcript(&self, of: Conversation, recording: &str, transcript: &Value) -> Result<()> {
        let mut database = self.database();
        let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        change
            .prepare_cached(
                "INSERT INTO transcripts (agent, session, recording, transcript) VALUES (?, ?, ?, ?)
                ON CONFLICT DO UPDATE SET transcript = excluded.transcript",
            )?
            .execute(params![of.agent, of.session, recording, transcript.to_string()])?;
        Ok(change.commit()?)
    }

    pub(super) fn database(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.database.lock().expect("no code panics while it holds the database")
    }
}

pub(super) fn core_messages(database: &Connection, of: Conversation) -> Result<HashSet<String>> {
    let mut query = database.prepare_cached("SELECT text FROM core_messages WHERE agent = ? AND session = ?")?;
    let texts = query.query_map(params![of.agent, of.session], |row| row.get(0))?;
    Ok(texts.collect::<rusqlite::Result<_>>()?)
}

fn open_database(path: &Path) -> Result<Connection> {
    let mut database = Connection::open(path)?;
    database.busy_timeout(WAIT_FOR_LOCK)?;
    database.pragma_update(None, "journal_mode", "WAL")?;
    // A crash of the machine can lose the last moments, and the agent tells them again.
    database.pragma_update(None, "synchronous", "NORMAL")?;

    let version: u32 = database.pragma_query_value(None, "user_version", |row| row.get(0))?;
    match version {
        0 => {
            database.execute_batch(TABLES)?;
            database.pragma_update(None, "user_version", VERSION)?;
        }
        VERSION => {}
        other => bail!("the history has version {other}, and this host knows {VERSION}"),
    }
    database.execute_batch(ENTRIES_TABLE)?;
    database.execute_batch(MARKS_TABLE)?;
    database.execute_batch(CORE_MESSAGES_TABLE)?;
    database.execute_batch(TRANSCRIPTS_TABLE)?;
    database.execute_batch(CLOSED_TABLE)?;
    database.execute_batch(CLOSED_CHATS_TABLE)?;
    database.execute_batch(DONE_TABLE)?;
    database.execute_batch(WAITING_TABLE)?;
    database.execute_batch(prompts::TABLES)?;
    database.execute_batch(FORKS_TABLES)?;
    database.execute_batch(PICTURES_TABLES)?;
    index::prepare(&mut database)?;
    delete::prepare(&database)?;
    unused::prepare(&database)?;
    Ok(database)
}

/// Returns the place where a fork has something that its source does not have. Then nothing changed, and the fork needs
/// its own copy of what follows this place.
fn merge_into(change: &Transaction, of: Conversation, told: &Told, now: Option<&str>) -> Result<Option<Spot>> {
    if now.is_some() {
        take_back_cursors(change, of, told.outlines())?;
    }
    let settled = &told.outlines()[..settled_part(told.outlines())];
    let told_keys: HashSet<_> = told.outlines().iter().map(|item| item.key.as_str()).collect();
    let mut offered = HashMap::new();
    for (anchor, cursor) in forks::cursors(change, of)?
        .into_iter()
        .flat_map(|(anchor, cursors)| cursors.into_iter().map(move |cursor| (anchor.clone(), cursor)))
    {
        if told_keys.contains(cursor.key.as_str()) {
            offered.insert(cursor.key, anchor);
        } else {
            forks::delete_cursor(change, of, &cursor.key)?;
        }
    }
    let mut start = 1;
    let mut known = 0;
    let mut marked_at = None;
    if now.is_some()
        && let Some((key, position)) = mark(change, of)?
        && let Some(marked) = told.outlines().iter().position(|item| item.key == key)
    {
        // What the agent offers at a cursor can change at any time.
        let first = told.outlines()[..marked].iter().enumerate();
        for (index, _) in first.filter(|(_, item)| item.anchor.is_some()) {
            let cursor = told.read(index)?;
            if let Some(anchor) = offered.get(&cursor.key) {
                forks::put_cursor(change, of, anchor, &cursor.with_anchor(anchor))?;
                continue;
            }
            change
                .prepare_cached(
                    "UPDATE items SET item = ?4 WHERE agent = ?1 AND session = ?2 AND key = ?3 AND item != ?4",
                )?
                .execute(params![of.agent, of.session, cursor.key, cursor.update.to_string()])?;
        }
        start = position;
        known = marked;
        marked_at = Some(position);
    }
    // Nothing before the mark changed, so the shared part is not necessary there.
    let shared = match marked_at {
        Some(_) => Vec::new(),
        None => forks::shared(change, of, &forks::parts(change, of)?)?,
    };
    let (mut stored, spots): (Vec<_>, Vec<_>) = shared.into_iter().unzip();
    let mut positions = Vec::new();
    for (item, position) in outlines_from(change, of, marked_at.unwrap_or(i64::MIN))? {
        stored.push(item);
        positions.push(position);
    }
    let outlines = &told.outlines()[known..];
    let mut merged = merge(&stored, outlines);
    let is_shared = |place: &Place| place.stored.is_some_and(|index| index < spots.len());
    if let Some(index) = first_after_gap(&merged, outlines, is_shared) {
        return Ok(Some(spots[index]));
    }
    // The agent names the items next to its cursors by its own IDs.
    let names: HashMap<_, _> = merged
        .iter()
        .filter(|place| is_shared(place))
        .filter_map(|place| Some((outlines[place.told.or(place.twin)?].key.as_str(), place.stored?)))
        .collect();
    let mut cursors = Vec::new();
    merged.retain(|place| {
        let (None, Some(index)) = (place.stored, place.told) else {
            return !is_shared(place);
        };
        let Some(anchor) = &outlines[index].anchor else {
            return true;
        };
        let shared = names.get(anchor.key.as_str()).map(|stored_at| stored[*stored_at].key.clone());
        let next_to = shared.or_else(|| offered.get(&outlines[index].key).cloned());
        let is_own = next_to.is_none();
        cursors.extend(next_to.map(|next_to| (index, next_to)));
        is_own
    });
    for (index, anchor) in cursors {
        forks::put_cursor(change, of, &anchor, &told.read(known + index)?.with_anchor(&anchor))?;
    }
    // Without a new item each one keeps its position.
    let has_new = merged.len() != positions.len();
    // An item without a time happened after the one before it. Nobody knows more about it.
    let last_shared = spots.len().checked_sub(1).map(|index| &stored[index]).filter(|item| item.time.is_some());
    let mut last_time = now.map(|now| last_shared.map_or_else(|| now.into(), |item| item.time_text.clone()));
    for (index, place) in merged.iter().enumerate() {
        let position = if has_new { start + index as i64 } else { positions[index] };
        let old = place.stored.map(|index| &stored[index]);
        let told = place.told.map(|index| told.read(known + index)).transpose()?;
        let changed = match (told, old) {
            (Some(item), Some(old)) => {
                tell_again(item, &item_of(change, of, &old.key)?.context("each stored item is in the file")?)
            }
            (told, _) => told,
        };
        let Some(mut item) = changed else {
            let old = old.expect("each place has an item");
            if last_time.is_some() && old.time.is_some() {
                last_time = Some(old.time_text.clone());
            }
            if has_new {
                change
                    .prepare_cached(
                        "UPDATE items SET position = ?4
                        WHERE agent = ?1 AND session = ?2 AND key = ?3 AND position != ?4",
                    )?
                    .execute(params![of.agent, of.session, old.key, position])?;
            }
            continue;
        };
        if let Some(last_time) = &mut last_time {
            if item.time().is_some() {
                last_time.clone_from(&item.update["_meta"][TIME]);
            } else {
                item.begin_at(last_time);
            }
        }
        put(change, of, &item, position)?;
    }
    if now.is_some() {
        set_mark(change, of, settled)?;
    }
    Ok(None)
}

/// The first shared item after something new that the agent told between the shared items.
fn first_after_gap(merged: &[Place], told: &[Outline], is_shared: impl Fn(&Place) -> bool) -> Option<usize> {
    let is_new = |place: &Place| place.stored.is_none() && place.told.is_some_and(|index| told[index].anchor.is_none());
    let is_told = |place: &Place| is_shared(place) && (place.told.is_some() || place.twin.is_some());
    let last_told = merged.iter().rposition(is_told)?;
    let gap = merged[..last_told].iter().position(is_new)?;
    merged[gap..].iter().find(|place| is_shared(place))?.stored
}

/// The items after this position whose JSON has the text, with their positions. The first search for a text reads the
/// whole file, a few seconds for a gigabyte. Then it has an index of its own with only these items. A host that does
/// not know the index keeps it up to date too, so the version stays. `index` and `text` go into the SQL as they are.
fn items_with(
    database: &Connection,
    of: Conversation,
    index: &str,
    text: &str,
    after: i64,
) -> Result<Vec<(i64, Item)>> {
    // SQLite takes the index only for a query with the same condition, so the text cannot be a parameter.
    let has_text = format!("instr(item, '{text}') > 0");
    database.execute_batch(&format!(
        r#"CREATE INDEX IF NOT EXISTS "{index}" ON items (agent, session, position) WHERE {has_text}"#
    ))?;
    let mut query = database.prepare_cached(&format!(
        "SELECT position, key, item FROM items
        WHERE agent = ? AND session = ? AND position > ? AND {has_text}
        ORDER BY position"
    ))?;
    let mut rows = query.query(params![of.agent, of.session, after])?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        items.push((row.get(0)?, read(row.get(1)?, &row.get::<_, String>(2)?)?));
    }
    Ok(items)
}

/// In the order in which they were stored.
fn entries_of(database: &Connection, of: Conversation) -> Result<Vec<Value>> {
    let mut query =
        database.prepare_cached("SELECT entry FROM entries WHERE agent = ? AND session = ? ORDER BY rowid")?;
    let texts = query.query_map(params![of.agent, of.session], |row| row.get(0))?;
    texts.map(|text| Ok(serde_json::from_str(&text.map(|text: String| text)?)?)).collect()
}

fn transcripts_of(database: &Connection, of: Conversation) -> Result<Vec<Value>> {
    let mut query =
        database.prepare_cached("SELECT transcript FROM transcripts WHERE agent = ? AND session = ? ORDER BY rowid")?;
    let texts = query.query_map(params![of.agent, of.session], |row| row.get(0))?;
    texts.map(|text| Ok(serde_json::from_str(&text.map(|text: String| text)?)?)).collect()
}

/// How many of the first items the agent does not change any more. It did not store an item without a time yet. A call
/// can still get its result, but not after the next message of the user.
fn settled_part(told: &[Outline]) -> usize {
    let last_request = told.iter().rposition(|item| item.is_user_message).unwrap_or(0);
    let can_change =
        |(place, item): (usize, &Outline)| item.time.is_none() || place >= last_request && item.is_open_call;
    told.iter().enumerate().position(can_change).unwrap_or(told.len())
}

/// The key and the position of the marked item.
fn mark(change: &Transaction, of: Conversation) -> Result<Option<(String, i64)>> {
    let mut query = change.prepare_cached(
        "SELECT key, position FROM cursor_marks JOIN items USING (agent, session, key) WHERE agent = ? AND session = ?",
    )?;
    Ok(query.query_row(params![of.agent, of.session], |row| Ok((row.get(0)?, row.get(1)?))).optional()?)
}

/// Takes back each cursor next to an item where the agent offers nothing any more. The agent told its whole
/// conversation, and an extension can have moved the part before a compaction out of it.
fn take_back_cursors(change: &Transaction, of: Conversation, told: &[Outline]) -> Result<()> {
    let offered: HashSet<_> = told.iter().filter_map(|item| Some(&item.anchor.as_ref()?.key)).collect();
    let stored = {
        // The keys of the cursors are next to each other in the index.
        let mut query = change.prepare_cached(
            "SELECT key, item FROM items
            WHERE agent = ? AND session = ? AND key >= 'cursorId/' AND key < 'cursorId0'",
        )?;
        let rows = query.query_map(params![of.agent, of.session], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<rusqlite::Result<Vec<(String, String)>>>()?
    };
    for (key, text) in stored {
        let mut item = read(key, &text)?;
        let is_offered = item.anchor().is_none_or(|anchor| offered.contains(&anchor.key));
        if is_offered || item.update["capabilities"].is_null() {
            continue;
        }
        item.update["capabilities"] = Value::Null;
        change
            .prepare_cached("UPDATE items SET item = ?4 WHERE agent = ?1 AND session = ?2 AND key = ?3")?
            .execute(params![of.agent, of.session, item.key, item.update.to_string()])?;
    }
    Ok(())
}

/// Marks the last of the settled items. The file can have an item with another ID than the agent, and then an item
/// before it gets the mark.
fn set_mark(change: &Transaction, of: Conversation, settled: &[Outline]) -> Result<()> {
    let mut query = change.prepare_cached(
        "INSERT INTO cursor_marks (agent, session, key)
        SELECT agent, session, key FROM items WHERE agent = ? AND session = ? AND key = ?
        ON CONFLICT DO UPDATE SET key = excluded.key",
    )?;
    for item in settled.iter().rev() {
        if query.execute(params![of.agent, of.session, item.key])? > 0 {
            break;
        }
    }
    Ok(())
}

/// Only an item that this session has itself.
pub(super) fn item_of(database: &Connection, of: Conversation, key: &str) -> Result<Option<Item>> {
    let mut query = database.prepare_cached("SELECT item FROM items WHERE agent = ? AND session = ? AND key = ?")?;
    let text: Option<String> = query.query_row(params![of.agent, of.session, key], |row| row.get(0)).optional()?;
    text.map(|text| read(key.to_owned(), &text)).transpose()
}

/// The items from this position on, with their positions.
fn outlines_from(change: &Transaction, of: Conversation, start: i64) -> Result<Vec<(Outline, i64)>> {
    let mut query = change.prepare_cached(
        "SELECT key, item, position FROM items WHERE agent = ? AND session = ? AND position >= ? ORDER BY position",
    )?;
    let mut rows = query.query(params![of.agent, of.session, start])?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        let item = read(row.get(0)?, &row.get::<_, String>(1)?)?;
        items.push((Outline::of(&item), row.get(2)?));
    }
    Ok(items)
}

fn put(change: &Transaction, of: Conversation, item: &Item, position: i64) -> Result<()> {
    change
        .prepare_cached(
            "INSERT INTO items (agent, session, key, item, position) VALUES (?, ?, ?, ?, ?)
            ON CONFLICT DO UPDATE SET item = excluded.item, position = excluded.position",
        )?
        .execute(params![of.agent, of.session, item.key, pictures::text_of(change, of, item)?, position])?;
    Ok(())
}

pub(super) fn read(key: String, text: &str) -> Result<Item> {
    let update = serde_json::from_str(text).with_context(|| format!("read {key}"))?;
    Ok(Item { key, update })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::history::item::key_of;

    const CHAT: Conversation = Conversation { agent: "fake", session: "s1" };

    fn told(items: &[Item]) -> Told {
        let mut told = Told::new(std::env::temp_dir());
        items.iter().for_each(|item| told.push(item));
        told
    }

    fn message(kind: &str, number: usize) -> Item {
        let update = json!({
            "sessionUpdate": kind,
            "messageId": number.to_string(),
            "content": [{ "type": "text", "text": format!("Text {number}") }],
        });
        Item::new(key_of(&update).unwrap(), &update, None)
    }

    #[test]
    fn pages_begin_with_a_message_of_the_user_and_have_no_gap() {
        // The user writes with every hundredth item.
        let items: Vec<_> = (0..750)
            .map(|number| match number % 100 {
                0 => message("user_message", number),
                _ => message("agent_message", number),
            })
            .collect();
        let store = Store::open(Path::new(":memory:")).unwrap();
        store.save(CHAT, &items).unwrap();

        let mut told = Vec::new();
        let mut before = None;
        loop {
            let page = store.page(CHAT, before.as_deref()).unwrap();
            assert_eq!(page.updates[0]["sessionUpdate"], "user_message");
            assert!(page.updates.len() < items.len() / 2);
            told.splice(..0, page.updates);
            before = page.before;
            if before.is_none() {
                break;
            }
        }
        assert!(told.iter().eq(items.iter().map(|item| &item.update)));
    }

    #[test]
    fn page_names_the_pictures_of_tools_and_has_the_ones_of_the_user() {
        let picture = json!({ "type": "image", "mimeType": "image/png", "data": "iVBO" });
        let asked = json!({
            "sessionUpdate": "user_message",
            "messageId": "1",
            "content": [picture],
        });
        let called = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t1",
            "content": [
                { "type": "content", "content": picture },
                { "type": "diff", "path": "a.txt", "newText": "A" },
            ],
        });
        let store = Store::open(Path::new(":memory:")).unwrap();
        let items = [&asked, &called].map(|update| Item::new(key_of(update).unwrap(), update, None));
        store.save(CHAT, &items).unwrap();

        let page = store.page(CHAT, None).unwrap();
        assert_eq!(page.updates[0]["content"], asked["content"]);
        let mut named = called["content"].clone();
        named[0]["content"]["data"] = "".into();
        assert_eq!(page.updates[1]["content"], named);
    }

    #[test]
    fn blocks_come_with_the_messages_of_the_user_after_them() {
        let said = |kind: &str, id: &str, text: &str| {
            let content = json!([{ "type": "text", "text": text }]);
            let update = json!({ "sessionUpdate": kind, "messageId": id, "content": content });
            Item::new(key_of(&update).unwrap(), &update, Some("2026-01-02T03:04:05.678Z"))
        };
        let block = "Look:\n\n```notes\nA\n```";
        let read = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t1",
            "content": [{ "type": "content", "content": { "type": "text", "text": block } }],
        });
        let items = [
            said("user_message", "1", "Before"),
            Item::new(key_of(&read).unwrap(), &read, None),
            said("agent_thought", "2", block),
            said("agent_message", "3", "```other\n```"),
            said("agent_message", "4", block),
            said("user_message", "5", "Between"),
            said("agent_message", "6", "No block"),
            said("agent_message", "7", block),
            said("user_message", "8", "After"),
        ];
        let store = Store::open(Path::new(":memory:")).unwrap();
        store.save(CHAT, &items[..5]).unwrap();
        let notes = Name::try_from("notes".to_owned()).unwrap();
        let ids = |of| {
            let messages = store.blocks(of, &notes).unwrap().into_iter();
            messages.map(|message| (message.id, message.from_user)).collect::<Vec<_>>()
        };
        assert_eq!(ids(CHAT), [("4".to_owned(), false)]);

        // The index of the first search must take the new items too.
        store.save(CHAT, &items[5..]).unwrap();
        let expected = [("4", false), ("5", true), ("7", false), ("8", true)];
        assert_eq!(ids(CHAT), expected.map(|(id, from_user)| (id.to_owned(), from_user)));
        assert_eq!(ids(Conversation { session: "s2", ..CHAT }), []);

        let first = &store.blocks(CHAT, &notes).unwrap()[0];
        assert_eq!((first.text.as_str(), &first.time), (block, &json!("2026-01-02T03:04:05.678Z")));
    }

    #[test]
    fn a_transcript_stays_with_its_conversation() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        store.keep_transcript(CHAT, "/a.wav", &json!({ "state": "failed" })).unwrap();
        store.keep_transcript(CHAT, "/b.wav", &json!({ "state": "done", "text": "B" })).unwrap();
        store.keep_transcript(CHAT, "/a.wav", &json!({ "state": "done", "text": "A" })).unwrap();
        let transcripts = |of| store.page(of, None).unwrap().transcripts;
        assert_eq!(
            transcripts(CHAT),
            [json!({ "state": "done", "text": "A" }), json!({ "state": "done", "text": "B" })]
        );
        assert!(transcripts(Conversation { session: "s2", ..CHAT }).is_empty());

        store.close(CHAT, &About::default()).unwrap();
        // One that was on its way when the chat closed.
        store.keep_transcript(CHAT, "/c.wav", &json!({ "state": "done", "text": "C" })).unwrap();
        assert_eq!(transcripts(CHAT).len(), 3);
    }

    #[test]
    fn replay_puts_new_items_between_the_stored_ones() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let [one, two, three, four] = [1, 2, 3, 4].map(|number| message("agent_message", number));
        store.save(CHAT, &[one.clone(), three.clone()]).unwrap();
        store.merge(CHAT, &told(&[one, two, three]), None).unwrap();
        store.save(CHAT, &[four]).unwrap();

        let page = store.page(CHAT, None).unwrap();
        let ids: Vec<_> = page.updates.iter().map(|update| update["messageId"].as_str().unwrap()).collect();
        assert_eq!(ids, ["1", "2", "3", "4"]);
    }

    #[test]
    fn item_that_the_agent_stores_later_gets_its_time_then() {
        const NOW: &str = "2026-01-02T04:00:00.000Z";
        let live = [("user_message", 1), ("agent_message", 2), ("agent_message", 3), ("user_message", 4)]
            .map(|(kind, number)| message(kind, number));
        let mut stored = live.clone();
        for (second, item) in stored.iter_mut().enumerate() {
            item.begin_at(&format!("2026-01-02T03:00:{second:02}.000Z").into());
        }
        let store = Store::open(Path::new(":memory:")).unwrap();
        store.merge(CHAT, &told(&[&stored[..1], &live[1..]].concat()), Some(NOW)).unwrap();
        store.merge(CHAT, &told(&stored), Some(NOW)).unwrap();
        assert_eq!(store.since(CHAT, None).unwrap(), stored);
    }

    #[test]
    fn item_without_a_time_is_a_known_one_or_gets_the_time_before_it() {
        const NOW: &str = "2026-01-02T04:00:00.000Z";
        let [mut one, mut two, three] = [1, 2, 3].map(|number| message("agent_message", number));
        one.begin_at(&"2026-01-02T03:00:00.000Z".into());
        two.begin_at(&"2026-01-02T03:01:00.000Z".into());
        let store = Store::open(Path::new(":memory:")).unwrap();
        store.save(CHAT, &[one.clone(), two.clone()]).unwrap();

        // The agent tells the second one with another ID and without its time.
        let mut twin = message("agent_message", 2);
        twin.update["messageId"] = "x2".into();
        twin.key = key_of(&twin.update).unwrap();
        store.merge(CHAT, &told(&[one.clone(), twin, three.clone()]), Some(NOW)).unwrap();
        let mut dated = three;
        dated.begin_at(&"2026-01-02T03:01:00.000Z".into());
        assert_eq!(store.since(CHAT, None).unwrap(), [one, two, dated]);
    }

    #[test]
    fn next_replay_reads_only_what_the_last_one_left_open() {
        const NOW: &str = "2026-01-02T04:00:00.000Z";
        let dated = |mut update: Value, second: u32| {
            update["_meta"] = json!({ TIME: format!("2026-01-02T03:00:{second:02}.000Z") });
            Item::new(key_of(&update).unwrap(), &update, None)
        };
        let said = |kind: &str, second: u32, text: &str| {
            let content = json!([{ "type": "text", "text": text }]);
            dated(json!({ "sessionUpdate": kind, "messageId": second.to_string(), "content": content }), second)
        };
        let called = |second: u32, status: &str| {
            let id = second.to_string();
            dated(json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "status": status }), second)
        };
        let store = Store::open(Path::new(":memory:")).unwrap();
        // The first call never gets its result, because the user went on.
        let first = [called(1, "in_progress"), said("user_message", 2, "Go"), said("agent_message", 3, "Yes")];
        let open = [&first[..], &[called(4, "in_progress"), called(5, "completed")]].concat();
        store.merge(CHAT, &told(&open), Some(NOW)).unwrap();

        // The other text shows that the next replay does not compare this message.
        let ours = said("user_message", 2, "Ours");
        store.save(CHAT, &[ours.clone(), said("agent_message", 6, "Li")]).unwrap();
        let rest = [called(4, "completed"), called(5, "completed"), said("agent_message", 6, "Live")];
        let mut expected = [&first[..], &rest, &[said("agent_message", 7, "New")]].concat();
        store.merge(CHAT, &told(&expected), Some(NOW)).unwrap();

        expected[1] = ours;
        let stored = store.since(CHAT, None).unwrap();
        assert_eq!(stored.iter().map(Item::id).collect::<Vec<_>>(), ["1", "2", "3", "4", "5", "6", "7"]);
        assert_eq!(stored, expected);
    }

    const FORK: Conversation = Conversation { session: "f", ..CHAT };

    /// A fork of the conversation with these items.
    fn forked(shared: &[Item]) -> Store {
        let store = Store::open(Path::new(":memory:")).unwrap();
        store.save(CHAT, shared).unwrap();
        store.link(FORK, &store.last_shared(CHAT, None, false).unwrap().unwrap()).unwrap();
        store
    }

    #[test]
    fn pages_of_a_fork_go_on_in_its_source() {
        let items: Vec<_> = (0..750)
            .map(|number| match number % 100 {
                0 => message("user_message", number),
                _ => message("agent_message", number),
            })
            .collect();
        for shared in [350, 500, 749] {
            let store = forked(&items[..shared]);
            store.save(FORK, &items[shared..]).unwrap();
            store.save(CHAT, &[message("user_message", 1000)]).unwrap();

            let mut told = Vec::new();
            let mut before = None;
            loop {
                let page = store.page(FORK, before.as_deref()).unwrap();
                told.splice(..0, page.updates);
                before = page.before;
                if before.is_none() {
                    break;
                }
            }
            assert!(told.iter().eq(items.iter().map(|item| &item.update)), "{shared}");
            let since = store.since(FORK, Some(&items[300].key)).unwrap();
            assert!(since == items[300..], "{shared}");
        }
    }

    #[test]
    fn blocks_of_a_fork_come_from_both_parts() {
        let block = |number: usize| {
            let mut item = message("agent_message", number);
            item.update["content"][0]["text"] = "```notes\nA\n```".into();
            item
        };
        let user = |number| message("user_message", number);
        let store = forked(&[user(1), block(2), user(3)]);
        store.save(CHAT, &[block(4)]).unwrap();
        store.save(FORK, &[user(5), block(6)]).unwrap();
        let notes = Name::try_from("notes".to_owned()).unwrap();
        let ids: Vec<_> = store.blocks(FORK, &notes).unwrap().into_iter().map(|message| message.id).collect();
        assert_eq!(ids, ["2", "3", "5", "6"]);
    }

    #[test]
    fn what_only_we_know_about_a_shared_item_goes_to_the_source() {
        let mut item = message("agent_message", 1);
        let store = forked(std::slice::from_ref(&item));
        item.update["_meta"]["known"] = true.into();
        store.save_known(FORK, &item).unwrap();
        assert_eq!(store.since(CHAT, None).unwrap(), std::slice::from_ref(&item));
        assert_eq!(store.since(FORK, None).unwrap(), [item]);
    }
}
