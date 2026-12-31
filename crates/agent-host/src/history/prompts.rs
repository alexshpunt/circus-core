//! The system prompts and the tools that the sessions had. Each version is whole and in the file once, also when many
//! sessions have it. The search of the conversations does not read them.

use anyhow::Result;
use jiff::{Timestamp, ToSpan};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use sha2::{Digest, Sha256};

use super::store::{Conversation, Store};
use crate::context::Prompt;

/// A host that does not know the tables can use the file too, so its version stays.
pub(super) const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS prompts (
        hash TEXT NOT NULL PRIMARY KEY,
        prompt TEXT NOT NULL
    ) STRICT;
    CREATE TABLE IF NOT EXISTS prompt_versions (
        agent TEXT NOT NULL,
        session TEXT NOT NULL,
        time TEXT NOT NULL,
        hash TEXT NOT NULL,
        PRIMARY KEY (agent, session, time)
    ) STRICT;
    CREATE INDEX IF NOT EXISTS prompt_versions_by_hash ON prompt_versions (hash);
";

/// What a session had from this time until its next version.
#[derive(Clone, Debug, PartialEq)]
pub struct PromptVersion {
    pub since: Timestamp,
    pub prompt: Prompt,
}

impl Store {
    /// Keeps the prompt if it differs from the last one of the session. `times` are the possible times of the change, the
    /// best one first. Returns whether there is a new version.
    pub fn keep_prompt(&self, of: Conversation, prompt: &Prompt, times: &[Timestamp]) -> Result<bool> {
        let mut database = self.database();
        // It reads first. With a later lock, a write of another connection in between would make this one fail at once.
        let write = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let last = last_version(&write, of)?;
        if let Some(PromptVersion { prompt: last, .. }) = &last
            && prompt.missing.len() >= last.missing.len()
            && prompt.changes_since(last).is_empty()
        {
            return Ok(false);
        }
        // An agent that goes back to a former prompt can tell the time of the former one.
        let is_later = |time: &Timestamp| last.as_ref().is_none_or(|last| *time > last.since);
        let time = times.iter().copied().find(is_later).unwrap_or_else(Timestamp::now);
        let time = last.as_ref().map_or(time, |last| time.max(last.since + 1.millisecond()));

        let text = serde_json::to_string(prompt)?;
        let hash = format!("{:x}", Sha256::digest(&text));
        let added = write.execute(
            "INSERT INTO prompt_versions (agent, session, time, hash) VALUES (?, ?, ?, ?)",
            params![of.agent, of.session, format!("{time:.3}"), hash],
        )?;
        if added == 0 {
            // The user deleted the history of this session, and nothing of it must come back.
            return Ok(false);
        }
        write.execute("INSERT OR IGNORE INTO prompts (hash, prompt) VALUES (?, ?)", params![hash, text])?;
        write.commit()?;
        Ok(true)
    }

    /// The oldest one is the first.
    pub fn prompt_versions(&self, of: Conversation) -> Result<Vec<PromptVersion>> {
        let database = self.reader()?;
        let mut query = database.prepare(
            "SELECT time, prompt FROM prompt_versions JOIN prompts USING (hash)
            WHERE agent = ? AND session = ? ORDER BY time",
        )?;
        let mut rows = query.query(params![of.agent, of.session])?;
        let mut versions = Vec::new();
        while let Some(row) = rows.next()? {
            versions.push(version(&row.get::<_, String>(0)?, &row.get::<_, String>(1)?)?);
        }
        Ok(versions)
    }
}

/// Removes the texts that no session has any more.
pub(super) fn drop_unused(change: &Transaction) -> Result<()> {
    change.execute("DELETE FROM prompts WHERE hash NOT IN (SELECT hash FROM prompt_versions)", [])?;
    Ok(())
}

