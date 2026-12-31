//! The folder in which new work in a project begins, as the windows choose it.

use std::collections::HashSet;

use anyhow::Result;
use rusqlite::OptionalExtension;

use super::List;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Folder {
    Here(String),
    /// The project works on another computer.
    Elsewhere,
    /// Neither the project nor one around it has a folder, and no chat began there.
    Unknown,
}

const FIND: &str = "SELECT parent, nullif(fields ->> 'folder', ''), fields ->> '$.lastLaunch.folder',
    nullif(fields ->> '$.lastLaunch.machine', '') FROM rows WHERE id = ?";

impl List {
    /// The one that the user chose for the project, or that of its last chat, or that of the nearest project around it.
    pub fn folder_of(&self, project: &str) -> Result<Folder> {
        self.file.with(|database| {
            let (mut next, mut seen) = (Some(project.to_owned()), HashSet::new());
            while let Some(id) = next.take().filter(|id| seen.insert(id.clone())) {
                let read = |row: &rusqlite::Row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?));
                let found = database.query_row(FIND, [&id], read).optional()?;
                let Some((parent, chosen, last, machine)) = found else { break };
                if Option::<String>::is_some(&machine) {
                    return Ok(Folder::Elsewhere);
                }
                if let Some(folder) = Option::<String>::or(chosen, last) {
                    return Ok(Folder::Here(folder));
                }
                next = parent;
            }
            Ok(Folder::Unknown)
        })
    }
}
