//! The memory had a personal part of the user, and each clown had a part of its own. Now it has only a global part and one
//! for each project. An older host can write into the former parts again, so each start looks for them.

use std::{collections::HashMap, fmt::Write as _, io::Write as _, path::Path};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

use super::{MEMORY, Memory, Place, tables};
use crate::{
    list::{CLOWNS, Chat},
    platform,
    work::Change,
};

impl Memory {
    /// The records of a clown go to the project of the clowns. A personal record goes to the project of the chat that
    /// stored it, as `project_of` tells it. The rest leaves the memory for the new `file`, because no agent may
    /// read it.
    pub fn leave_former_parts(&self, project_of: impl Fn(&Chat) -> Option<String>, file: &Path) -> Result<()> {
        if !self.work.read(has_former_parts)? {
            return Ok(());
        }
        self.work.change(&MEMORY, |change| {
            change.execute("UPDATE memory_catalogs SET project = ?, clown = NULL WHERE clown IS NOT NULL", [CLOWNS])?;
            let personal = "catalog IN (SELECT id FROM memory_catalogs WHERE project IS NULL) ORDER BY number";
            let mut rest = String::new();
            for record in tables::records(change, personal, [])? {
                if let Some(project) = record.from.as_ref().and_then(&project_of) {
                    give(change, &record.id, &Place::Project(project))?;
                    continue;
                }
                let content = &record.content;
                if !content.is_deleted {
                    let catalog = tables::catalog(change, &content.catalog)?.name;
                    let (name, summary, text) = (&content.name, &content.summary, &content.text);
                    write!(
                        rest,
                        "## {catalog} / {name}\n\n{}, m{}. {summary}\n\n{text}\n\n",
                        content.date, record.number
                    )?;
                }
                forget(change, &record.id, record.number)?;
            }
            change.execute("DELETE FROM memory_catalogs WHERE project IS NULL", [])?;
            if !rest.is_empty() {
                let mut kept =
                    platform::create_private_file(file).with_context(|| format!("open {}", file.display()))?;
                kept.write_all(rest.as_bytes())?;
                kept.sync_all()?;
            }
            Ok(())
        })
    }
}

fn has_former_parts(database: &Connection) -> Result<bool> {
    let find = "SELECT 1 FROM memory_catalogs WHERE project IS NULL OR clown IS NOT NULL LIMIT 1";
    Ok(database.query_row(find, [], |_| Ok(())).optional()?.is_some())
}

/// The versions go along, so an undo does not bring the record back into a former part.
fn give(change: &mut Change, record: &str, place: &Place) -> Result<()> {
    let mut find = change.prepare(
        "SELECT DISTINCT catalog FROM memory_versions JOIN memory_catalogs ON memory_catalogs.id = catalog
            WHERE record = ? AND project IS NULL",
    )?;
    let former: Vec<String> = find.query_map([record], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
    drop(find);
    let mut new = HashMap::new();
    for id in former {
        let catalog = tables::catalog(change, &id)?;
        let known = tables::catalog_with(change, place, &catalog.name)?;
        let to = match known {
            Some(known) => known,
            None => tables::add_catalog(change, place, catalog.name, catalog.description)?,
        };
        new.insert(id, to.id);
    }
    for (from, to) in new {
        change
            .execute("UPDATE memory_records SET catalog = ? WHERE id = ? AND catalog = ?", params![to, record, from])?;
        change.execute(
            "UPDATE memory_versions SET catalog = ? WHERE record = ? AND catalog = ?",
            params![to, record, from],
        )?;
    }
    Ok(())
}

fn forget(change: &Change, record: &str, number: i64) -> Result<()> {
    change.execute("DELETE FROM memory_records WHERE id = ?", [record])?;
    change.execute("DELETE FROM memory_versions WHERE record = ?", [record])?;
    change.execute("DELETE FROM memory_links WHERE source = ?1 OR target = ?1", [record])?;
    change.execute("DELETE FROM memory_words WHERE rowid = ?", [number])?;
    change.execute("DELETE FROM memory_meanings WHERE number = ?", [number])?;
    Ok(())
}
