//! What the core has to know about the agent, in the order in which it happened.

use std::time::Duration;

use tokio::{sync::mpsc, task::JoinHandle, time::timeout};

use super::{core::Core, files::Start};
use crate::terminal::{self, Report};

/// A core that hangs must not hide the state of the agent.
const CORE_LIMIT: Duration = Duration::from_secs(5);

/// Passes the reports on for as long as the keeper runs. The core gets the facts about a stop before the state that
/// shows it, because the state makes it tell the owner of the agent. The task ends after the last report.
pub fn pass_on(start: &Start) -> (mpsc::UnboundedSender<Report>, JoinHandle<()>) {
    let (sender, mut reports) = mpsc::unbounded_channel();
    let core = Core::new(start.core.clone());
    let own_terminal = start.terminal.clone();
    let passes = tokio::spawn(async move {
        let mut has_failed = false;
        while let Some(report) = reports.recv().await {
            if let Some(own_terminal) = &own_terminal
                && let Err(error) = tell(&core, own_terminal, &report).await
                && !has_failed
            {
                // The next stops would only repeat it.
                has_failed = true;
                terminal::note(&format!("The core does not know why the agent stopped: {error:#}"));
            }
            if let Report::State { sequence, .. } = report {
                terminal::write(&sequence);
            }
        }
    });
    (sender, passes)
}

async fn tell(core: &Core, terminal: &str, report: &Report) -> anyhow::Result<()> {
    match report {
        Report::State { stop: Some(stop), .. } | Report::WorkEnded(stop) => {
            timeout(CORE_LIMIT, core.stopped(terminal, stop)).await?
        }
        Report::State { stop: None, .. } => Ok(()),
        Report::OwnWork(has_work) => timeout(CORE_LIMIT, core.set_own_work(terminal, *has_work)).await?,
        Report::UserWrites => timeout(CORE_LIMIT, core.user_writes(terminal)).await?,
    }
}
