//! The terminals that the user starts in a chat. They belong to the user alone, so no agent hears of them.

use std::{collections::HashMap, path::Path, time::Duration};

use anyhow::{Context, Result};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{sync::broadcast, time::timeout};

use super::{
    Keepers, browser,
    terminals::{About, Terminal},
};

const START_LIMIT: Duration = Duration::from_secs(10);
/// Nobody types `exit` so soon after the start.
const EARLY: SignedDuration = SignedDuration::from_secs(5);

/// The label of such a terminal.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Shell {
    id: String,
    chat: String,
    number: usize,
    started: Timestamp,
}

/// What a window shows of the terminal besides its output.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ListedShell {
    pub id: String,
    /// The name that the window gave the chat.
    pub chat: String,
    /// Tells the terminals of one chat apart. It stays as it is when another terminal goes away.
    pub number: usize,
    started_at: Timestamp,
    ended_at: Option<Timestamp>,
    exit_code: Value,
    /// Where it works now.
    folder: Option<String>,
}

/// A notification that a program in the terminal printed for the user.
#[derive(Clone, Debug, Serialize)]
pub struct ShellNotice {
    id: String,
    chat: String,
    title: Option<String>,
    body: String,
    /// A window reads old entries of the journal too, and they are no news.
    time: Timestamp,
}

impl About for Shell {
    const LABEL: &str = "circus.shell";

    fn id(&self) -> &str {
        &self.id
    }

    fn is_shown(&self) -> bool {
        true
    }
}

impl Terminal<Shell> {
    /// Whether the shell ended without the user. A shell passes on the code of its last command, so after an `exit` of
    /// the user an error code says nothing.
    fn failed(&self) -> bool {
        let Some(end) = self.end.as_ref().filter(|end| !end.was_killed) else {
            return false;
        };
        let is_early = end.time.is_none_or(|time| time.duration_since(self.about.started) < EARLY);
        end.exit_code.is_null() || (end.exit_code != 0 && is_early)
    }

    fn listed(&self) -> ListedShell {
        let Shell { id, chat, number, started } = self.about.clone();
        let (ended_at, exit_code) = self.end.as_ref().map(|end| (end.time, end.exit_code.clone())).unwrap_or_default();
        ListedShell { id, chat, number, started_at: started, ended_at, exit_code, folder: self.folder.clone() }
    }
}

impl Keepers {
    /// The shells that run or failed, the oldest first. `None`: Circus Core did not tell them yet.
    pub fn shells(&self) -> Option<Vec<ListedShell>> {
        self.knows_terminals().then(|| listed(&self.shells.follow().borrow()))
    }

    /// Calls `changed` when the host knows the shells and after each change of the list, until the host ends.
    pub async fn follow_shells(&self, changed: impl Fn()) {
        let mut shells = self.shells.follow();
        while self.relations_known().await.is_err() {}
        let mut told = listed(&shells.borrow_and_update());
        changed();
        while shells.changed().await.is_ok() {
            let now = listed(&shells.borrow_and_update());
            if now != told {
                changed();
                told = now;
            }
        }
    }

    /// Each notification from a shell of the user from now on.
    pub fn shell_notices(&self) -> broadcast::Receiver<ShellNotice> {
        self.shell_notices.subscribe()
    }

    pub(super) fn pass_notice(&self, event: &Value) {
        if event["type"] != "notification" {
            return;
        }
        let shells = self.shells.follow();
        let Some(shell) = event["terminal"].as_str().and_then(|address| shells.borrow().get(address).cloned()) else {
            return;
        };
        let Shell { id, chat, .. } = shell.about;
        let data = &event["data"];
        let title = data["title"].as_str().map(str::to_owned);
        let body = data["body"].as_str().unwrap_or_default().to_owned();
        // Nobody listens in a host without windows.
        let _ = self.shell_notices.send(ShellNotice { id, chat, title, body, time: Timestamp::now() });
    }

    /// Starts the shell of the user in the folder. A second request with the same ID starts nothing.
    pub async fn start_shell(&self, id: &str, chat: &str, folder: &Path) -> Result<ListedShell> {
        self.run_in_shell(id, chat, folder, &[]).await
    }

    /// The same for one command in place of the shell.
    pub async fn run_in_shell(&self, id: &str, chat: &str, folder: &Path, command: &[String]) -> Result<ListedShell> {
        // Two terminals that start at once must not get the same number.
        let _turn = self.shell_starts.lock().await;
        if !self.knows_terminals() {
            self.core.start_core().await?;
            self.relations_known().await?;
        }
        if let Some(known) = self.shells.find(id) {
            return Ok(known.listed());
        }
        let own: Vec<_> = self.shells().into_iter().flatten().filter(|shell| shell.chat == chat).collect();
        let is_free = |number: &usize| own.iter().all(|shell| shell.number != *number);
        let number = (1..).find(is_free).expect("the list has an end");
        let shell = Shell { id: id.to_owned(), chat: chat.to_owned(), number, started: Timestamp::now() };
        let label = (Shell::LABEL, &*serde_json::to_string(&shell)?);
        if command.is_empty() {
            let environment = browser::variable(self.folder())?.into_iter().collect();
            self.core.run_shell(label, folder, &environment).await?;
        } else {
            self.core.run_once(label, folder, command).await?;
        }

        // The window attaches at once, so the terminal must be known.
        let mut shells = self.shells.follow();
        let known = timeout(START_LIMIT, shells.wait_for(|known| known.values().any(|one| one.about == shell))).await;
        let known = known.context("Circus Core did not tell about the new terminal")?.context("the host ends")?;
        let started = known.values().find(|one| one.about == shell).expect("the wait found it");
        Ok(started.listed())
    }

    /// Ends the shell, or takes away one that failed. Returns `false` if it is gone already.
    pub async fn end_shell(&self, id: &str) -> Result<bool> {
        self.relations_known().await?;
        let Some(shell) = self.shells.find(id) else {
            return Ok(false);
        };
        if shell.is_running() {
            self.core.end_command(&shell.address).await?;
        } else {
            self.core.remove(&shell.address).await?;
        }
        Ok(true)
    }
}

fn listed(known: &HashMap<String, Terminal<Shell>>) -> Vec<ListedShell> {
    let shown = known.values().filter(|shell| shell.is_running() || shell.failed());
    let mut listed: Vec<_> = shown.map(Terminal::listed).collect();
    listed.sort_by(|a, b| (a.started_at, &a.id).cmp(&(b.started_at, &b.id)));
    listed
}
