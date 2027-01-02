//! The folder in which new work in a project begins, as the windows choose it.

use std::{
    collections::{HashMap, HashSet},
    env,
    path::{Path, PathBuf},
};

use anyhow::Result;
use rusqlite::OptionalExtension;

use super::List;
use crate::server::from_home;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Folder {
    Here(String),
    /// The project works on another computer.
    Elsewhere,
    /// Neither the project nor one around it has a folder, and no chat began there.
    Unknown,
}

// The windows store this computer as `laptop-wsl`, on each system, and every other one with its address.

const FIND: &str = "SELECT parent, nullif(fields ->> 'folder', ''), fields ->> '$.lastLaunch.folder',
    coalesce(fields ->> '$.lastLaunch.machine', '') NOT IN ('', 'laptop-wsl') FROM rows WHERE id = ?";

/// The projects that work on this computer in a folder of their own.
const FOLDERS: &str = "SELECT id, fields ->> 'folder' FROM rows WHERE kind = 'project'
    AND nullif(fields ->> 'folder', '') IS NOT NULL AND coalesce(fields ->> '$.lastLaunch.machine', '') IN ('', 'laptop-wsl')";

impl List {
    /// The project whose folder has this one in it. Of several, the innermost folder counts.
    pub fn project_with(&self, folder: &Path) -> Result<Option<String>> {
        let projects = self.own_folders()?.into_iter();
        let around = projects.filter(|(_, of)| is_within(folder, of));
        Ok(around.max_by_key(|(_, of)| of.components().count()).map(|(id, _)| id))
    }

    /// The projects that work on this computer in a folder of their own, by their rows.
    pub fn own_folders(&self) -> Result<HashMap<String, PathBuf>> {
        let home = env::home_dir().unwrap_or_default();
        let projects: Vec<(String, String)> = self.file.with(|database| {
            let mut find = database.prepare_cached(FOLDERS)?;
            Ok(find.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<rusqlite::Result<_>>()?)
        })?;
        Ok(projects.into_iter().map(|(id, of)| (id, from_home(of.as_ref(), &home))).collect())
    }

    /// The one that the user chose for the project, or that of its last chat, or that of the nearest project around it.
    pub fn folder_of(&self, project: &str) -> Result<Folder> {
        self.file.with(|database| {
            let (mut next, mut seen) = (Some(project.to_owned()), HashSet::new());
            while let Some(id) = next.take().filter(|id| seen.insert(id.clone())) {
                let read = |row: &rusqlite::Row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?));
                let found = database.query_row(FIND, [&id], read).optional()?;
                let Some((parent, chosen, last, is_elsewhere)) = found else { break };
                if is_elsewhere {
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

/// Windows does not tell capital letters apart.
fn is_within(folder: &Path, of: &Path) -> bool {
    let plain =
        |path: &Path| if cfg!(windows) { PathBuf::from(path.to_string_lossy().to_lowercase()) } else { path.into() };
    plain(folder).starts_with(plain(of))
}
