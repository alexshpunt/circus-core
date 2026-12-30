//! Which sessions lost their agent, and which have it again. Someone who holds a thing for an agent, such as its task,
//! has to know it.

use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use tokio::{sync::broadcast, time::sleep};

use super::{Keepers, files::SessionFiles};

/// How long the process of a session that did not open can take to end.
const END_LIMIT: Duration = Duration::from_secs(3);
/// A reader that is so far behind misses some.
const MAX_WAITING: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Life {
    /// The agent of this session crashed or cannot start again. One that was closed, that sleeps or that the core starts
    /// again after a restart is not lost.
    Lost(String),
    /// The session opened.
    Back(String),
}

#[derive(Clone, Debug)]
pub(super) struct Lives(broadcast::Sender<Life>);

/// The session of a process, or nothing after the host asked for its end.
#[derive(Clone, Default)]
pub(super) struct Holder(Arc<Mutex<Option<String>>>);

impl Default for Lives {
    fn default() -> Self {
        Self(broadcast::Sender::new(MAX_WAITING))
    }
}

impl Holder {
    pub fn set(&self, session: Option<&str>) {
        *self.session() = session.map(str::to_owned);
    }

    fn get(&self) -> Option<String> {
        self.session().clone()
    }

    fn session(&self) -> MutexGuard<'_, Option<String>> {
        self.0.lock().expect("no code panics while it holds the session")
    }
}

impl Keepers {
    /// Everything from now on.
    pub fn lives(&self) -> broadcast::Receiver<Life> {
        self.lives.0.subscribe()
    }

    /// The answer to a request that opens a session.
    pub fn opened(&self, session: String, is_open: bool) {
        if is_open {
            self.tell(Life::Back(session));
            return;
        }
        let keepers = self.clone();
        tokio::spawn(async move {
            sleep(END_LIMIT).await;
            keepers.look_for(session);
        });
    }

    /// The process of the holder is gone.
    pub(super) fn ended(&self, holder: &Holder) {
        if let Some(session) = holder.get() {
            self.look_for(session);
        }
    }

    /// A keeper takes the files of its session away, or the name of the terminal in them, when nobody can wake the agent.
    fn look_for(&self, session: String) {
        let start = SessionFiles::new(self.folder(), &session).start();
        if !start.is_ok_and(|start| start.terminal.is_some()) {
            self.tell(Life::Lost(session));
        }
    }

    fn tell(&self, life: Life) {
        // Without a reader nobody holds a thing for the agents.
        let _ = self.lives.0.send(life);
    }
}
