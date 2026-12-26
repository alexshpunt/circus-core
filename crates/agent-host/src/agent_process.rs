//! The process of one session: a child of the host, or one that a keeper holds.

use std::path::Path;

use anyhow::Result;
use tokio::sync::mpsc;

use crate::{
    agents::Program,
    journal::AgentLog,
    keeper::{Keepers, KeptProcess, Past},
    process::{LineProcess, Output},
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
}

/// Finds the process of the session, or starts it. Without keepers it ends with the host.
pub async fn open(
    keepers: Option<&Keepers>,
    session: &str,
    program: &Program,
    log: &AgentLog,
) -> Result<Started> {
    let Some(keepers) = keepers else {
        return start_child(&program.command, Some(&program.folder), log);
    };
    let opened = keepers.open(session, program).await?;
    log.note(match opened.past {
        Some(_) => format!("Found the running agent of {session}"),
        None => format!("Started in Herdr Core: {}", program.command.join(" ")),
    });
    Ok(Started {
        process: AgentProcess::Kept(opened.process),
        output: opened.output,
        past: opened.past,
    })
}

/// Starts a process that ends with the host.
pub fn start_child(command: &[String], folder: Option<&Path>, log: &AgentLog) -> Result<Started> {
    let (sender, output) = mpsc::unbounded_channel();
    let process = LineProcess::spawn(command, folder, sender)?;
    log.note(format!("Started: {}", command.join(" ")));
    Ok(Started {
        process: AgentProcess::Child(process),
        output,
        past: None,
    })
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
