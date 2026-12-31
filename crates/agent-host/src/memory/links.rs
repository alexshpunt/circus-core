//! A text names another record as `[[m12]]`. The number stays when that record gets another name or place. A writer can also
//! name a record of the same place by its catalog and its name, such as `[[notes/Retries]]`. The stored text has the number.

use std::collections::{BTreeSet, HashMap};

use anyhow::Result;
use rusqlite::{Connection, params};

use super::{Links, Place, Record, Refused, Rights, tables};
use crate::work::Change;

/// The records of one place by their names and by their numbers.
pub struct Names {
    numbers: HashMap<String, i64>,
    names: HashMap<i64, String>,
}

impl Names {
    pub fn of(database: &Connection, place: &Place) -> Result<Self> {
        let mut find = database.prepare_cached(
            "SELECT number, memory_catalogs.name || '/' || memory_records.name AS name, project, clown
                FROM memory_records JOIN memory_catalogs ON memory_catalogs.id = catalog WHERE NOT is_deleted",
        )?;
        let all = find.query_map([], |row| Ok((tables::place(row)?, row.get("number")?, row.get("name")?)))?;
        let mut names: HashMap<i64, String> = HashMap::new();
        for row in all {
            let (own, number, name): (Place, i64, String) = row?;
            if own == *place {
                names.insert(number, name);
            }
        }
        Ok(Self { numbers: names.iter().map(|(number, name)| (name.clone(), *number)).collect(), names })
    }

    /// A name that no record has stays as it is.
    pub fn to_numbers(&self, text: &str) -> String {
        replaced(text, |name| self.numbers.get(name).map(|number| format!("m{number}")))
    }

    pub fn to_names(&self, text: &str) -> String {
        replaced(text, |id| self.names.get(&id.strip_prefix('m')?.parse().ok()?).cloned())
    }
}

/// Gives each link another target, or leaves it.
fn replaced(text: &str, new: impl Fn(&str) -> Option<String>) -> String {
    let mut parts = text.split("[[");
    let mut all = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        all.push_str("[[");
        match part.split_once("]]").and_then(|(target, rest)| Some((new(target)?, rest))) {
            Some((target, rest)) => all.extend([&target, "]]", rest]),
            None => all.push_str(part),
        }
    }
    all
}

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
        if !target.is_some_and(|target| !target.content.is_deleted && (rights.reads)(&target.place)) {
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
