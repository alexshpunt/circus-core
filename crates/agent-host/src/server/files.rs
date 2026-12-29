//! The files of this machine, for an interface that shows them. It can run on another machine.

use std::{
    env,
    ffi::OsStr,
    fs, io,
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};

use axum::{
    Json,
    body::Body,
    extract::{Query, Request},
    http::StatusCode,
    response::Response,
};
use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};
use tokio::task::spawn_blocking;
use tower_http::services::ServeFile;

use super::Failure;

/// A home folder can have millions of files. The list is for a search by name, and more names would only slow it down.
const MAX_NAMES: usize = 100_000;

#[derive(Deserialize)]
pub struct Wanted {
    /// A path as an agent writes it: absolute, from the home, or from `within`.
    path: PathBuf,
    /// The folder of the chat.
    #[serde(default)]
    within: PathBuf,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Found {
    Folder {
        path: PathBuf,
        entries: Vec<Entry>,
    },
    File {
        path: PathBuf,
        size: u64,
        /// In milliseconds. An interface learns from it that the file changed.
        modified: u128,
    },
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Entry {
    name: String,
    folder: bool,
}

/// Tells what is at the path. A folder comes with the names in it, but not with those in its own folders: a project
/// can have a million files.
pub async fn describe(Query(wanted): Query<Wanted>) -> Result<Json<Found>, Failure> {
    Ok(Json(find(wanted).await?))
}

#[derive(Serialize)]
pub struct Names {
    /// From the folder on.
    names: Vec<String>,
    /// Some files are missing, because there are too many.
    cut: bool,
}

/// Names all files in a folder and in its folders, for a search. What Git ignores is left out.
pub async fn names(Query(wanted): Query<Wanted>) -> Result<Json<Names>, Failure> {
    let folder = match find(wanted).await? {
        Found::Folder { path, .. } => path,
        Found::File { path, .. } => return Err(Failure::of_file(&path, &io::ErrorKind::NotADirectory.into())),
    };
    let names = spawn_blocking(move || Names::within(&folder, MAX_NAMES));
    Ok(Json(names.await.expect("no code panics while it walks through a folder")))
}

/// Sends the bytes of a file. A player asks for a part of a film with the header `range`.
pub async fn read(Query(wanted): Query<Wanted>, request: Request) -> Result<Response, Failure> {
    let path = match find(wanted).await? {
        Found::File { path, .. } => path,
        Found::Folder { path, .. } => return Err(Failure::of_file(&path, &io::ErrorKind::IsADirectory.into())),
    };
    let answer = ServeFile::new(&path).try_call(request).await.map_err(|error| Failure::of_file(&path, &error))?;
    Ok(answer.map(Body::new))
}

async fn find(wanted: Wanted) -> Result<Found, Failure> {
    let path = wanted.whole_path(&env::home_dir().unwrap_or_default());
    let found = spawn_blocking(move || Found::at(&path).map_err(|error| Failure::of_file(&path, &error)));
    found.await.expect("no code panics while it looks at a file")
}

impl Wanted {
    pub fn whole_path(&self, home: &Path) -> PathBuf {
        without_dots(&home.join(from_home(&self.within, home)).join(from_home(&self.path, home)))
    }
}

/// The path with the home in place of `~`.
pub fn from_home(path: &Path, home: &Path) -> PathBuf {
    path.strip_prefix("~").map_or_else(|_| path.to_owned(), |rest| home.join(rest))
}

/// One file gets one name. A link keeps its own, because the user knows the file by it.
fn without_dots(path: &Path) -> PathBuf {
    let mut clean = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            part => clean.push(part),
        }
    }
    clean
}

impl Found {
    fn at(path: &Path) -> io::Result<Self> {
        let facts = fs::metadata(path)?;
        if facts.is_dir() {
            return Ok(Self::Folder { path: path.to_owned(), entries: entries_of(path)? });
        }
        // Nobody knows when the read of a pipe or a device ends.
        if !facts.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a file or a folder"));
        }
        let modified = facts.modified()?.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
        Ok(Self::File { path: path.to_owned(), size: facts.len(), modified })
    }
}

impl Names {
    fn within(folder: &Path, most: usize) -> Self {
        let is_git = |name: &OsStr| name == ".git";
        let walk = WalkBuilder::new(folder).hidden(false).filter_entry(move |entry| !is_git(entry.file_name())).build();
        // A folder that nobody may read has no names. The others still count.
        let files = walk.flatten().filter(|entry| entry.file_type().is_some_and(|kind| !kind.is_dir()));
        let mut names = files.filter_map(|file| {
            let parts = file.path().strip_prefix(folder).ok()?.iter().map(OsStr::to_str);
            Some(parts.collect::<Option<Vec<_>>>()?.join("/"))
        });

        let mut first: Vec<_> = names.by_ref().take(most).collect();
        first.sort();
        Self { names: first, cut: names.next().is_some() }
    }
}

fn entries_of(folder: &Path) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        // A link counts as what it points to. A broken one has nothing to show.
        let Ok(facts) = fs::metadata(entry.path()) else { continue };
        // JSON has no way to write a name that is not Unicode.
        let Ok(name) = entry.file_name().into_string() else { continue };
        if facts.is_dir() || facts.is_file() {
            entries.push(Entry { name, folder: facts.is_dir() });
        }
    }
    entries.sort_by(|one, other| one.name.cmp(&other.name));
    Ok(entries)
}

impl Failure {
    fn of_file(path: &Path, error: &io::Error) -> Self {
        let status = match error.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => StatusCode::NOT_FOUND,
            io::ErrorKind::PermissionDenied => StatusCode::FORBIDDEN,
            io::ErrorKind::IsADirectory | io::ErrorKind::InvalidInput => StatusCode::BAD_REQUEST,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self { status, message: format!("{}: {error}", path.display()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_list_of_names_is_cut() {
        let folder = env::temp_dir().join(format!("circus-names-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        for name in ["one", "two", "three"] {
            fs::write(folder.join(name), "").unwrap();
        }

        let (some, all) = (Names::within(&folder, 2), Names::within(&folder, 3));
        fs::remove_dir_all(&folder).unwrap();
        assert_eq!((some.names.len(), some.cut), (2, true));
        assert_eq!((all.names, all.cut), (["one", "three", "two"].map(str::to_owned).to_vec(), false));
    }

    #[test]
    fn a_path_starts_where_its_writer_means() {
        let whole = |path: &str, within: &str| {
            let wanted = Wanted { path: path.into(), within: within.into() };
            wanted.whole_path(Path::new("/home/ann"))
        };
        for (path, within, expected) in [
            ("src/pay.js", "/work/shop", "/work/shop/src/pay.js"),
            ("src/pay.js", "~/dev/shop", "/home/ann/dev/shop/src/pay.js"),
            ("./docs/../notes.md", "~/dev/shop", "/home/ann/dev/shop/notes.md"),
            ("../api/readme.md", "~/dev/shop", "/home/ann/dev/api/readme.md"),
            ("~/notes.md", "/work/shop", "/home/ann/notes.md"),
            ("/etc/hosts", "/work/shop", "/etc/hosts"),
            ("~", "", "/home/ann"),
            ("", "/work/shop", "/work/shop"),
            ("~draft.md", "/work", "/work/~draft.md"),
        ] {
            assert_eq!(whole(path, within), Path::new(expected), "{path} in {within}");
        }
    }
}
