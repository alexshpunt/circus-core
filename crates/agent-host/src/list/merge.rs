//! A window brings many rows at once: its list from before the host had one, or its last copy after a damage.

use std::fmt;

use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    Answer, List, NewIds, Row, StoredPart, about,
    edit::{Edit, Fields, Part},
    file,
};

/// The list of a window from before the host had one.
#[derive(Debug, Deserialize)]
pub struct Import {
    /// The same for the same window at each time.
    id: String,
    /// In their order, a parent before its children.
    rows: Vec<OldRow>,
    parts: Vec<Part>,
}

#[derive(Debug, Deserialize)]
struct OldRow {
    id: String,
    kind: String,
    parent: Option<String>,
    fields: Fields,
    identity: Option<String>,
}

/// The last copy of a window.
#[derive(Debug, Deserialize)]
pub struct Copy {
    list: String,
    rows: Vec<Row>,
    parts: Vec<StoredPart>,
}

/// Something changed after the import, or it is not there.
#[derive(Debug)]
struct NotLast;

impl fmt::Display for NotLast {
    fn fmt(&self, text: &mut fmt::Formatter) -> fmt::Result {
        text.write_str("The list changed after this import, or it is not there")
    }
}

impl std::error::Error for NotLast {}

impl List {
    /// Adds the rows that this import did not bring before. The answer has the row of each old ID, and the parts that a
    /// chat already had with another value.
    pub fn import(&self, import: Import) -> Result<Answer> {
        self.with(|database| file::back_up(database, &self.path))?;
        let id = Uuid::now_v7().to_string();
        self.edit(&id, None, "import", |edit| edit.import(import))
    }

    /// Takes back the last import. Nothing happens if something changed since then.
    pub fn take_back(&self, import: &str) -> Result<Option<Answer>> {
        let id = Uuid::now_v7().to_string();
        match self.edit(&id, None, "take back an import", |edit| edit.take_back(import)) {
            Err(error) if error.is::<NotLast>() => Ok(None),
            answer => answer.map(Some),
        }
    }

    /// Adds what is missing and takes what is newer. Removes nothing.
    pub fn restore(&self, copy: Copy) -> Result<Answer> {
        self.with(|database| file::back_up(database, &self.path))?;
        let id = Uuid::now_v7().to_string();
        self.edit(&id, None, "restore", |edit| edit.restore(copy))
    }
}

