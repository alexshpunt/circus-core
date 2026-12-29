//! The programs that each agent of Circus can use without an install: one for web pages and one for the windows of
//! Windows. A program that the user has wins. The host installs the others after its start, in the background.

use std::{
    collections::BTreeMap,
    env, fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use tokio::{
    process::Command,
    time::{sleep, timeout},
};

use crate::{extensions::Extension, name::Name, process::agent_environment};

const INSTALLER: &str = include_str!("install.mjs");
/// The user turns the programs off with this name in `extensions_off`.
pub const NAME: &str = "programs";
/// For tests and for machines that must not download anything.
const OFF: &str = "HC_NO_PROGRAMS";
/// Commands in place of ones that the user has and that do not work.
const FIRST: &str = "first";
const LAST: &str = "last";

const ANSWER_LIMIT: Duration = Duration::from_secs(15);
/// Three downloads of 20 minutes each, and the packages.
const INSTALL_LIMIT: Duration = Duration::from_secs(90 * 60);
const FIRST_PAUSE: Duration = Duration::from_secs(10 * 60);
const LONGEST_PAUSE: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Program {
    AgentBrowser,
    DesktopAxi,
}

/// Where the host runs. WSL is a Linux that can start the programs of Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum System {
    Wsl,
    Other,
}

#[derive(Debug)]
pub struct Programs {
    folder: PathBuf,
    /// `PATH` of the user, without our folders.
    path: String,
    system: System,
    /// The user has them, but they do not start.
    broken: Mutex<Vec<Program>>,
}

impl Program {
    const fn command(self) -> &'static str {
        match self {
            Self::AgentBrowser => "agent-browser",
            Self::DesktopAxi => "desktop-axi",
        }
    }

    const fn instructions(self) -> &'static str {
        match self {
            Self::AgentBrowser => {
                "- `agent-browser` is for web pages, also those of a local server: it opens a page in a browser of its own, reads it, clicks, types and takes screenshots. Before the first use, run `agent-browser skills get core`."
            }
            Self::DesktopAxi => {
                "- `desktop-axi` is for the windows of all other programs on the Windows desktop of the user: it starts a program, reads its window, clicks, types and takes screenshots. It also records the screen and the sound. Before the first use, run `desktop-axi --help`."
            }
        }
    }
}

impl System {
    pub fn here() -> Self {
        let release = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
        if release.to_lowercase().contains("microsoft") { Self::Wsl } else { Self::Other }
    }

    const fn programs(self) -> &'static [Program] {
        match self {
            Self::Wsl => &[Program::AgentBrowser, Program::DesktopAxi],
            Self::Other => &[Program::AgentBrowser],
        }
    }
}

/// `PATH` with the programs in the `folder` of the host. A program that the user has comes before ours.
pub fn add_to_path(path: &str, folder: &Path) -> String {
    let [first, last] = [FIRST, LAST].map(|place| root(folder).join(place).display().to_string());
    let own = without_ours(path, folder);
    [first, own, last].iter().filter(|part| !part.is_empty()).map(String::as_str).collect::<Vec<_>>().join(":")
}

fn without_ours(path: &str, folder: &Path) -> String {
    let ours = [FIRST, LAST].map(|place| root(folder).join(place));
    path.split(':').filter(|part| !ours.iter().any(|our| our == Path::new(part))).collect::<Vec<_>>().join(":")
}

fn root(folder: &Path) -> PathBuf {
    folder.join("programs")
}

impl Programs {
    /// `folder` is the one of the host.
    pub fn new(folder: &Path, path: &str, system: System) -> Self {
        Self { folder: root(folder), path: without_ours(path, folder), system, broken: Mutex::default() }
    }

    /// Tells the agents about the programs that are really there. Nothing if there are none.
    pub fn extension(&self) -> Option<Extension> {
        let programs = self.system.programs().iter().filter(|program| self.has(**program));
        let lines: Vec<_> = programs.map(|program| program.instructions().to_owned()).collect();
        if lines.is_empty() {
            return None;
        }
        let first = "Circus has programs for work that you cannot do in a file or a terminal. Run them in your shell:";
        let instructions = [first.to_owned(), String::new()].into_iter().chain(lines).collect();
        let name = Name::try_from(NAME.to_owned()).expect("it has only small letters");
        Some(Extension { name, entries: Vec::new(), instructions, packages: BTreeMap::new() })
    }

