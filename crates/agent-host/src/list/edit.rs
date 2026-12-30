//! The changes of one operation, all in one transaction and with one number.

use anyhow::Result;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::log;

pub type Fields = Map<String, Value>;

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Change {
    Add {
        id: String,
        kind: String,
        parent: Option<String>,
        /// The row that stands after it. Without one it goes to the end.
        before: Option<String>,
        #[serde(default)]
        fields: Fields,
        /// Only one row can have it, such as the session of a chat.
        identity: Option<String>,
    },
    /// Changes only the named fields. `null` removes one.
    Set {
        id: String,
        #[serde(default)]
        fields: Fields,
        identity: Option<String>,
    },
    Move {
        id: String,
        parent: Option<String>,
        before: Option<String>,
    },
    /// Removes the row and all below it, for good.
    Remove {
        id: String,
    },
    Part(Part),
}

/// A value of a row that is not in the log, such as a draft or a comment. `null` removes it.
#[derive(Debug, Deserialize)]
pub struct Part {
    pub row: String,
    pub key: String,
    pub value: Value,
    /// The number of the value that the window changed. Another window can have changed it meanwhile.
    pub from: Option<i64>,
    pub keep_days: Option<u32>,
}

pub struct Edit<'a> {
    pub change: &'a Transaction<'a>,
    pub rev: i64,
    /// The operation in the log.
    pub operation: i64,
}

fn skipped(why: &str) -> Value {
    json!({ "skipped": why })
}