impl Edit<'_> {
    fn import(&self, Import { id: import, rows, parts }: Import) -> Result<Value> {
        let (mut ids, mut new) = (NewIds::new(), Vec::new());
        let find = "SELECT row FROM imported WHERE import = ? AND old = ?";
        for OldRow { id: old, kind, parent, fields, identity } in rows {
            let known: Option<String> = self.change.query_row(find, [&import, &old], |row| row.get(0)).optional()?;
            if let Some(known) = known {
                ids.insert(old, known);
                continue;
            }
            let row = match self.owner_of(identity.as_deref())? {
                Some(owner) => owner,
                None => {
                    let id = if self.is_taken(&old)? { Uuid::now_v7().to_string() } else { old.clone() };
                    let parent = parent.and_then(|parent| ids.get(&parent).cloned());
                    self.add(&id, &kind, parent, None, &fields, identity.as_deref())?;
                    id
                }
            };
            let note = "INSERT INTO imported (import, old, row, rev) VALUES (?, ?, ?, ?)";
            self.change.execute(note, params![import, old, row, self.rev])?;
            new.push(old.clone());
            ids.insert(old, row);
        }
        let mut conflicts = Vec::new();
        for mut part in parts.into_iter().filter(|part| new.contains(&part.row)) {
            part.row.clone_from(&ids[&part.row]);
            // Only a part that is not there yet has no number.
            part.from = Some(0);
            if self.part(&part)?["conflict"].is_number() {
                conflicts.push(json!({ "row": part.row, "key": part.key }));
            }
        }
        self.change.execute("INSERT OR REPLACE INTO imports (id, rev) VALUES (?, ?)", params![import, self.rev])?;
        Ok(json!({ "ids": ids, "conflicts": conflicts }))
    }

    fn take_back(&self, import: &str) -> Result<Value> {
        let last = self.rev - 1;
        let find = "SELECT rev FROM imports WHERE id = ?";
        let rev: Option<i64> = self.change.query_row(find, [import], |row| row.get(0)).optional()?;
        if rev != Some(last) {
            return Err(NotLast.into());
        }
        self.change.execute("DELETE FROM parts WHERE rev = ?", [last])?;
        let mut added = self.change.prepare("SELECT id FROM rows WHERE rev = ?")?;
        let added = added.query_map([last], |row| row.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
        for id in added {
            self.forget(&id)?;
        }
        self.change.execute("DELETE FROM imported WHERE import = ? AND rev = ?", params![import, last])?;
        self.change.execute("DELETE FROM imports WHERE id = ?", [import])?;
        Ok(json!({}))
    }

    fn restore(&self, Copy { list, rows, parts }: Copy) -> Result<Value> {
        // Two windows can restore the same lost list, so the first one also brings back its ID.
        let is_empty = "SELECT NOT EXISTS (SELECT 1 FROM rows) AND NOT EXISTS (SELECT 1 FROM removed)";
        if self.change.query_row(is_empty, [], |row| row.get(0))? {
            self.change.execute("UPDATE about SET list = ?", [&list])?;
        }
        let is_same = about(self.change)?.list == list;
        let mut ids = NewIds::new();
        let mut placed = Vec::new();
        for row in rows {
            if self.is_removed(&row.id)? {
                continue;
            }
            let owner = self.owner_of(row.identity.as_deref())?.filter(|owner| *owner != row.id);
            if let Some(owner) = owner {
                ids.insert(row.id, owner);
                continue;
            }
            let find = "SELECT COALESCE(old_rev, rev) FROM rows WHERE id = ?";
            let known: Option<i64> = self.change.query_row(find, [&row.id], |row| row.get(0)).optional()?;
            if known.is_some_and(|known| !is_same || known >= row.rev) {
                continue;
            }
            self.change.execute(
                "INSERT OR REPLACE INTO rows (id, kind, position, fields, identity, rev, old_rev)
                    VALUES (?, ?, ?, ?, ?, ?, ?)",
                params![
                    row.id,
                    row.kind,
                    row.position,
                    Value::from(row.fields).to_string(),
                    row.identity,
                    self.rev,
                    is_same.then_some(row.rev)
                ],
            )?;
            placed.push((row.id, row.parent));
        }
        for (id, parent) in placed {
            let parent = self.present(parent.map(|parent| ids.get(&parent).cloned().unwrap_or(parent)))?;
            // Another window can have moved the parent under this row.
            let parent = match parent {
                Some(parent) if self.is_below(&parent, &id)? => None,
                parent => parent,
            };
            self.change.execute("UPDATE rows SET parent = ? WHERE id = ?", params![parent, id])?;
        }
        for part in parts {
            self.restore_part(part, &ids, is_same)?;
        }
        Ok(json!({ "ids": ids }))
    }

    fn restore_part(&self, part: StoredPart, ids: &NewIds, is_same: bool) -> Result<()> {
        let row = ids.get(&part.row).unwrap_or(&part.row);
        let find = "SELECT COALESCE(old_rev, rev) FROM parts WHERE row = ? AND key = ?";
        let known: Option<i64> = self.change.query_row(find, [row, &part.key], |row| row.get(0)).optional()?;
        if self.present(Some(row.clone()))?.is_none() || known.is_some_and(|known| !is_same || known >= part.rev) {
            return Ok(());
        }
        let text = (!part.value.is_null()).then(|| part.value.to_string());
        self.change.execute(
            "INSERT OR REPLACE INTO parts (row, key, value, rev, old_rev, expires) VALUES (?, ?, ?, ?, ?, ?)",
            params![row, part.key, text, self.rev, is_same.then_some(part.rev), part.expires],
        )?;
        Ok(())
    }
}
