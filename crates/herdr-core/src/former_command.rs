//! The command was `hc` before it was `circus`. // fork-rename: keep
//! An older core cannot make the new name during its update, so the new one does it when it starts.

use crate::platform;
use std::io;
use std::path::{Path, PathBuf};

pub const COMMAND: &str = if cfg!(windows) { "circus.exe" } else { "circus" };
pub const FORMER: &str = if cfg!(windows) { "hc.exe" } else { "hc" }; // fork-rename: keep
const PROGRAM: &str = if cfg!(windows) { "herdr-core.exe" } else { "herdr-core" };

/// Gives the command of this core its new name, in its folder and where the installers put it.
pub fn rename(exe: &Path) {
    let installs = platform::default_install_candidates();
    for dir in installs.iter().map(PathBuf::as_path).chain([exe]).filter_map(Path::parent) {
        if let Err(error) = rename_in(dir, exe) {
            eprintln!("circus: cannot rename {}: {error}", dir.join(FORMER).display());
        }
    }
}

/// `exe`, or the program beside it if `exe` is the former command, which goes away.
pub fn lasting(exe: PathBuf) -> PathBuf {
    let program = exe.with_file_name(PROGRAM);
    let is_former = exe.file_name().is_some_and(|name| name.eq_ignore_ascii_case(FORMER));
    if is_former && same_file(&exe, &program) { program } else { exe }
}

fn rename_in(dir: &Path, exe: &Path) -> io::Result<()> {
    let (command, former) = (dir.join(COMMAND), dir.join(FORMER));
    if !same_file(&former, exe) {
        return Ok(());
    }
    if command.symlink_metadata().is_err() {
        return std::fs::rename(former, command);
    }
    if !same_file(&command, exe) {
        return Ok(()); // Another program has the new name: keep the one way to this core.
    }
    // Windows deletes no program that runs, but renames it. The next update deletes it.
    std::fs::remove_file(&former).or_else(|_| {
        let tag = format!("{}-{}", std::process::id(), platform::random_hex());
        std::fs::rename(&former, dir.join(format!("{FORMER}.old-{tag}")))
    })
}

fn same_file(a: &Path, b: &Path) -> bool {
    let identity = |path: &Path| std::fs::metadata(path).ok().map(|m| platform::file_identity(&m));
    identity(a).is_some_and(|a| Some(a) == identity(b))
}
