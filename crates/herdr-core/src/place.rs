//! Circus Core came from Herdr Core and used its folders, its socket and its program file. Now it has names of its own, so
//! both can work on one machine. This selects the names, and moves what Circus Core still has under the former ones.
//!
//! The move waits until nothing of Circus Core runs, such as after a restart of the computer: live programs hold their
//! sockets and files. Until then everything stays under the former names, and both versions find it there.

use crate::{client, platform};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The folder for state, config and sockets, and the name of the program.
pub const OWN: &str = "circus-core";
pub const FORMER: &str = "herdr-core"; // fork-rename: keep
const DEFAULT_SESSION: &str = "default";
/// Another command moves everything at this moment.
const MOVE_WAIT: Duration = Duration::from_secs(10);
/// The hidden argument that only Circus Core answers.
pub const QUESTION: &str = "__is-circus-core";

pub fn program_file(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// The two homes that hold a folder for each core.
pub struct Homes {
    pub state: PathBuf,
    pub config: PathBuf,
}

impl Homes {
    pub fn from_env() -> Self {
        let (state, config) = platform::data_dirs();
        let chosen = |var: &str, home| std::env::var_os(var).filter(|v| !v.is_empty()).map_or(home, PathBuf::from);
        Self { state: chosen("XDG_STATE_HOME", state), config: chosen("XDG_CONFIG_HOME", config) }
    }

    fn session(&self, name: &str, session: &str) -> PathBuf {
        self.state.join(name).join(session)
    }

    /// The name that the folders and the socket of this session have now.
    pub fn name_for(&self, session: &str) -> &'static str {
        self.name_with(session, runs_under_former_name())
    }

    fn name_with(&self, session: &str, is_former_program: bool) -> &'static str {
        let former = self.session(FORMER, session);
        if self.session(OWN, session).is_dir() || !is_real_folder(&former) {
            return OWN;
        }
        // An update by an older core puts this program into the former file and waits at the former socket.
        if is_former_program || has_agents(&former) { FORMER } else { OWN }
    }

    /// The folder with the config and the templates.
    pub fn config_folder(&self) -> PathBuf {
        let (own, former) = (self.config.join(OWN), self.config.join(FORMER));
        let is_ours = || runs_under_former_name() || !self.sessions_to_move(false).is_empty();
        if !own.is_dir() && former.is_dir() && is_ours() { former } else { own }
    }

    /// The ones whose links in the former folder are still to come.
    fn sessions_moved(&self) -> Vec<String> {
        let mut sessions = folders_in(&self.state.join(OWN));
        sessions.retain(|session| self.session(OWN, session).join(MOVED).exists());
        sessions
    }

    /// The sessions that are certainly of Circus Core: Herdr Core has no agents.
    fn sessions_to_move(&self, has_program: bool) -> Vec<String> {
        let mut sessions = folders_in(&self.state.join(FORMER));
        sessions.retain(|session| {
            !self.session(OWN, session).exists()
                && (has_agents(&self.session(FORMER, session)) || (has_program && session == DEFAULT_SESSION))
        });
        sessions
    }
}

fn folders_in(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries.filter(|e| is_real_folder(&e.path())).filter_map(|e| e.file_name().into_string().ok()).collect()
}

/// A move leaves a link there.
fn has_agents(session: &Path) -> bool {
    is_real_folder(&session.join("agents"))
}

fn is_real_folder(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|data| data.is_dir() && !platform::is_link(&data))
}

fn runs_under_former_name() -> bool {
    crate::client::own_exe().is_ok_and(|exe| {
        let former = exe.with_file_name(program_file(FORMER));
        exe == former || crate::former_command::same_file(&exe, &former)
    })
}

