//! Finds the extensions that add commands: one folder for each, with a script for Node.js.

use std::{
    collections::BTreeMap,
    fs::{self, Metadata},
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::{Context, Result};
use ignore::WalkBuilder;
use serde::Deserialize;
use serde_json::Value;

use super::Problem;
use crate::{extensions::skills, name::Name};

/// The script of an extension that names no other one.
pub const MAIN: &str = "core.ts";
/// The first two have thousands of files, and a new package changes `package.json` too. The commands do not use the texts
/// for the agents.
const NOT_WATCHED: [&str; 3] = ["node_modules", ".git", skills::FOLDER];

/// An extension as its files are now. After a change it is not equal to its former self.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub name: Name,
    pub folder: PathBuf,
    pub main: PathBuf,
    pub is_built_in: bool,
    /// How its stored keys are named. Extensions of two projects can have the same name.
    pub id: String,
    files: Vec<(PathBuf, u64, Option<SystemTime>)>,
}

impl Source {
    pub fn with_id(self, id: String) -> Self {
        Self { id, ..self }
    }
}

#[derive(Default, Deserialize)]
struct Package {
    #[serde(default)]
    circus: Part,
}

#[derive(Default, Deserialize)]
struct Part {
    /// Without it, the name of the folder.
    name: Option<Name>,
    core: Option<PathBuf>,
    /// Agents for the lists of the user, by their names. [`crate::registered`] reads them.
    #[serde(default)]
    agents: BTreeMap<String, Value>,
}

/// The agents that one extension brings.
pub struct Agents {
    pub extension: String,
    pub folder: PathBuf,
    pub file: PathBuf,
    pub agents: BTreeMap<String, Value>,
}

/// The agents of all extensions in the folder, in the order of their names. [`find`] tells about a broken one.
pub fn agents_in(folder: &Path) -> Vec<Agents> {
    let agents = folders_in(folder).into_iter().filter_map(|folder| {
        let file = folder.join("package.json");
        let Part { name, agents, .. } = read_part(&file).ok().filter(|part| !part.agents.is_empty())?;
        let extension = name.map_or_else(|| name_of(&folder), |name| name.to_string());
        Some(Agents { extension, folder, file, agents })
    });
    agents.collect()
}

pub fn folders_in(folder: &Path) -> Vec<PathBuf> {
    // Most users have no such folder.
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let mut folders: Vec<_> = entries.map(|entry| entry.path()).filter(|path| path.is_dir()).collect();
    folders.sort();
    folders
}

pub fn name_of(folder: &Path) -> String {
    folder.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// The extensions in the folder in the order of their names, without those that have no part for the core.
pub fn find(folder: &Path, is_built_in: bool) -> (Vec<Source>, Vec<Problem>) {
    let mut sources = Vec::new();
    let mut problems = Vec::new();
    for folder in folders_in(folder) {
        match read(&folder, is_built_in) {
            Ok(source) => sources.extend(source),
            Err(error) => {
                problems.push(Problem { extension: name_of(&folder), message: format!("{error:#}") });
            }
        }
    }
    (sources, problems)
}

/// Nothing if the extension has no part for the core.
pub fn read(folder: &Path, is_built_in: bool) -> Result<Option<Source>> {
    let part = read_part(&folder.join("package.json"))?;
    let main = folder.join(part.core.as_deref().unwrap_or(Path::new(MAIN)));
    if part.core.is_none() && !main.exists() {
        return Ok(None);
    }
    let name = match part.name {
        Some(name) => name,
        None => name_of(folder).try_into()?,
    };
    Ok(Some(Source { id: name.to_string(), name, folder: folder.to_owned(), main, is_built_in, files: files(folder) }))
}

fn read_part(package: &Path) -> Result<Part> {
    let context = || format!("read {}", package.display());
    let text = match fs::read_to_string(package) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Part::default()),
        text => text.with_context(context)?,
    };
    Ok(serde_json::from_str::<Package>(&text).with_context(context)?.circus)
}

/// The size and the time of each file. One that goes away meanwhile is a change as well.
fn files(folder: &Path) -> Vec<(PathBuf, u64, Option<SystemTime>)> {
    let is_watched = |name: &std::ffi::OsStr| !NOT_WATCHED.iter().any(|other| name == *other);
    let walk = WalkBuilder::new(folder)
        .standard_filters(false)
        // The user can keep an extension in its repository and link to it.
        .follow_links(true)
        .sort_by_file_path(Path::cmp)
        .filter_entry(move |entry| is_watched(entry.file_name()))
        .build();
    let files = walk.flatten().filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()));
    files
        .map(|entry| {
            let facts = entry.metadata().ok();
            let changed = facts.as_ref().and_then(|facts| facts.modified().ok());
            (entry.into_path(), facts.as_ref().map_or(0, Metadata::len), changed)
        })
        .collect()
}