    fn has(&self, program: Program) -> bool {
        self.is_installed(program) || self.of_user(program).is_some() && !self.is_broken(program)
    }

    fn is_installed(&self, program: Program) -> bool {
        [FIRST, LAST].iter().any(|place| is_program(&self.folder.join(place).join(program.command())))
    }

    fn of_user(&self, program: Program) -> Option<PathBuf> {
        let folders = self.path.split(':').filter(|folder| !folder.is_empty());
        folders.map(|folder| Path::new(folder).join(program.command())).find(|file| is_program(file))
    }

    fn is_broken(&self, program: Program) -> bool {
        self.broken.lock().expect("no code panics with the list").contains(&program)
    }

    /// Finds the programs of the user that do not start. For example, WSL also finds the ones for Node.js on Windows.
    pub async fn check(&self) -> Result<()> {
        let mut broken = Vec::new();
        for program in self.system.programs() {
            let Some(file) = self.of_user(*program) else { continue };
            if !answers(&file).await {
                broken.push(*program);
            } else {
                forget(&self.folder.join(FIRST).join(program.command()))?;
            }
        }
        *self.broken.lock().expect("no code panics with the list") = broken;
        Ok(())
    }

    /// Installs what the user does not have, and tries again after a failure. `changed` runs after each new program.
    pub async fn keep_installed(self: Arc<Self>, changed: impl Fn()) {
        if let Err(error) = self.check().await {
            eprintln!("Cannot look at the programs of the agents: {error:#}");
        }
        changed();
        if !can_install() {
            return;
        }
        let mut pause = FIRST_PAUSE;
        while !self.install(&changed).await {
            sleep(pause).await;
            pause = (pause * 2).min(LONGEST_PAUSE);
        }
    }

    async fn install(&self, changed: &impl Fn()) -> bool {
        let mut all = true;
        for program in self.system.programs() {
            let place = match self.of_user(*program) {
                Some(_) if !self.is_broken(*program) => continue,
                Some(_) => FIRST,
                None => LAST,
            };
            match self.install_one(*program, place).await {
                Ok(()) => changed(),
                Err(error) => {
                    all = false;
                    eprintln!("Cannot install {} for the agents: {error:#}", program.command());
                }
            }
        }
        all
    }

    async fn install_one(&self, program: Program, place: &str) -> Result<()> {
        let context = || format!("write {}", self.folder.display());
        fs::create_dir_all(&self.folder).with_context(context)?;
        let script = self.folder.join("install.mjs");
        fs::write(&script, INSTALLER).with_context(context)?;
        let mut installer = Command::new("node")
            .arg(&script)
            .arg(&self.folder)
            .args([program.command(), place])
            .current_dir(&self.folder)
            .env_clear()
            .envs(agent_environment())
            .env("PATH", &self.path)
            // Without it, Node.js ignores the proxy of the user.
            .env("NODE_USE_ENV_PROXY", "1")
            // The installer and its programs end with this pipe, also when the host is killed.
            .stdin(Stdio::piped())
            .process_group(0)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("run Node.js")?;
        let _pipe = installer.stdin.take();
        let output = timeout(INSTALL_LIMIT, installer.wait_with_output()).await.context("it took too long")??;
        if !output.status.success() {
            bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
        }
        Ok(())
    }
}

fn can_install() -> bool {
    cfg!(all(target_os = "linux", target_arch = "x86_64")) && env::var_os(OFF).is_none_or(|value| value.is_empty())
}

fn is_program(file: &Path) -> bool {
    file.metadata().is_ok_and(|data| data.is_file() && data.permissions().mode() & 0o111 != 0)
}

async fn answers(program: &Path) -> bool {
    let mut command = Command::new(program);
    command.arg("--version").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    timeout(ANSWER_LIMIT, command.status()).await.is_ok_and(|status| status.is_ok_and(|status| status.success()))
}

/// The user repaired the own program.
fn forget(command: &Path) -> Result<()> {
    match fs::remove_file(command) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(error).with_context(|| format!("remove {}", command.display()))
        }
        _ => Ok(()),
    }
}