/// Moves everything to the own names if nothing of Circus Core runs. A command calls this before it looks for the core.
/// Never a core or a holder: the program that started it waits at the place that it knows.
pub fn settle() {
    let homes = Homes::from_env();
    let has_work = || {
        former_program().is_some() || !homes.sessions_to_move(false).is_empty() || !homes.sessions_moved().is_empty()
    };
    if !has_work() {
        return;
    }
    let root = homes.state.join(OWN);
    let Ok(()) = platform::private_dir(&root) else { return };
    let Ok(lock) = OpenOptions::new().create(true).truncate(false).write(true).open(root.join(".move.lock")) else {
        return;
    };
    let start = Instant::now();
    while !platform::try_lock(&lock) {
        if start.elapsed() > MOVE_WAIT {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if !has_work() {
        return;
    }
    // The command works at the former place too, so the user needs no message.
    let problem = root.join("move-problem.txt");
    let _ = match move_all(&homes) {
        Ok(true) => fs::remove_file(problem),
        Ok(false) => Ok(()),
        Err(error) => fs::write(problem, error.to_string()),
    };
}

/// The program goes last, so a move that was cut short goes on at the next command. The config goes first, because only
/// the sessions at the former place tell that it is ours. Returns false if something of Circus Core runs.
fn move_all(homes: &Homes) -> io::Result<bool> {
    let program = former_program();
    let sessions = homes.sessions_to_move(program.is_some());
    let mut locks = Vec::new();
    let here = if program.is_some() { folders_in(&homes.state.join(OWN)) } else { Vec::new() };
    for (name, session) in sessions.iter().map(|session| (FORMER, session)).chain(here.iter().map(|s| (OWN, s))) {
        match lock_idle(&homes.session(name, session), name, session)? {
            Some(idle) => locks.extend(idle),
            None => return Ok(false),
        }
    }
    // Windows renames no folder with an open file in it.
    if cfg!(windows) {
        locks.clear();
    }
    let config = homes.config_folder();
    if config.ends_with(FORMER) {
        fs::rename(&config, homes.config.join(OWN))?;
    }
    for session in &sessions {
        let former = homes.session(FORMER, session);
        fs::write(former.join(MOVED), "")?;
        fs::rename(former, homes.session(OWN, session))?;
    }
    for session in homes.sessions_moved() {
        leave_links(&homes.session(FORMER, &session), &homes.session(OWN, &session))?;
    }
    let Some((former, own)) = program else { return Ok(true) };
    let keepers = folders_in(&homes.state.join(OWN));
    let keepers = keepers.iter().map(|session| homes.session(OWN, session).join("agents/sessions"));
    for folder in keepers.filter(|folder| folder.is_dir()) {
        name_new_program(&folder, &former, &own)?;
        // The keepers use this link, also before a host starts and renews it. On Windows it is the program itself.
        let link = folder.join("circus-host");
        if fs::read_link(&link).is_ok_and(|target| target == former) {
            agent_host::platform::point_to_program(&own, &link)?;
        }
    }
    platform::move_program(&former, &own)?;
    Ok(true)
}

/// Whether the state at this former place has its own place now.
pub fn has_moved(state: &Path) -> bool {
    let (Some(core), Some(session)) = (state.parent(), state.file_name()) else { return false };
    core.ends_with(FORMER) && core.with_file_name(OWN).join(session).is_dir()
}

/// An empty file in a session that came from the former folder and has no links there yet.
const MOVED: &str = "moved";

/// Returns the locks of the core if nothing of this session runs: no core, no command that starts one, no holder with
/// terminals and no restart. A keeper of an agent lives in a holder.
fn lock_idle(state: &Path, name: &str, session: &str) -> io::Result<Option<Vec<File>>> {
    let (run, prefix) = platform::endpoints(state, name);
    let mut socket = run.join(format!("{prefix}{session}.sock"));
    let mut locks = Vec::new();
    for lock in [client::START_LOCK, "core.lock"] {
        // Made here if it is not there yet: a command that starts the first core right now would make its own.
        let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(state.join(lock))?;
        if !platform::try_lock(&file) {
            return Ok(None);
        }
        // The core writes its socket there, which can be of the user's choice.
        let mut last = String::new();
        file.read_to_string(&mut last)?;
        if !last.trim().is_empty() {
            socket = PathBuf::from(last);
        }
        locks.push(file);
    }
    let holder = socket.with_extension("holder.sock");
    let holders = platform::holder_endpoints(&holder, &crate::paths::holder_prefix(&holder))?;
    // A pipe of Windows goes away with its program. The file of a Unix socket stays.
    let lives = |socket: &PathBuf| cfg!(windows) || platform::connect(socket).is_ok();
    if holders.iter().any(lives) || crate::restart::is_pending(state) {
        return Ok(None);
    }
    Ok(Some(locks))
}

/// The history and the terminals name files of the former folder.
fn leave_links(former: &Path, own: &Path) -> io::Result<()> {
    if own.join("agents").is_dir() {
        link(&own.join("agents"), &former.join("agents"))?;
    }
    for folder in fs::read_dir(own.join("files")).into_iter().flatten().flatten() {
        if is_real_folder(&folder.path()) {
            link(&folder.path(), &former.join("files").join(folder.file_name()))?;
        }
    }
    fs::remove_file(own.join(MOVED))
}

fn link(folder: &Path, link: &Path) -> io::Result<()> {
    if link.symlink_metadata().is_ok() {
        return Ok(());
    }
    platform::private_dir(link.parent().expect("a link has a folder"))?;
    agent_host::platform::link_folder(folder, link)
}

/// An agent that starts again gets its program from a file.
fn name_new_program(sessions: &Path, former: &Path, own: &Path) -> io::Result<()> {
    let quoted = |path: &Path| {
        let text = serde_json::to_string(&path.to_string_lossy()).expect("a text is always JSON");
        text[1..text.len() - 1].to_owned()
    };
    for entry in fs::read_dir(sessions)?.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ending| ending != "start") {
            continue;
        }
        let text = fs::read_to_string(&path)?;
        let mut new = text.replace(&quoted(former), &quoted(own));
        // On Windows the program has a folder of its own, and the PATH of the agent names it.
        if let (Some(from), Some(to)) = (former.parent(), own.parent())
            && from != to
        {
            new = new.replace(&quoted(from), &quoted(to));
        }
        if new != text {
            crate::paths::write_secret(&path, new.as_bytes())?;
        }
    }
    Ok(())
}

