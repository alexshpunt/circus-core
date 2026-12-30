//! Which Node.js runs our scripts and the agents that npm installed.

use std::{
    collections::HashMap,
    env, fs,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{LazyLock, Mutex},
    time::SystemTime,
};

use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

type Version = (u32, u32, u32);

/// The downloads of our programs need it.
pub const FOR_OUR_SCRIPTS: Version = (24, 0, 0);
/// Pi needs it, and the others are content with less. An agent stays with the Node.js of the user as long as it can,
/// because its extensions can have parts that were built for that one.
pub const FOR_AGENTS: Version = (22, 19, 0);

/// Circus puts its own Node.js there, in a folder with the version as its name. It is not in PATH.
const OF_CIRCUS: &str = r"Programs\circus-node";

/// The one of the user, or that of Circus if the user has none or an older one than `needed`.
pub fn choose(of_user: Option<PathBuf>, needed: Version) -> Option<PathBuf> {
    let of_circus = || newest_in(&Path::new(&env::var_os("LOCALAPPDATA")?).join(OF_CIRCUS));
    choose_from(of_user, of_circus, needed)
}

fn choose_from(
    of_user: Option<PathBuf>,
    of_circus: impl FnOnce() -> Option<PathBuf>,
    needed: Version,
) -> Option<PathBuf> {
    if of_user.as_deref().and_then(version_of).is_some_and(|version| version >= needed) {
        return of_user;
    }
    of_circus().or(of_user)
}

fn newest_in(folder: &Path) -> Option<PathBuf> {
    let versions = fs::read_dir(folder).ok()?.flatten().filter_map(|entry| {
        let version = parse(entry.file_name().to_str()?)?;
        let node = entry.path().join("node.exe");
        node.is_file().then_some((version, node))
    });
    versions.max().map(|(_, node)| node)
}

/// Asks each file only once, because the start of an agent waits for the answer.
fn version_of(node: &Path) -> Option<Version> {
    type Known = HashMap<(PathBuf, SystemTime), Option<Version>>;
    static KNOWN: LazyLock<Mutex<Known>> = LazyLock::new(Mutex::default);
    let changed = fs::metadata(node).and_then(|data| data.modified()).ok()?;
    let mut known = KNOWN.lock().expect("no code panics while it holds the versions");
    *known.entry((node.to_owned(), changed)).or_insert_with(|| {
        let output = Command::new(node).arg("--version").creation_flags(CREATE_NO_WINDOW).output().ok()?;
        parse(str::from_utf8(&output.stdout).ok()?.trim().strip_prefix('v')?)
    })
}

/// A version before the release, such as `25.0.0-nightly`, counts as none.
fn parse(text: &str) -> Option<Version> {
    let mut numbers = text.split('.').map(|number| number.parse().ok());
    let version = (numbers.next()??, numbers.next()??, numbers.next()??);
    numbers.next().is_none().then_some(version)
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            let folder = env::temp_dir().join(format!("circus-node-{}", Uuid::now_v7()));
            fs::create_dir_all(&folder).unwrap();
            Self(folder)
        }

        /// The Node.js of a user, which only tells its version.
        fn of_user(&self, version: &str) -> PathBuf {
            let node = self.0.join(format!("node-{version}.cmd"));
            fs::write(&node, format!("@echo v{version}\r\n")).unwrap();
            node
        }

        fn of_circus(&self, version: &str) -> PathBuf {
            let folder = self.0.join(version);
            fs::create_dir_all(&folder).unwrap();
            let node = folder.join("node.exe");
            fs::write(&node, "").unwrap();
            node
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn the_one_of_the_user_comes_first_if_it_is_new_enough() {
        let folder = Folder::new();
        let of_circus = folder.of_circus("24.24.0");
        for (version, is_enough) in [("20.19.4", false), ("22.18.0", false), ("22.19.0", true), ("26.1.0", true)] {
            let of_user = folder.of_user(version);
            let chosen = choose_from(Some(of_user.clone()), || newest_in(&folder.0), FOR_AGENTS);
            assert_eq!(chosen.as_ref(), Some(if is_enough { &of_user } else { &of_circus }), "{version}");
        }
    }

    #[test]
    fn without_one_of_the_user_the_newest_of_circus_runs() {
        let folder = Folder::new();
        folder.of_circus("24.9.0");
        let newest = folder.of_circus("24.24.0");
        // A download that did not finish, and one that waits for its new name.
        fs::create_dir_all(folder.0.join("26.0.0")).unwrap();
        folder.of_circus("26.0.0.part");
        assert_eq!(choose_from(None, || newest_in(&folder.0), FOR_AGENTS), Some(newest));
    }

    #[test]
    fn an_old_one_is_better_than_none() {
        let folder = Folder::new();
        let of_user = folder.of_user("20.19.4");
        assert_eq!(choose_from(Some(of_user.clone()), || newest_in(&folder.0), FOR_AGENTS), Some(of_user));
        assert_eq!(choose_from(None, || newest_in(&folder.0), FOR_AGENTS), None);
    }
}
