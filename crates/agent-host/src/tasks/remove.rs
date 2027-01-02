//! What goes with a project that the user deletes for good.

use anyhow::Result;
use rusqlite::Connection;

use super::{TASKS, Tasks};

/// A chat keeps its own steps, and a task of another project only loses its link.
const REMOVE: [&str; 6] = [
    "DELETE FROM task_links WHERE ?1 IN (task, other)",
    "DELETE FROM task_steps WHERE owner = ?1",
    "DELETE FROM task_log WHERE task = ?1",
    "DELETE FROM task_linear WHERE id = ?1",
    "UPDATE tasks SET parent = NULL WHERE parent = ?1",
    "DELETE FROM tasks WHERE id = ?1",
];

impl Tasks {
    pub fn count_of(&self, project: &str) -> Result<i64> {
        self.work.read(|database| {
            Ok(database.query_row("SELECT COUNT(*) FROM tasks WHERE project = ?", [project], |row| row.get(0))?)
        })
    }

    /// Removes the tasks and the milestones of these projects. Issues in Linear stay there. It cannot be undone.
    pub fn remove_projects(&self, projects: &[String]) -> Result<()> {
        self.work.change(&TASKS, |change| {
            for project in projects {
                // First the link to Linear, or else the next round would bring the tasks back.
                change.execute("DELETE FROM task_linear_projects WHERE project = ?", [project])?;
                for table in ["tasks", "task_milestones"] {
                    let ids = ids_of(change, table, project)?;
                    for id in ids.iter().filter(|_| table == "tasks") {
                        for remove in REMOVE {
                            change.execute(remove, [id])?;
                        }
                    }
                    change.tell_again(ids);
                }
                change.execute("DELETE FROM task_milestones WHERE project = ?", [project])?;
            }
            // The prefix stays, so that a new project does not use the old numbers again.
            Ok(())
        })
    }
}

fn ids_of(database: &Connection, table: &str, project: &str) -> Result<Vec<String>> {
    let mut find = database.prepare(&format!("SELECT id FROM {table} WHERE project = ?"))?;
    Ok(find.query_map([project], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?)
}