/// The former and the own file of this program, if it is in the folder of the installers and has the former name there.
fn former_program() -> Option<(PathBuf, PathBuf)> {
    let [own, former] = platform::program_places()?;
    let exe = crate::client::own_exe().ok()?;
    // A move that was cut short can leave both names of one program.
    let is_free = !own.exists() || crate::former_command::same_file(&own, &former);
    let is_ours = crate::former_command::same_file(&exe, &former) && is_free;
    (is_ours && !is_bundle(&former)).then_some((former, own))
}

/// The installer of the macOS bundle makes its links itself.
fn is_bundle(program: &Path) -> bool {
    cfg!(target_os = "macos") && program.canonicalize().is_ok_and(|path| path.to_string_lossy().contains(".app/"))
}

/// Where this program is now. Another command can have moved it since this one started.
pub fn program_now(exe: PathBuf) -> PathBuf {
    if exe.exists() {
        return exe;
    }
    // Linux names the program so if its file went away before the program asked for its name.
    let exe = exe.to_str().and_then(|path| path.strip_suffix(" (deleted)")).map_or(exe.clone(), PathBuf::from);
    if exe.exists() {
        return exe;
    }
    let Some([own, former]) = platform::program_places() else { return exe };
    if exe.parent() != former.parent() {
        return exe;
    }
    let new = if exe.file_name() == former.file_name() {
        own
    } else {
        own.with_file_name(exe.file_name().unwrap_or_default())
    };
    if new.exists() { new } else { exe }
}

