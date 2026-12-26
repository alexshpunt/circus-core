//! How a keeper reaches a host that did not open its session. The host listens at a socket in the state folder, and
//! the keeper says there which session has something for it.

use std::{fs, path::Path, time::Duration};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    time::sleep,
};

use super::files::{SessionFiles, Start, sessions_with_mail};

const SOCKET: &str = "host.sock";
const TRY_AGAIN: Duration = Duration::from_secs(1);

/// A session that wants its host.
#[derive(Debug, Serialize, Deserialize)]
pub struct Knock {
    pub agent: String,
    pub session: String,
    pub folder: String,
}

impl Knock {
    pub fn new(session: &str, start: &Start) -> Self {
        Self {
            agent: start.program.agent.clone(),
            session: session.to_owned(),
            folder: start.program.folder.to_string_lossy().into_owned(),
        }
    }

    /// Fails if no host runs.
    pub async fn knock(&self, folder: &Path) -> Result<()> {
        let mut host = UnixStream::connect(folder.join(SOCKET)).await?;
        host.write_all(&serde_json::to_vec(self)?).await?;
        Ok(())
    }
}

/// The side of the host.
pub struct Door {
    listener: UnixListener,
    /// Sessions with messages from the time without a host.
    waiting: Vec<Knock>,
}

impl Door {
    /// Takes the place of the host before.
    pub fn open(folder: &Path) -> Result<Self> {
        let socket = folder.join(SOCKET);
        // Without a former host there is no socket.
        let _ = fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket)
            .with_context(|| format!("listen on {}", socket.display()))?;
        // The socket is there first: a message that comes now is in the list or knocks.
        let sessions = sessions_with_mail(folder).context("look for messages")?;
        let waiting = sessions.into_iter().filter_map(|session| {
            let start = SessionFiles::new(folder, &session).start().ok()?;
            Some(Knock::new(&session, &start))
        });
        Ok(Self {
            listener,
            waiting: waiting.collect(),
        })
    }

    pub async fn next(&mut self) -> Knock {
        if let Some(knock) = self.waiting.pop() {
            return knock;
        }
        loop {
            let Ok((mut keeper, _)) = self.listener.accept().await else {
                // Too many open files, such as in a moment with much work.
                sleep(TRY_AGAIN).await;
                continue;
            };
            let mut text = Vec::new();
            // A keeper that dies while it knocks keeps its message in the file.
            if keeper.read_to_end(&mut text).await.is_ok()
                && let Ok(knock) = serde_json::from_slice(&text)
            {
                return knock;
            }
        }
    }
}
