//! What the core runs again after a sleep, a restart or a crash of the keeper.

use tokio::task::JoinHandle;

use super::{core::Core, files::Start};
use crate::terminal;

pub struct Recovery {
    core: Core,
    terminal: String,
    /// Tells the core the last command. The next one waits for it, so that the core never gets an old one last.
    last: Option<JoinHandle<()>>,
}

impl Recovery {
    /// Returns nothing without a terminal.
    pub fn new(start: &Start) -> Option<Self> {
        Some(Self {
            core: Core::new(start.core.clone()),
            terminal: start.terminal.clone()?,
            last: None,
        })
    }

    pub fn prepare(&mut self, command: Vec<String>) {
        let core = self.core.clone();
        let terminal = self.terminal.clone();
        let last = self.last.take();
        self.last = Some(tokio::spawn(async move {
            wait_for(last).await;
            let prepared = async {
                core.recover_with(&terminal, &command).await?;
                core.sleep_only_on_command(&terminal).await
            };
            if let Err(error) = prepared.await {
                terminal::note(&format!("The terminal cannot sleep: {error:#}"));
            }
        }));
    }

    /// Makes the end of the keeper final. Without this, the core takes an end soon after a recovery for a failure,
    /// also one without an error, and tries again forever.
    pub async fn forget(self) {
        wait_for(self.last).await;
        if let Err(error) = self.core.never_recover(&self.terminal).await {
            terminal::note(&format!(
                "The core can start this terminal again: {error:#}"
            ));
        }
    }
}

async fn wait_for(task: Option<JoinHandle<()>>) {
    if let Some(task) = task {
        // The task tells its failure itself.
        let _ = task.await;
    }
}
