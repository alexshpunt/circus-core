//! The agents that finished the task of their user. An agent also stops to wait for a build or for a helper, so only the
//! agent itself knows it, and it says so with `circus agents done`. The windows light up the chat then.

use std::sync::Arc;

use anyhow::Result;
use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::task::spawn_blocking;

use super::{Failure, Host, SessionName};
use crate::{
    history::Conversation,
    journal::{Direction, Entry},
    waiting::waiting,
};

/// The note in the journal that the list is another one now.
const DONE_CHANGED: &str = "_circus/done_changed";

#[derive(Deserialize)]
pub struct Wanted {
    /// The terminal of the agent that asks.
    terminal: String,
}

#[derive(Serialize)]
pub struct Done {
    #[serde(flatten)]
    of: SessionName,
    /// A window knows by it whether its user saw this one already.
    time: String,
}

pub async fn list(State(host): State<Arc<Host>>) -> Result<Json<Vec<Done>>, Failure> {
    let store = host.store.clone();
    let done = waiting(move || store.done()).await?.into_iter();
    Ok(Json(done.map(|(agent, session, time)| Done { of: SessionName { agent, session }, time }).collect()))
}

pub async fn mark(State(host): State<Arc<Host>>, Json(wanted): Json<Wanted>) -> Result<Json<SessionName>, Failure> {
    let chat = host.keepers().and_then(|keepers| keepers.session_in(&wanted.terminal));
    let chat = chat.ok_or_else(|| Failure::refused("You are not in a chat of Circus"))?;
    let (store, agent, session) = (host.store.clone(), chat.agent.clone(), chat.session.clone());
    waiting(move || store.mark_done(Conversation { agent: &agent, session: &session })).await?;
    host.announce_done(&chat.agent, &chat.session)?;
    Ok(Json(SessionName { agent: chat.agent, session: chat.session }))
}

impl Host {
    /// A new message of the user is a new task. The message does not wait for the disk.
    pub(super) fn begin_task(self: &Arc<Self>, agent: &str, message: &Value) {
        let session = message["params"]["sessionId"].as_str().filter(|_| message["method"] == "session/prompt");
        let Some(session) = session else { return };
        let (host, agent, session) = (self.clone(), agent.to_owned(), session.to_owned());
        spawn_blocking(move || {
            let forgotten = host.store.forget_done(Conversation { agent: &agent, session: &session });
            let told =
                forgotten.and_then(|was_done| if was_done { host.announce_done(&agent, &session) } else { Ok(()) });
            if let Err(error) = told {
                println!("{session} still looks done: {error:#}");
            }
        });
    }

    /// The windows ask for the list again.
    fn announce_done(&self, agent: &str, session: &str) -> Result<()> {
        let message = json!({ "jsonrpc": "2.0", "method": DONE_CHANGED, "params": { "sessionId": session } });
        self.journal.append(&Entry { message: Some(message), ..Entry::new(agent, Direction::Host) })?;
        Ok(())
    }
}
