//! The programs that each agent of Circus can use without an install, as commands of `circus`: `circus browser`, `circus desktop`,
//! `circus github`, `circus linear`, `circus websearch` and `circus codemode`. The host installs them after its start, in the background, and always
//! runs its own versions. The built-in extension `programs` adds the commands. [`adapters`] are not for the agents, but
//! they come from the same installer.

pub mod adapters;
mod bundled;

use std::{
    collections::BTreeMap,
    env, fs, io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use tokio::{
    sync::Mutex,
    time::{sleep, timeout},
};

use crate::{extensions::Extension, name::Name, platform, process::agent_environment};

const INSTALLER: &str = include_str!("install.mjs");
/// The user turns the programs off with this name in `extensions_off`.
pub const NAME: &str = "programs";
/// For tests and for machines that must not download anything.
const OFF: &str = "HC_NO_PROGRAMS";
/// The commands that `circus` starts. They are not in `PATH`, so that each program has only one name.
const COMMANDS: &str = "bin";
/// Older versions had their commands there.
const FORMER_COMMANDS: [&str; 2] = ["first", "last"];

/// Three downloads of 20 minutes each, and the packages.
const INSTALL_LIMIT: Duration = Duration::from_secs(90 * 60);
const FIRST_PAUSE: Duration = Duration::from_secs(60);
const LONGEST_PAUSE: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Program {
    Browser,
    ClaudeAdapter,
    /// The tool of [`crate::codemode`], also as a command.
    Codemode,
    CodexAdapter,
    Desktop,
    GitHub,
    Linear,
    Websearch,
}

/// Where the host runs. From WSL and Windows it reaches the windows of the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum System {
    WindowsOrWsl,
    Other,
}

#[derive(Debug)]
pub struct Programs {
    folder: PathBuf,
    system: System,
    /// Only one install of an adapter runs at a time.
    adapters: Mutex<()>,
}

impl Program {
    /// The word after `circus`, or the command of an adapter.
    const fn name(self) -> &'static str {
        match self {
            Self::Browser => "browser",
            Self::ClaudeAdapter => "claude-agent-acp",
            Self::Codemode => "codemode",
            Self::CodexAdapter => "codex-acp",
            Self::Desktop => "desktop",
            Self::GitHub => "github",
            Self::Linear => "linear",
            Self::Websearch => "websearch",
        }
    }

    /// Whether it was tried on this system.
    fn runs_here(self) -> bool {
        self != Self::Codemode || cfg!(target_os = "linux")
    }

    /// Nothing for a program that the agents need not know.
    const fn instructions(self) -> Option<&'static str> {
        let text = match self {
            // An agent has it as a tool or works with its own tools.
            Self::Codemode | Self::ClaudeAdapter | Self::CodexAdapter => return None,
            Self::Browser => {
                "- `circus browser` is for web pages, also those of a local server: it opens a page in a browser of its own, reads it, clicks, types and takes screenshots. To work in the browser that the user has open, with the logins of the user, add `--auto-connect` to your first command, or `--auto-connect edge` for Edge. For a browser on another computer with Windows, add `--machine HOST` to that, with a name from the SSH configuration. Before the first use, run `circus browser skills get core`. It is the program agent-browser: where its texts say `agent-browser`, write `circus browser`. Your chat has its own session already, so leave out `--session`, also where its texts want it: a name from `session id` can be the same for two chats."
            }
            Self::Desktop => {
                "- `circus desktop` is for the windows of all other programs on the Windows desktop of the user: it starts a program, reads its window, clicks, types and takes screenshots. It also records the screen and the sound. For the pages inside an Electron program, start it with `circus desktop open PROGRAM -- --remote-debugging-port=PORT` and use `circus browser --cdp PORT`. For another computer with Windows, add `--machine HOST` to both. Before the first use, run `circus desktop --help`."
            }
            Self::GitHub => {
                "- `circus github` is for GitHub: pull requests, issues, CI and everything else of `gh`, with short answers. Before the first use, run `circus github --help`."
            }
            Self::Linear => {
                "- `circus linear` is for the tasks, projects and documents of the user in Linear. Before the first use, run `circus linear --help`."
            }
            Self::Websearch => {
                "- `circus websearch` searches the web and pictures. Before the first use, run `circus websearch --help`."
            }
        };
        Some(text)
    }
}

impl System {
    pub fn here() -> Self {
        if cfg!(windows) {
            return Self::WindowsOrWsl;
        }
        let release = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
        if release.to_lowercase().contains("microsoft") { Self::WindowsOrWsl } else { Self::Other }
    }

