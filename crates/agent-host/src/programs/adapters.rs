//! The adapters: programs between the host and an agent that speaks no ACP. One of the user in `PATH` comes first. If
//! there is none, the host installs its own version, but only for an agent that is there.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::{Program, Programs, can_install};
use crate::platform;

pub(super) const ALL: [Program; 2] = [Program::ClaudeAdapter, Program::CodexAdapter];

/// What npm installs, with the hash of each package.
struct Packages {
    list: &'static str,
    lock: &'static str,
}

impl Program {
    /// The agent behind the adapter: its command and its name.
    const fn agent(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::ClaudeAdapter => Some(("claude", "Claude Code")),
            Self::CodexAdapter => Some(("codex", "Codex")),
            _ => None,
        }
    }

    const fn packages(self) -> Option<Packages> {
        match self {
            Self::ClaudeAdapter => Some(Packages {
                list: include_str!("adapters/claude-agent-acp/package.json"),
                lock: include_str!("adapters/claude-agent-acp/package-lock.json"),
            }),
            Self::CodexAdapter => Some(Packages {
                list: include_str!("adapters/codex-acp/package.json"),
                lock: include_str!("adapters/codex-acp/package-lock.json"),
            }),
            _ => None,
        }
    }

    pub(super) fn adapter_of(agent: &str) -> Option<Self> {
        ALL.into_iter().find(|adapter| adapter.agent().is_some_and(|(id, _)| id == agent))
    }

    /// Where install.mjs puts the packages, with the version of the adapter in the name.
    pub(super) fn package_folder(self) -> Option<String> {
        let list: Value = serde_json::from_str(self.packages()?.list).ok()?;
        let version = list["dependencies"][format!("@agentclientprotocol/{}", self.name())].as_str()?;
        Some(format!("{}-{version}", self.name()))
    }

    /// Whether the user has the agent, but not its adapter.
    pub(super) fn is_wanted(self) -> bool {
        let is_there = |name| platform::find_program(name).is_some();
        self.agent().is_some_and(|(agent, _)| is_there(agent) && !is_there(self.name()))
    }

    /// Leaves the lists where install.mjs reads them.
    pub(super) fn write_packages(self, folder: &Path) -> Result<()> {
        let Some(packages) = self.packages() else { return Ok(()) };
        let folder = folder.join("adapters").join(self.name());
        fs::create_dir_all(&folder)?;
        fs::write(folder.join("package.json"), packages.list)?;
        fs::write(folder.join("package-lock.json"), packages.lock)?;
        Ok(())
    }
}

/// Whether an agent with this command can run here. An adapter that is missing comes with the first chat.
pub fn can_run(command: &str) -> bool {
    let adapter = ALL.into_iter().find(|adapter| adapter.name() == command);
    let agent = adapter.and_then(Program::agent).map(|(agent, _)| agent);
    [Some(command), agent].into_iter().flatten().any(|name| platform::find_program(name).is_some())
}

/// The adapter of the user for this agent. It has an agent inside, so a chat works also without the program of the agent.
pub fn of_user(agent: &str) -> Option<PathBuf> {
    platform::find_program(Program::adapter_of(agent)?.name())
}

impl Programs {
    /// The command of an agent as it runs here. It waits for the install of an adapter that is missing, and each call
    /// after a failure tries again.
    pub async fn command_of_agent(&self, command: &[String]) -> Result<Vec<String>> {
        let adapter = command.first().and_then(|name| ALL.into_iter().find(|adapter| adapter.name() == name));
        let Some(adapter) = adapter.filter(|adapter| platform::find_program(adapter.name()).is_none()) else {
            return Ok(command.to_vec());
        };
        let own = self.command(adapter);
        if !platform::is_program(&own) {
            let (agent, name) = adapter.agent().context("an adapter has an agent")?;
            if platform::find_program(agent).is_none() {
                bail!("{name} is not installed on this machine");
            }
            if !can_install() {
                bail!("{name} needs {}, and Circus does not install it on this machine", adapter.name());
            }
            self.install_adapter(adapter).await.with_context(|| format!("install {} for {name}", adapter.name()))?;
        }
        let own = own.to_str().context("the path of the adapter is not UTF-8")?.to_owned();
        // On Windows it is a script for Node.js.
        let start = if cfg!(windows) { vec!["node".to_owned(), own] } else { vec![own] };
        Ok(start.into_iter().chain(command[1..].iter().cloned()).collect())
    }

    /// The start of the host and the first chat can want the same adapter at the same time.
    async fn install_adapter(&self, adapter: Program) -> Result<()> {
        let _one = self.adapters.lock().await;
        if platform::is_program(&self.command(adapter)) {
            return Ok(());
        }
        self.install_one(adapter).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_can_run_only_where_its_program_is() {
        assert!(can_run("cargo"));
        assert!(!can_run("no-such-agent"));
    }
}
