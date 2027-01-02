//! The extensions that the interface brings with it, and the files of their part for the core.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Error, Result, bail};
use serde::Deserialize;

use super::Extension;

/// The folder with these files, beside the list of the extensions. `agents::brought` of the core looks into it.
pub const FOLDER: &str = "brought";
/// The list, in the folder of the host.
pub const LIST: &str = "extensions.json";

/// An extension as the interface sends it.
#[derive(Debug, Deserialize)]
pub struct Brought {
    #[serde(flatten)]
    pub extension: Extension,
    /// The text of each file that Node.js needs for its commands. Without them it has no commands.
    #[serde(default)]
    pub files: Files,
}

type Files = BTreeMap<InnerPath, String>;

/// A path that does not leave its folder.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(try_from = "PathBuf")]
pub struct InnerPath(PathBuf);

impl TryFrom<PathBuf> for InnerPath {
    type Error = Error;

    fn try_from(path: PathBuf) -> Result<Self, Error> {
        let is_inside = path.components().all(|part| matches!(part, Component::Normal(_)));
        if !is_inside || path.file_name().is_none() {
            bail!("the file {} is not in the folder of its extension", path.display());
        }
        Ok(Self(path))
    }
}

/// Makes the folder hold the files of these extensions and nothing else. What is the same already stays untouched,
/// because a new file starts Node.js again.
pub fn write_files(folder: &Path, all: &[Brought]) -> Result<()> {
    let wanted: BTreeMap<_, _> = all
        .iter()
        .filter(|brought| !brought.files.is_empty())
        .map(|brought| (folder.join(brought.extension.name.to_string()), &brought.files))
        .collect();
    let context = || format!("write {}", folder.display());
    for old in read_folder(folder).with_context(context)? {
        if !wanted.contains_key(&old) {
            fs::remove_dir_all(&old).with_context(context)?;
        }
    }
    for (folder, files) in wanted {
        replace(&folder, files).with_context(context)?;
    }
    Ok(())
}

fn replace(folder: &Path, files: &Files) -> io::Result<()> {
    if read_files(folder, folder)?.is_some_and(|there| there == *files) {
        return Ok(());
    }
    if folder.exists() {
        fs::remove_dir_all(folder)?;
    }
    for (InnerPath(path), text) in files {
        let path = folder.join(path);
        fs::create_dir_all(path.parent().expect("the path is inside of the folder"))?;
        fs::write(path, text)?;
    }
    Ok(())
}

/// Nothing if a file is no text, so that it differs from all that an interface can bring.
fn read_files(root: &Path, folder: &Path) -> io::Result<Option<Files>> {
    let mut files = Files::new();
    for path in read_folder(folder)? {
        if path.is_dir() {
            let Some(inner) = read_files(root, &path)? else { return Ok(None) };
            files.extend(inner);
        } else {
            let Ok(text) = String::from_utf8(fs::read(&path)?) else { return Ok(None) };
            let inner = path.strip_prefix(root).expect("the walk began at the root");
            files.insert(InnerPath(inner.to_owned()), text);
        }
    }
    Ok(Some(files))
}

fn read_folder(folder: &Path) -> io::Result<Vec<PathBuf>> {
    match fs::read_dir(folder) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        entries => entries?.map(|entry| Ok(entry?.path())).collect(),
    }
}
