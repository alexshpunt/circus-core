//! The logins of an ACP v1 agent. Some agents, such as Cursor, keep a login only in the process that got it. Each session
//! has a process of its own, so this process logs in again in the same way.

use std::{
    fs,
    path::{Path, PathBuf},
};

/// The method of the last login that worked. It is no secret: the agent itself keeps the account.
#[derive(Clone)]
pub struct KnownLogin(PathBuf);

impl KnownLogin {
    pub fn in_file(file: &Path) -> Self {
        Self(file.to_owned())
    }

    pub fn method(&self) -> Option<String> {
        fs::read_to_string(&self.0).ok()
    }

    /// Without the file, the user logs in again after the next start of the agent.
    pub fn keep(&self, method: &str) {
        let folder = self.0.parent().expect("the file is in a folder");
        if let Err(error) = fs::create_dir_all(folder).and_then(|()| fs::write(&self.0, method)) {
            eprintln!("The login with {method} does not stay: {error}");
        }
    }
}
