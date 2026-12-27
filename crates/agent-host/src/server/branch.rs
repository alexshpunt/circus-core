//! The Git branch of a folder. An interface asks for it again and again, so the answer comes from two small files and
//! not from a Git process.

use std::{
    env, fs,
    path::{Path, PathBuf},
};

use axum::{Json, extract::Query};
use serde::Serialize;
use tokio::task::spawn_blocking;

use super::files::Wanted;

/// As many digits of a commit as Git shows.
const SHORT_COMMIT: usize = 7;

#[derive(Serialize)]
pub struct CheckedOut {
    /// The start of the commit, if no branch is checked out. `None` outside of a repository.
    branch: Option<String>,
}

pub async fn tell(Query(wanted): Query<Wanted>) -> Json<CheckedOut> {
    let folder = wanted.whole_path(&env::home_dir().unwrap_or_default());
    let branch = spawn_blocking(move || branch_of(&folder));
    Json(CheckedOut { branch: branch.await.expect("no code panics while it looks for a branch") })
}

fn branch_of(folder: &Path) -> Option<String> {
    let head = fs::read_to_string(git_folder(folder)?.join("HEAD")).ok()?;
    let head = head.trim_end();
    match head.strip_prefix("ref: ") {
        Some(name) => Some(name.strip_prefix("refs/heads/").unwrap_or(name).to_owned()),
        None => head.get(..SHORT_COMMIT).map(str::to_owned),
    }
}

fn git_folder(folder: &Path) -> Option<PathBuf> {
    let git = folder.ancestors().map(|folder| folder.join(".git")).find(|git| git.exists())?;
    if git.is_dir() {
        return Some(git);
    }
    // A worktree or a submodule has a file with the place.
    let place = fs::read_to_string(&git).ok()?;
    let place = place.strip_prefix("gitdir: ")?.trim_end();
    Some(git.with_file_name("").join(place))
}
