//! The memory had a personal part of the user, and each clown had a part of its own. Now it has only a global part and one
//! for each project. An older host can write into the former parts again, so each start looks for them.

use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    io::Write as _,
    path::Path,
};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

use super::{MEMORY, Memory, Place, tables};
use crate::{
    list::{CLOWNS, Chat},
    platform,
    work::Change,
};

/// The catalogs of the former parts.
const FORMER: &str = "SELECT id FROM memory_catalogs WHERE project IS NULL OR clown IS NOT NULL";

impl Memory {
    /// The records of a clown go to the project of the clowns. A personal record goes to the project of the chat that
    /// stored it, as `project_of` tells it. The rest leaves the memory for the new `file`, because no agent may
    /// read it.
    pub fn leave_former_parts(&self, project_of: impl Fn(&Chat) -> Option<String>, file: &Path) -> Result<()> {
        if !self.work.read(has_former_parts)? {
            return Ok(());
        }
        self.work.change(&MEMORY, |change| {
            let touched = format!(
                "catalog IN ({FORMER}) OR id IN (SELECT record FROM memory_versions WHERE catalog IN ({FORMER}))
                    ORDER BY number"
            );
            let clowns: Vec<String> = {
                let mut find = change.prepare("SELECT id FROM memory_catalogs WHERE clown IS NOT NULL")?;
                find.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?
            };
            let is_former: HashSet<String> = {
                let mut find = change.prepare(FORMER)?;
                find.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?
            };
            let mut rest = String::new();
            for record in tables::records(change, &touched, [])? {
                let content = &record.content;
                let place = if clowns.contains(&content.catalog) {
                    Some(Place::Project(CLOWNS.to_owned()))
                } else if is_former.contains(&content.catalog) {
                    record.from.as_ref().and_then(&project_of).map(Place::Project)
                } else {
                    // Only its history is in a former part.
                    Some(record.place.clone())
                };
                if let Some(place) = place {
                    give(change, &record.id, &place)?;
                    continue;
                }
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
            change.execute("DELETE FROM memory_catalogs WHERE project IS NULL OR clown IS NOT NULL", [])?;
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
    Ok(database.query_row(FORMER, [], |_| Ok(())).optional()?.is_some())
}

/// The versions go along, so an undo does not bring the record back into a former part.
fn give(change: &mut Change, record: &str, place: &Place) -> Result<()> {
    let find = format!("SELECT DISTINCT catalog FROM memory_versions WHERE record = ? AND catalog IN ({FORMER})");
    let mut find = change.prepare(&find)?;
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

pub(super) fn forget(change: &Change, record: &str, number: i64) -> Result<()> {
    change.execute("DELETE FROM memory_records WHERE id = ?", [record])?;
    change.execute("DELETE FROM memory_versions WHERE record = ?", [record])?;
    change.execute("DELETE FROM memory_links WHERE source = ?1 OR target = ?1", [record])?;
    change.execute("DELETE FROM memory_words WHERE rowid = ?", [number])?;
    change.execute("DELETE FROM memory_meanings WHERE number = ?", [number])?;
    Ok(())
}
