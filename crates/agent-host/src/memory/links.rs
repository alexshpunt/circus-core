//! A text names another record as `[[m12]]`. The number stays when that record gets another name or place.

use std::collections::BTreeSet;

use anyhow::Result;
use rusqlite::{Connection, params};

use super::{Links, Record, Refused, Rights, tables};
use crate::work::Change;

fn numbers(text: &str) -> BTreeSet<i64> {
    let ends = text.split("[[m").skip(1).filter_map(|rest| rest.split_once("]]"));
    ends.filter_map(|(number, _)| number.parse().ok()).collect()
}

/// The IDs of the records that the text names and that exist.
pub fn known(database: &Connection, text: &str) -> Result<Vec<String>> {
    let found = numbers(text).into_iter().map(|number| Ok(tables::record(database, number)?.map(|record| record.id)));
    Ok(found.collect::<Result<Vec<_>>>()?.into_iter().flatten().collect())
}

/// As [known], but a new link must lead to a record that the caller can read. A wrong number would mislead each reader.
pub fn targets(database: &Connection, own: Option<&Record>, text: &str, rights: &Rights) -> Result<Vec<String>> {
    let old = own.map(|own| numbers(&own.content.text)).unwrap_or_default();
    for number in numbers(text).difference(&old) {
        let target = tables::record(database, *number)?;
        if !target.is_some_and(|target| !target.content.is_deleted && (rights.reads)(&target.project)) {
            return Err(Refused(format!("The text links to m{number}. {}", Refused::missing(*number))).into());
        }
    }
    known(database, text)
}

pub fn stored(database: &Connection, id: &str) -> Result<Vec<String>> {
    let mut find = database.prepare_cached("SELECT target FROM memory_links WHERE source = ?")?;
    Ok(find.query_map([id], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?)
}

pub fn save(change: &Change, id: &str, targets: &[String]) -> Result<()> {
    change.execute("DELETE FROM memory_links WHERE source = ?", [id])?;
    for target in targets.iter().filter(|target| *target != id) {
        change.execute("INSERT INTO memory_links (source, target) VALUES (?, ?)", params![id, target])?;
    }
    Ok(())
}

pub fn of(database: &Connection, record: &Record) -> Result<Links> {
    let to = "NOT is_deleted AND id IN (SELECT target FROM memory_links WHERE source = ?) ORDER BY name";
    let from = "NOT is_deleted AND id IN (SELECT source FROM memory_links WHERE target = ?) ORDER BY name";
    Ok(Links { to: tables::records(database, to, [&record.id])?, from: tables::records(database, from, [&record.id])? })
}
