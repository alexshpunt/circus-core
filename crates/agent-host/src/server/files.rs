//! The files of this machine, for an interface that shows them. It can run on another machine.

use std::{
    env, fs, io,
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
use serde::{Deserialize, Serialize};
use tokio::task::spawn_blocking;
use tower_http::services::ServeFile;

use super::Failure;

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
    fn whole_path(&self, home: &Path) -> PathBuf {
        let from_home = |path: &Path| path.strip_prefix("~").map_or_else(|_| path.to_owned(), |rest| home.join(rest));
        without_dots(&home.join(from_home(&self.within)).join(from_home(&self.path)))
    }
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
    fn a_path_starts_where_its_writer_means() {
        let whole = |path: &str, within: &str| {
            let wanted = Wanted { path: path.into(), within: within.into() };
            wanted.whole_path(Path::new("/home/ann")).to_str().unwrap().to_owned()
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
            assert_eq!(whole(path, within), expected, "{path} in {within}");
        }
    }
}
