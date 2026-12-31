//! The process of one Pi session.

use tokio::sync::mpsc;

use super::rpc::Rpc;
use crate::{
    agent_process::{self, Started},
    agents::Program,
    convert::sink::Failure,
    journal::AgentLog,
    keeper::{Keepers, Past},
    process::Output,
};

/// A Pi process with the session that its arguments chose.
pub struct StartedPi {
    pub rpc: Rpc,
    pub output: mpsc::UnboundedReceiver<Output>,
    /// Only for a process that worked before this host found it.
    pub past: Option<Past>,
    pub has_record_hook: bool,
}

/// Finds the Pi process of the session, or starts one in the folder. Without keepers it ends with the host.
pub async fn open_pi(
    keepers: Option<&Keepers>,
    program: &Program,
    session: &str,
    log: AgentLog,
) -> Result<StartedPi, Failure> {
    let Started { process, output, past, toolset } = agent_process::open(keepers, session, program, &log).await?;
    let rpc = Rpc::new(process, log, session.to_owned());
    Ok(StartedPi { rpc, output, past, has_record_hook: toolset.has_record_hook })
}