    /// The tools of the agents come first, and the large downloads of the browser last.
    fn programs(self) -> impl Iterator<Item = Program> {
        let programs = [
            Program::Codemode,
            Program::GitHub,
            Program::Linear,
            Program::Websearch,
            Program::Desktop,
            Program::Browser,
        ];
        let is_here = move |program: &Program| *program != Program::Desktop || self == Self::WindowsOrWsl;
        programs.into_iter().filter(is_here).filter(|program| program.runs_here())
    }
}

impl Programs {
    /// `folder` is the one of the host.
    pub fn new(folder: &Path, system: System) -> Self {
        Self { folder: folder.join("programs"), system, adapters: Mutex::default() }
    }

    /// Tells the agents about the programs that are really there. Nothing if there are none.
    pub fn extension(&self) -> Option<Extension> {
        let programs = self.system.programs().filter(|program| platform::is_program(&self.command(*program)));
        let lines: Vec<_> = programs.filter_map(Program::instructions).map(str::to_owned).collect();
        if lines.is_empty() {
            return None;
        }
        let first = "Circus has programs for work that you cannot do in a file or a terminal. Run them in your shell:";
        let instructions = [first.to_owned(), String::new()].into_iter().chain(lines).collect();
        let name = Name::try_from(NAME.to_owned()).expect("it has only small letters");
        Some(Extension { name, entries: Vec::new(), instructions, packages: BTreeMap::new() })
    }

    /// The command of [`crate::codemode`], also before its install.
    pub fn codemode(&self) -> PathBuf {
        self.command(Program::Codemode)
    }

    /// The command of `circus linear`, also before its install.
    pub fn linear(&self) -> PathBuf {
        self.command(Program::Linear)
    }

    fn command(&self, program: Program) -> PathBuf {
        // install.mjs writes a script for Node.js there.
        let ending = if cfg!(windows) { ".mjs" } else { "" };
        self.folder.join(COMMANDS).join(format!("{}{ending}", program.name()))
    }

    /// Installs all programs and tries again after a failure. `changed` runs after each one.
    pub async fn keep_installed(self: Arc<Self>, changed: impl Fn()) {
        if !can_install() {
            return;
        }
        for former in FORMER_COMMANDS {
            let _ = fs::remove_dir_all(self.folder.join(former));
        }
        let mut pause = FIRST_PAUSE;
        while !self.install(&changed).await {
            sleep(pause).await;
            pause = (pause * 2).min(LONGEST_PAUSE);
        }
    }

    async fn install(&self, changed: &impl Fn()) -> bool {
        let mut all = true;
        let adapters = adapters::ALL.into_iter().filter(|adapter| adapter.is_wanted());
        for program in adapters.chain(self.system.programs()) {
            let result = {
                let _one = if adapters::ALL.contains(&program) { Some(self.adapters.lock().await) } else { None };
                self.install_one(program).await
            };
            if let Err(error) = &result {
                all = false;
                eprintln!("Cannot install {} for the agents: {error:#}", program.name());
            }
            if let Err(error) = self.note(program, result.err()) {
                eprintln!("Cannot note the state of {}: {error:#}", program.name());
            }
            changed();
        }
        all
    }

    async fn install_one(&self, program: Program) -> Result<()> {
        let context = || format!("write {}", self.folder.display());
        fs::create_dir_all(&self.folder).with_context(context)?;
        let script = self.folder.join("install.mjs");
        fs::write(&script, INSTALLER).with_context(context)?;
        program.write_packages(&self.folder).with_context(context)?;
        let mut installer = platform::separate(&mut platform::command("node"))
            .arg(&script)
            .arg(&self.folder)
            .args([program.name()])
            .current_dir(&self.folder)
            .env_clear()
            .envs(agent_environment())
            // Without it, Node.js ignores the proxy of the user.
            .env("NODE_USE_ENV_PROXY", "1")
            // The installer and its programs end with this pipe, also when the host is killed.
            .stdin(Stdio::piped())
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

    /// Leaves the reason of a failure for the command, which tells it to its caller.
    fn note(&self, program: Program, failure: Option<anyhow::Error>) -> io::Result<()> {
        let note = self.command(program).with_extension("failed");
        let Some(failure) = failure else {
            return match fs::remove_file(note) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            };
        };
        fs::create_dir_all(self.folder.join(COMMANDS))?;
        fs::write(note, format!("{failure:#}"))
    }
}

fn can_install() -> bool {
    let is_built_for = cfg!(all(any(target_os = "linux", windows), target_arch = "x86_64"));
    is_built_for && env::var_os(OFF).is_none_or(|value| value.is_empty())
}
