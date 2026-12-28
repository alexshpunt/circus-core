//! The end of a helper that its owner needs no more. The agent asks for it with `hc agents close`. The conversation of
//! the helper goes too, and only the agent keeps its own copy of the session.

use std::{sync::Arc, time::Duration};

use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Failure, Host, SessionName};
use crate::{history::Conversation, keeper::Member, waiting::waiting};

/// An agent saves its session at its end.
const CLOSE_LIMIT: Duration = Duration::from_secs(60);

#[derive(Deserialize)]
pub struct Wanted {
    /// The terminal of the helper.
    terminal: String,
    /// The terminal of the agent that asks.
    owner: String,
}

#[derive(Serialize)]
pub struct Closed {
    agent: String,
    session: String,
    terminal: String,
}

/// The windows take these chats away, also a window that was closed meanwhile.
pub(super) async fn list(State(host): State<Arc<Host>>) -> Result<Json<Vec<SessionName>>, Failure> {
    let closed = waiting(move || host.store.closed()).await?.into_iter();
    Ok(Json(closed.map(|(agent, session)| SessionName { agent, session }).collect()))
}

/// Answers with the helper and all helpers under it.
pub async fn close(State(host): State<Arc<Host>>, Json(wanted): Json<Wanted>) -> Result<Json<Vec<Closed>>, Failure> {
    Ok(Json(host.close_helper(&wanted).await?))
}

impl Host {
    async fn close_helper(&self, Wanted { terminal, owner }: &Wanted) -> Result<Vec<Closed>, Failure> {
        let keepers = self.keepers().ok_or_else(|| Failure::refused("The agents have no terminals for helpers"))?;
        let family = keepers.family(terminal).await?;
        check(&family, terminal, owner)?;

        // The lowest ones first: the core ends the helpers of an agent with it, and a failure leaves no helper without
        // its owner.
        for member in family.iter().rev() {
            let Member { chat, owner, .. } = member;
            keepers.end_for(owner.as_deref().expect("each member has an owner"), member).await?;
            let connection = self.running(self.slot(&chat.agent)?).await?;
            connection.ask("session/close", json!({ "sessionId": chat.session }), CLOSE_LIMIT).await?;
            keepers.forget(&chat.session).await?;
            let (store, agent, session) = (self.store.clone(), chat.agent.clone(), chat.session.clone());
            waiting(move || store.close(Conversation { agent: &agent, session: &session })).await?;
            self.announce_helper(&chat.agent, &chat.session)?;
        }
        let closed = family.into_iter().map(|Member { chat, terminal, .. }| Closed {
            agent: chat.agent,
            session: chat.session,
            terminal,
        });
        Ok(closed.collect())
    }

    /// The user can open a session again that the agent kept. Then the windows show it like any other chat.
    pub(super) async fn reopen(&self, agent: &str, message: &Value) -> Result<(), Failure> {
        let session = message["params"]["sessionId"].as_str().filter(|_| message["method"] == "session/resume");
        let Some(session) = session else { return Ok(()) };
        let (store, id, name) = (self.store.clone(), agent.to_owned(), session.to_owned());
        if waiting(move || store.reopen(Conversation { agent: &id, session: &name })).await? {
            self.announce_helper(agent, session)?;
        }
        Ok(())
    }
}

/// An agent must not take a chat from the user or from another agent, so one such chat stops everything.
fn check(family: &[Member], terminal: &str, asks: &str) -> Result<(), Failure> {
    let Some(helper) = family.first() else {
        return Err(Failure::refused(format!("{terminal} has no chat of Circus. End it with `hc kill {terminal}`")));
    };
    match &helper.owner {
        None => return Err(Failure::refused(format!("{terminal} is not your helper"))),
        Some(owner) if owner != asks => {
            return Err(Failure::refused(format!("{terminal} works for another agent, {owner}")));
        }
        Some(_) => {}
    }
    for Member { terminal, with_user, is_claimed, .. } in family {
        if *is_claimed {
            let way = format!("Let it go with `hc agents release {terminal}`");
            return Err(Failure::refused(format!("{terminal} is no chat that an agent started. {way}")));
        }
        if *with_user {
            return Err(Failure::refused(format!("The user talks with {terminal}, so it stays open")));
        }
    }
    Ok(())
}
