//! What differs between the systems: connections, private files, links, the terminal and the start of programs.

use std::{
    env,
    path::{Path, PathBuf},
};

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;

/// Where the installers of the agents put their programs. The user can install an agent while the host runs, and not
/// each installer changes `PATH`. So the host looks there after `PATH`.
fn folders_of_agents() -> Vec<PathBuf> {
    let mut folders = Vec::new();
    if let Some(home) = env::home_dir() {
        // The components, because the user sees the path, and Windows would keep each `/` between its `\`.
        folders.extend(
            [".local/bin", ".pi/agent/bin", ".opencode/bin"]
                .map(|folder| home.components().chain(Path::new(folder).components()).collect::<PathBuf>()),
        );
    }
    if cfg!(windows) {
        let below = |variable, folder| Some(PathBuf::from(env::var_os(variable)?).join(folder));
        folders.extend(below("LOCALAPPDATA", r"Programs\OpenAI\Codex\bin"));
        // npm puts the commands of all its programs there.
        folders.extend(below("APPDATA", "npm"));
    }
    folders
}
