//! The process of one session: a child of the host, or one that a keeper holds.

use std::path::Path;

use anyhow::Result;
use tokio::sync::mpsc;

use crate::{
    agents::Program,
    codemode::Toolset,
    journal::AgentLog,
    keeper::{Keepers, KeptProcess, Opened, Past},
    process::{Environment, LineProcess, Output},
};

pub enum AgentProcess {
    /// Ends with the host.
    Child(LineProcess),
    /// Works on without the host.
    Kept(KeptProcess),
}

/// A process with everything that it prints from now on.
pub struct Started {
    pub process: AgentProcess,
    pub output: mpsc::UnboundedReceiver<Output>,
    /// Only for a process that worked before this host found it.
    pub past: Option<Past>,
    /// The one from the start of the process.
    pub toolset: Toolset,
}

/// Finds the process of the session, or starts it.
pub async fn open(keepers: Option<&Keepers>, session: &str, program: &Program, log: &AgentLog) -> Result<Started> {
    match find(keepers, session, log).await? {
        Some(found) => Ok(found),
        None => start(keepers, session, program, log).await,
    }
}

/// Finds the process of the session if it works already.
pub async fn find(keepers: Option<&Keepers>, session: &str, log: &AgentLog) -> Result<Option<Started>> {
    let Some(keepers) = keepers else { return Ok(None) };
    let Some(opened) = keepers.find(session).await? else { return Ok(None) };
    log.note(format!("Found the running agent of {session}"));
    Ok(Some(kept(opened, keepers.toolset_of(session))))
}

/// Starts the process of a session that has none. Without keepers it ends with the host.
pub async fn start(keepers: Option<&Keepers>, session: &str, program: &Program, log: &AgentLog) -> Result<Started> {
    let Some(keepers) = keepers else {
        let started = start_child(&program.command, Some(&program.folder), &program.environment(), log)?;
        return Ok(Started { toolset: program.toolset.clone(), ..started });
    };
    let opened = keepers.start(session, program).await?;
    log.note(format!("Started in Circus Core: {}", program.command.join(" ")));
    Ok(kept(opened, program.toolset.clone()))
}

fn kept(opened: Opened, toolset: Toolset) -> Started {
    let Opened { process, output, past } = opened;
    Started { process: AgentProcess::Kept(process), output, past, toolset }
}

/// Starts a process that ends with the host.
pub fn start_child(
    command: &[String],
    folder: Option<&Path>,
    environment: &Environment,
    log: &AgentLog,
) -> Result<Started> {
    let (sender, output) = mpsc::unbounded_channel();
    let process = LineProcess::spawn_in(environment, command, folder, sender)?;
    log.note(format!("Started: {}", command.join(" ")));
    Ok(Started { process: AgentProcess::Child(process), output, past: None, toolset: Toolset::default() })
}

impl AgentProcess {
    pub fn is_alive(&self) -> bool {
        match self {
            Self::Child(process) => process.is_alive(),
            Self::Kept(process) => process.is_alive(),
        }
    }

    pub fn write_line(&self, line: &str) -> Result<()> {
        match self {
            Self::Child(process) => process.write_line(line.to_owned()),
            Self::Kept(process) => process.write_line(line),
        }
    }

    /// Ends the process and returns when it is gone.
    pub async fn stop(&self) {
        match self {
            Self::Child(process) => process.stop().await,
            Self::Kept(process) => process.stop().await,
        }
    }
}
