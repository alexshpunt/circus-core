//! The extensions in the folders of projects. Such a folder can come from anywhere, so nothing of an extension counts
//! before the user trusts it: until then, the host reads only its name.

use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::commands::{self, Problem};
use crate::name::Name;

/// A project around a chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// Its row in the list.
    pub row: String,
    /// Nothing if it has none of its own on this computer.
    pub folder: Option<PathBuf>,
}

/// What a chat gets from the projects around it.
#[derive(Clone, Debug, Default)]
pub struct Around {
    /// The instructions of the user for these projects.
    pub instructions: String,
    /// The nearest one first.
    pub projects: Vec<Place>,
}

/// An extension in the folder of a project, as far as the host knows it without trust.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub name: Name,
    /// The name that the user sees.
    pub title: Option<String>,
    /// The real one, behind all links: the trust counts for it. Another folder behind the same link asks again.
    pub folder: PathBuf,
}

/// What the projects around a chat change for it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    /// The extensions that they add, the ones of the nearest project first.
    pub added: Vec<Found>,
    /// The names of the extensions for all projects that are off here.
    pub off: Vec<String>,
}

#[derive(Default, Deserialize)]
struct Package {
    #[serde(default)]
    circus: Part,
}

#[derive(Default, Deserialize)]
struct Part {
    name: Option<Name>,
    title: Option<String>,
}

impl Found {
    /// Two projects can have different extensions with one name. This tells them apart, also in the name of a folder. The
    /// name of another extension cannot have the character `@`.
    pub fn id(&self) -> String {
        let hash = format!("{:x}", Sha256::digest(self.folder.to_string_lossy().as_bytes()));
        format!("{}@{}", self.name, &hash[..16])
    }

    fn read(folder: &Path) -> Result<Self> {
        let path = folder.join("package.json");
        let context = || format!("read {}", path.display());
        let Part { name, title } = match fs::read_to_string(&path) {
            // One that has only commands needs no such file.
            Err(error) if error.kind() == io::ErrorKind::NotFound => Part::default(),
            text => serde_json::from_str::<Package>(&text.with_context(context)?).with_context(context)?.circus,
        };
        let name = match name {
            Some(name) => name,
            None => commands::name_of(folder).try_into()?,
        };
        let real = dunce::canonicalize(folder).with_context(|| format!("find {}", folder.display()))?;
        Ok(Self { name, title, folder: real })
    }
}

/// The extensions in the folder of a project, in the order of their folders. Of two with one name, the first one counts.
pub fn find(project: &Path) -> (Vec<Found>, Vec<Problem>) {
    let (mut found, mut problems) = (Vec::new(), Vec::new());
    let mut names = HashSet::new();
    for folder in commands::folders_in(&project.join(commands::FOLDER)) {
        match Found::read(&folder) {
            Ok(one) if names.insert(one.name.clone()) => found.push(one),
            Ok(one) => problems.push(Problem {
                extension: commands::name_of(&folder),
                message: format!("another extension of this project has the name {} already", one.name),
            }),
            Err(error) => {
                problems.push(Problem { extension: commands::name_of(&folder), message: format!("{error:#}") });
            }
        }
    }
    (found, problems)
}