fn last_version(database: &Connection, of: Conversation) -> Result<Option<PromptVersion>> {
    let row: Option<(String, String)> = database
        .query_row(
            "SELECT time, prompt FROM prompt_versions JOIN prompts USING (hash)
            WHERE agent = ? AND session = ? ORDER BY time DESC LIMIT 1",
            params![of.agent, of.session],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    row.map(|(time, prompt)| version(&time, &prompt)).transpose()
}

fn version(time: &str, prompt: &str) -> Result<PromptVersion> {
    Ok(PromptVersion { since: time.parse()?, prompt: serde_json::from_str(prompt)? })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use serde_json::json;
    use tempfile::TempDir;

    use super::*;

    const ONE: Conversation = Conversation { agent: "pi", session: "one" };
    const TWO: Conversation = Conversation { agent: "pi", session: "two" };

    fn prompt(rules: &str, day: &str) -> Prompt {
        let parts = json!([
            { "kind": "prompt", "name": "rules", "text": rules },
            { "kind": "prompt", "name": "Date", "text": day },
        ]);
        serde_json::from_value(json!({ "parts": parts })).unwrap()
    }

    fn at(second: i64) -> [Timestamp; 1] {
        [Timestamp::from_second(second).unwrap()]
    }

    fn open() -> (TempDir, Store) {
        let folder = TempDir::new().unwrap();
        let store = Store::open(&folder.path().join("history.sqlite")).unwrap();
        (folder, store)
    }

    fn count(store: &Store) -> i64 {
        store.database().query_row("SELECT count(*) FROM prompts", [], |row| row.get(0)).unwrap()
    }

    thread_local! {
        /// The connection that writes at this moment.
        static OTHER: RefCell<Option<Connection>> = const { RefCell::new(None) };
    }

    #[test]
    fn a_version_waits_for_the_write_of_another_connection() {
        let (folder, store) = open();
        store.keep_prompt(ONE, &prompt("a", "Monday"), &at(10)).unwrap();
        let other = Connection::open(folder.path().join("history.sqlite")).unwrap();
        other.execute_batch("BEGIN IMMEDIATE; INSERT INTO prompts (hash, prompt) VALUES ('other', '{}')").unwrap();
        OTHER.set(Some(other));
        // SQLite calls it when the store meets the lock, so the other write ends exactly then.
        let finish = |_| {
            if let Some(other) = OTHER.take() {
                other.execute_batch("COMMIT").unwrap();
            }
            true
        };
        store.database().busy_handler(Some(finish)).unwrap();
        assert!(store.keep_prompt(ONE, &prompt("b", "Monday"), &at(20)).unwrap());
        assert_eq!(store.prompt_versions(ONE).unwrap().len(), 2);
        assert!(OTHER.take().is_none(), "the store did not meet the lock");
    }

    #[test]
    fn only_a_change_makes_a_version_and_the_same_prompt_is_there_once() {
        let (_folder, store) = open();
        assert!(store.keep_prompt(ONE, &prompt("a", "Monday"), &at(10)).unwrap());
        assert!(!store.keep_prompt(ONE, &prompt("a", "Tuesday"), &at(20)).unwrap());
        assert!(store.keep_prompt(TWO, &prompt("a", "Monday"), &at(30)).unwrap());
        assert_eq!(count(&store), 1);
        assert!(store.keep_prompt(ONE, &prompt("b", "Tuesday"), &at(40)).unwrap());
        let versions = store.prompt_versions(ONE).unwrap();
        assert_eq!(versions.iter().map(|version| version.since.as_second()).collect::<Vec<_>>(), [10, 40]);
        assert_eq!(versions[1].prompt, prompt("b", "Tuesday"), "a new version keeps the day too");
    }

    #[test]
    fn a_return_to_a_former_prompt_is_later_than_the_last_version() {
        let (_folder, store) = open();
        store.keep_prompt(ONE, &prompt("a", ""), &at(10)).unwrap();
        store.keep_prompt(ONE, &prompt("b", ""), &at(20)).unwrap();
        let times = [at(10), at(30)].concat();
        store.keep_prompt(ONE, &prompt("a", ""), &times).unwrap();
        assert_eq!(store.prompt_versions(ONE).unwrap()[2].since, at(30)[0]);
    }
}