impl Edit<'_> {
    pub fn apply(&self, change: Change) -> Result<Value> {
        match change {
            Change::Add { id, kind, parent, before, fields, identity } => {
                self.add(&id, &kind, parent, before.as_deref(), &fields, identity.as_deref())
            }
            Change::Set { id, fields, identity } => self.set(&id, fields, identity.as_deref()),
            Change::Move { id, parent, before } => self.move_row(&id, parent.as_deref(), before.as_deref()),
            Change::Remove { id } => self.remove(&id),
            Change::Part(part) => self.part(&part),
        }
    }

    fn exists(&self, id: &str) -> Result<bool> {
        Ok(self.change.query_row("SELECT 1 FROM rows WHERE id = ?", [id], |_| Ok(())).optional()?.is_some())
    }

    pub fn is_removed(&self, id: &str) -> Result<bool> {
        Ok(self.change.query_row("SELECT 1 FROM removed WHERE id = ?", [id], |_| Ok(())).optional()?.is_some())
    }

    pub fn is_taken(&self, id: &str) -> Result<bool> {
        Ok(self.exists(id)? || self.is_removed(id)?)
    }

    pub fn owner_of(&self, identity: Option<&str>) -> Result<Option<String>> {
        let find = "SELECT id FROM rows WHERE identity = ?";
        Ok(self.change.query_row(find, [identity], |row| row.get(0)).optional()?)
    }

    /// The parent, if it is there. A chat must not get lost with its project.
    pub fn present(&self, parent: Option<String>) -> Result<Option<String>> {
        match parent {
            Some(parent) if self.exists(&parent)? => Ok(Some(parent)),
            _ => Ok(None),
        }
    }

    pub fn add(
        &self,
        id: &str,
        kind: &str,
        parent: Option<String>,
        before: Option<&str>,
        fields: &Fields,
        identity: Option<&str>,
    ) -> Result<Value> {
        if self.is_removed(id)? {
            return Ok(skipped("removed"));
        }
        if let Some(owner) = self.owner_of(identity)? {
            return Ok(json!({ "id": owner }));
        }
        if self.exists(id)? {
            return Ok(json!({ "id": id }));
        }
        let parent = self.present(parent)?;
        let position = self.place(id, parent.as_deref(), before)?;
        self.change.execute(
            "INSERT INTO rows (id, kind, parent, position, fields, identity, rev) VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![id, kind, parent, position, Value::from(fields.clone()).to_string(), identity, self.rev],
        )?;
        self.log(id, &json!({ "op": "add", "kind": kind, "parent": parent, "after": log::short(fields) }))?;
        Ok(json!({ "id": id }))
    }

    fn set(&self, id: &str, new: Fields, identity: Option<&str>) -> Result<Value> {
        let find = "SELECT fields FROM rows WHERE id = ?";
        let Some(text) = self.change.query_row(find, [id], |row| row.get::<_, String>(0)).optional()? else {
            return Ok(skipped("no_row"));
        };
        let owner = self.owner_of(identity)?.filter(|owner| owner != id);
        if let Some(owner) = owner {
            return Ok(json!({ "skipped": "identity", "id": owner }));
        }
        let mut fields: Fields = serde_json::from_str(&text)?;
        let (mut before, after) = (Fields::new(), log::short(&new));
        for (name, value) in new {
            let old = if value.is_null() { fields.shift_remove(&name) } else { fields.insert(name.clone(), value) };
            before.insert(name, old.unwrap_or_default());
        }
        self.change.execute(
            "UPDATE rows SET fields = ?, identity = COALESCE(?, identity), rev = ?, old_rev = NULL WHERE id = ?",
            params![Value::from(fields).to_string(), identity, self.rev, id],
        )?;
        self.log(id, &json!({ "op": "set", "before": log::short(&before), "after": after }))?;
        Ok(json!({}))
    }

    fn move_row(&self, id: &str, parent: Option<&str>, before: Option<&str>) -> Result<Value> {
        let find = "SELECT parent, position FROM rows WHERE id = ?";
        let old = self.change.query_row(find, [id], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
        let Some((old_parent, old_position)): Option<(Option<String>, f64)> = old else {
            return Ok(skipped("no_row"));
        };
        if let Some(parent) = parent {
            if !self.exists(parent)? {
                return Ok(skipped("no_parent"));
            }
            if self.is_below(parent, id)? {
                return Ok(skipped("cycle"));
            }
        }
        let find = "SELECT id FROM rows WHERE parent IS ? AND position > ? ORDER BY position, id LIMIT 1";
        let next: Option<String> =
            self.change.query_row(find, params![old_parent, old_position], |row| row.get(0)).optional()?;
        let position = self.place(id, parent, before.filter(|before| *before != id))?;
        self.change.execute(
            "UPDATE rows SET parent = ?, position = ?, rev = ?, old_rev = NULL WHERE id = ?",
            params![parent, position, self.rev, id],
        )?;
        let places = [json!({ "parent": old_parent, "before": next }), json!({ "parent": parent, "before": before })];
        self.log(id, &json!({ "op": "move", "before": places[0], "after": places[1] }))?;
        Ok(json!({}))
    }

    /// Whether `id` is this row or a row under it.
    pub fn is_below(&self, id: &str, top: &str) -> Result<bool> {
        let find = "WITH RECURSIVE up(id) AS (
                SELECT ?1 UNION SELECT parent FROM rows JOIN up USING (id) WHERE parent IS NOT NULL
            ) SELECT 1 FROM up WHERE id = ?2";
        Ok(self.change.query_row(find, [id, top], |_| Ok(())).optional()?.is_some())
    }

    /// A position between two neighbors, so that a move changes only one row.
    fn place(&self, id: &str, parent: Option<&str>, before: Option<&str>) -> Result<f64> {
        let position_of = "SELECT position FROM rows WHERE id = ? AND parent IS ?";
        let next: Option<f64> =
            self.change.query_row(position_of, params![before, parent], |row| row.get(0)).optional()?;
        let last = "SELECT MAX(position) FROM rows WHERE parent IS ?1 AND id != ?2 AND (?3 IS NULL OR position < ?3)";
        let previous: Option<f64> = self.change.query_row(last, params![parent, id, next], |row| row.get(0))?;
        let (previous, next) = match (previous, next) {
            (previous, None) => return Ok(previous.unwrap_or(0.0) + 1.0),
            (None, Some(next)) => return Ok(next - 1.0),
            (Some(previous), Some(next)) => (previous, next),
        };
        let middle = f64::midpoint(previous, next);
        if previous < middle && middle < next {
            return Ok(middle);
        }
        self.change.execute(
            "UPDATE rows SET position = new.position, rev = ?2 FROM (
                SELECT id, row_number() OVER (ORDER BY position, id) AS position FROM rows WHERE parent IS ?1
            ) AS new WHERE rows.id = new.id",
            params![parent, self.rev],
        )?;
        self.place(id, parent, before)
    }

    fn remove(&self, id: &str) -> Result<Value> {
        let find = "WITH RECURSIVE down(id) AS (
                SELECT id FROM rows WHERE id = ? UNION SELECT rows.id FROM rows JOIN down ON rows.parent = down.id
            ) SELECT id FROM down";
        let mut find = self.change.prepare_cached(find)?;
        let gone = find.query_map([id], |row| row.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
        for id in &gone {
            self.forget(id)?;
            self.log(id, &json!({ "op": "remove" }))?;
        }
        Ok(if gone.is_empty() { skipped("no_row") } else { json!({ "removed": gone }) })
    }

    /// Only the ID stays, so that a window that was away does not add the row again, and the place with the switch
    /// `private`, so that the stored conversation of a private project stays closed.
    pub fn forget(&self, id: &str) -> Result<()> {
        self.change.execute(
            "INSERT OR REPLACE INTO removed (id, rev, parent, identity, private)
                SELECT id, ?2, parent, identity, kind = 'project' AND COALESCE(fields ->> 'private' = 1, 0)
                FROM rows WHERE id = ?1",
            params![id, self.rev],
        )?;
        for delete in
            ["DELETE FROM rows WHERE id = ?", "DELETE FROM parts WHERE row = ?", "DELETE FROM changes WHERE row = ?"]
        {
            self.change.execute(delete, [id])?;
        }
        Ok(())
    }

    /// The value and the number of a part. One that was removed has `null`.
    pub fn read_part(&self, row: &str, key: &str) -> Result<Option<(Value, i64)>> {
        let find = "SELECT value, rev FROM parts WHERE row = ? AND key = ?";
        let found = self.change.query_row(find, [row, key], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
        let Some((text, rev)): Option<(Option<String>, i64)> = found else { return Ok(None) };
        Ok(Some((text.map(|text| serde_json::from_str(&text)).transpose()?.unwrap_or_default(), rev)))
    }

    pub fn part(&self, part: &Part) -> Result<Value> {
        if !self.exists(&part.row)? {
            return Ok(skipped("no_row"));
        }
        let (value, rev) = self.read_part(&part.row, &part.key)?.unwrap_or_default();
        if value == part.value {
            return Ok(json!({}));
        }
        if part.from.is_some_and(|from| from != rev) {
            return Ok(json!({ "conflict": rev }));
        }
        let text = (!part.value.is_null()).then(|| part.value.to_string());
        self.change.execute(
            "INSERT OR REPLACE INTO parts (row, key, value, rev, expires)
                VALUES (?1, ?2, ?3, ?4, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?5 || ' days'))",
            params![part.row, part.key, text, self.rev, part.keep_days],
        )?;
        Ok(json!({}))
    }

    fn log(&self, row: &str, change: &Value) -> Result<()> {
        log::add(self.change, self.operation, row, change)
    }
}