/// Whether the file is a Circus Core and not the Herdr Core that it came from. Both answer the question for the version alike.
pub fn is_circus_core(program: &Path, version: &str) -> bool {
    // The cores before this question have a version that tells it.
    version.contains("-fork.")
        || std::process::Command::new(program)
            .arg(QUESTION)
            .stdin(std::process::Stdio::null())
            .output()
            .is_ok_and(|answer| answer.status.success() && answer.stdout.trim_ascii() == OWN.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("circus-place-{}", platform::random_hex()));
            // settle() makes it for its lock.
            fs::create_dir_all(path.join("state").join(OWN)).unwrap();
            Self(path)
        }
        /// A session that no core of this computer has.
        fn session(&self) -> String {
            self.0.file_name().unwrap().to_string_lossy().into_owned()
        }
        fn homes(&self) -> Homes {
            Homes { state: self.0.join("state"), config: self.0.join("config") }
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_session_of_herdr_core_is_not_ours() {
        let folder = Folder::new();
        let homes = folder.homes();
        fs::create_dir_all(homes.session(FORMER, "default")).unwrap();
        assert_eq!(homes.name_with("default", false), OWN);
        assert!(homes.sessions_to_move(false).is_empty());
        assert!(homes.config_folder().ends_with(OWN));
    }

    #[test]
    fn a_session_with_agents_is_ours_until_it_has_its_own_place() {
        let folder = Folder::new();
        let homes = folder.homes();
        fs::create_dir_all(homes.session(FORMER, "default").join("agents")).unwrap();
        fs::create_dir_all(homes.session(FORMER, "work")).unwrap();
        fs::create_dir_all(homes.config.join(FORMER)).unwrap();
        assert_eq!(homes.name_with("default", false), FORMER);
        assert_eq!(homes.sessions_to_move(false), ["default"]);
        assert!(homes.config_folder().ends_with(FORMER));
        fs::create_dir_all(homes.session(OWN, "default")).unwrap();
        assert_eq!(homes.name_with("default", false), OWN);
        assert!(homes.sessions_to_move(false).is_empty());
    }

    #[test]
    fn an_update_by_an_older_core_stays_at_the_former_place() {
        let folder = Folder::new();
        let homes = folder.homes();
        assert_eq!(homes.name_with("default", true), OWN, "a new installation");
        fs::create_dir_all(homes.session(FORMER, "default")).unwrap();
        assert_eq!(homes.name_with("default", true), FORMER);
    }

    #[test]
    fn the_move_keeps_the_former_paths_and_names_the_new_program() {
        let folder = Folder::new();
        let homes = folder.homes();
        let (former, own) = (homes.session(FORMER, &folder.session()), homes.session(OWN, &folder.session()));
        fs::create_dir_all(former.join("agents/sessions")).unwrap();
        fs::create_dir_all(former.join("files/t1")).unwrap();
        fs::write(former.join("files/t1/note.txt"), "a note").unwrap();
        fs::write(former.join("agents/history"), "a chat").unwrap();
        fs::create_dir_all(homes.config.join(FORMER)).unwrap();
        fs::write(homes.config.join(FORMER).join("config.toml"), "").unwrap();
        move_all(&homes).unwrap();
        assert_eq!(fs::read_to_string(own.join("agents/history")).unwrap(), "a chat");
        assert_eq!(fs::read_to_string(former.join("agents/history")).unwrap(), "a chat");
        assert_eq!(fs::read_to_string(former.join("files/t1/note.txt")).unwrap(), "a note");
        assert!(homes.config.join(OWN).join("config.toml").exists());
        assert_eq!(homes.name_with(&folder.session(), true), OWN);
        assert!(homes.sessions_to_move(true).is_empty());

        let (from, to) = (folder.0.join("old/herdr-core"), folder.0.join("new/circus-core"));
        let start = own.join("agents/sessions/a.start");
        fs::write(&start, serde_json::json!({"core": from, "path": from.parent()}).to_string()).unwrap();
        name_new_program(start.parent().unwrap(), &from, &to).unwrap();
        let read: serde_json::Value = serde_json::from_slice(&fs::read(&start).unwrap()).unwrap();
        assert_eq!(read, serde_json::json!({"core": to, "path": to.parent()}));
    }

    #[test]
    fn a_program_whose_file_went_away_finds_the_new_one() {
        let folder = Folder::new();
        let program = folder.0.join(OWN);
        File::create(&program).unwrap();
        assert_eq!(program_now(folder.0.join(format!("{OWN} (deleted)"))), program);
    }

    #[test]
    fn a_core_that_runs_or_starts_keeps_everything_in_place() {
        for lock in ["core.lock", client::START_LOCK] {
            let folder = Folder::new();
            let homes = folder.homes();
            let former = homes.session(FORMER, &folder.session());
            fs::create_dir_all(former.join("agents")).unwrap();
            let lock = File::create(former.join(lock)).unwrap();
            assert!(platform::try_lock(&lock));
            assert!(!has_moved(&former));
            assert!(!move_all(&homes).unwrap());
            assert!(former.join("agents").is_dir() && !homes.session(OWN, &folder.session()).exists());
            drop(lock);
            assert!(move_all(&homes).unwrap());
            assert!(homes.session(OWN, &folder.session()).exists());
            assert!(has_moved(&former));
        }
    }

    /// Such as the server of `circus desktop`, which lives on for 30 minutes.
    #[cfg(windows)]
    #[test]
    fn a_folder_in_use_moves_later() {
        let folder = Folder::new();
        let homes = folder.homes();
        let (former, own) = (homes.session(FORMER, &folder.session()), homes.session(OWN, &folder.session()));
        fs::create_dir_all(former.join("agents")).unwrap();
        fs::create_dir_all(homes.config.join(FORMER)).unwrap();
        let in_use = File::create(former.join("agents/program")).unwrap();
        move_all(&homes).unwrap_err();
        assert_eq!(homes.name_with(&folder.session(), false), FORMER);
        assert!(homes.config_folder().ends_with(OWN));
        drop(in_use);
        assert!(move_all(&homes).unwrap());
        assert!(own.join("agents/program").exists() && former.join("agents/program").exists());
    }
}
