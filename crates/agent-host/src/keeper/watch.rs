//! The agent as its terminal shows it, and what the terminal has for the agent.

use anyhow::{Context, Result};
use tokio::{
    task::JoinHandle,
    time::{Instant, sleep_until},
};

use super::{
    files::{SessionFiles, Start},
    mail::Mail,
    reports,
};
use crate::{
    acp,
    agents::Protocol,
    pi,
    terminal::{Input, Screen, Sign},
};

pub struct Watch {
    observer: Observer,
    pub screen: Screen,
    pub input: Input,
    pub mail: Mail,
    /// The user wants to stop the work, and no host knows it yet.
    pub interrupts: bool,
    /// A host that is on its way out can miss a new message, so its end calls another one. Only once for a message:
    /// a session that never opens would call forever.
    pub calls_again: bool,
    /// Until then, the called host can still come.
    pub host_comes_until: Option<Instant>,
    /// Passes the reports of the screen to the core.
    reports: JoinHandle<()>,
}

/// What one line of the agent says. Nobody sees it before `Watch::show`.
pub struct Seen {
    signs: Vec<Sign>,
    is_for_host: bool,
    /// The line ends a turn that nobody in Circus stopped. The end of the agent does this too.
    pub is_cut: bool,
}

/// Reads the protocol of the agent.
enum Observer {
    Pi(Box<pi::observer::Observer>),
    Acp(Box<acp::observer::Observer>),
}

impl Watch {
    /// `is_woken`: the terminal had this session before.
    pub fn new(start: &Start, files: &SessionFiles, is_woken: bool) -> Result<Self> {
        let program = &start.program;
        let (sender, reports) = reports::pass_on(start);
        let mut screen = Screen::open(&program.agent, start.title.clone(), sender);
        let observer = match program.protocol {
            Protocol::PiRpc => {
                let folder = program.folder.clone();
                Observer::Pi(Box::new(pi::observer::Observer::new(folder)))
            }
            protocol => {
                // Nothing else tells the core about an agent that waits for its first host.
                screen.show(Sign::Accepted(false));
                Observer::Acp(Box::new(acp::observer::Observer::new(protocol, is_woken)))
            }
        };
        Ok(Self {
            observer,
            screen,
            input: Input::default(),
            mail: Mail::open(files).context("read the messages")?,
            interrupts: false,
            calls_again: false,
            host_comes_until: None,
            reports,
        })
    }

    /// The commands for the agent whose answers only the keeper needs.
    pub fn questions(&self) -> Vec<String> {
        match self.observer {
            Observer::Pi(_) => pi::observer::Observer::questions().into(),
            Observer::Acp(_) => Vec::new(),
        }
    }

    /// Whether a new process of the agent can open the session.
    pub fn can_open_again(&self) -> bool {
        match &self.observer {
            Observer::Pi(_) => true,
            Observer::Acp(observer) => observer.can_open_again(),
        }
    }

    /// Reads a line for the agent.
    pub fn read_input(&mut self, line: &str) {
        let signs = match &mut self.observer {
            Observer::Pi(observer) => observer.read_input(line),
            Observer::Acp(observer) => observer.read_input(line),
        };
        self.show_signs(signs);
    }

    /// Returns when the core has the last report.
    pub async fn finish(self) {
        drop(self.screen);
        // An error means that the task is gone already.
        let _ = self.reports.await;
    }

    /// Reads a line of the agent.
    pub fn read_output(&mut self, line: &str) -> Seen {
        let (signs, is_for_host, is_stopped) = match &mut self.observer {
            Observer::Pi(observer) => {
                let seen = observer.read_output(line);
                (seen.signs, !seen.is_own, observer.is_stopped)
            }
            Observer::Acp(observer) => (observer.read_output(line), true, observer.is_stopped),
        };
        let is_cut = self.screen.is_working() && !is_stopped && signs.iter().any(is_cancelled);
        Seen { signs, is_for_host, is_cut }
    }

    /// Shows what a line said. Returns `false` if the host must not get the line.
    pub fn show(&mut self, seen: Seen) -> bool {
        self.show_signs(seen.signs);
        seen.is_for_host
    }

    /// The message from the terminal that the last line of the agent answered. Only the host can know this for Pi and
    /// for ACP v1.
    pub fn answered_letter(&mut self) -> Option<String> {
        match &mut self.observer {
            Observer::Pi(_) => None,
            Observer::Acp(observer) => observer.answered_letter(),
        }
    }

    fn show_signs(&mut self, signs: Vec<Sign>) {
        for sign in signs {
            self.screen.show(sign);
        }
        self.interrupts &= self.screen.is_working();
    }

    /// Waits for what changes the state without a line: the end of a question, and a host that does not come.
    pub async fn next_change(&mut self) {
        let host_comes_until = self.host_comes_until;
        let host_is_late = async {
            match host_comes_until {
                Some(end) => sleep_until(end).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = self.screen.question_ends() => self.screen.end_questions(),
            () = host_is_late => {
                self.host_comes_until = None;
                self.interrupts = false;
                self.screen.set_delivers(false);
            }
        }
    }
}

fn is_cancelled(sign: &Sign) -> bool {
    matches!(sign, Sign::Update(update) if update["state"] == "idle" && update["stopReason"] == "cancelled")
}
