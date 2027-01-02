//! What goes with a project that the user deletes for good.

use anyhow::Result;
use rusqlite::{Connection, params};

use super::{MEMORY, Memory, former::forget};

const OF_PROJECT: &str = "catalog IN (SELECT id FROM memory_catalogs WHERE project = ?)";

impl Memory {
    /// How many records the project has, without the deleted ones.
    pub fn count_of(&self, project: &str) -> Result<i64> {
        self.work.read(|database| {
            let find = format!("SELECT COUNT(*) FROM memory_records WHERE NOT is_deleted AND {OF_PROJECT}");
            Ok(database.query_row(&find, [project], |row| row.get(0))?)
        })
    }

    /// Removes the catalogs of these projects with all their records and versions. It cannot be undone.
    pub fn remove_projects(&self, projects: &[String]) -> Result<()> {
        self.work.change(&MEMORY, |change| {
            for project in projects {
                let records = records_of(change, project)?;
                for (id, number) in &records {
                    forget(change, id, *number)?;
                }
                // A record that went to another project keeps its versions from there.
                let versions = format!("DELETE FROM memory_versions WHERE {OF_PROJECT}");
                change.execute(&versions, [project])?;
                change.execute("DELETE FROM memory_catalogs WHERE project = ?", params![project])?;
                change.tell_again(records.into_iter().map(|(id, _)| id));
            }
            Ok(())
        })
    }
}

fn records_of(database: &Connection, project: &str) -> Result<Vec<(String, i64)>> {
    let mut find = database.prepare(&format!("SELECT id, number FROM memory_records WHERE {OF_PROJECT}"))?;
    Ok(find.query_map([project], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<rusqlite::Result<_>>()?)
}
