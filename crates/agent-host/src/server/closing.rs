//! The end of a helper that its owner needs no more. The agent asks for it with `circus agents close`. The chat of
//! the helper leaves the windows, and its history stays without the pictures of its steps.

use std::{
    collections::HashSet,
    sync::Arc,
    thread::{self, JoinHandle},
    time::Duration,
};

use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Failure, Host, SessionName};
use crate::{
    connection::Connection,
    history::{About, ClosedChat, Conversation, Owner},
    keeper::{Knock, Member},
    list::{Chat, List},
    waiting::waiting,
};

/// An agent saves its session at its end.
pub(super) const CLOSE_LIMIT: Duration = Duration::from_secs(60);

#[derive(Deserialize)]
pub struct Wanted {
    /// The terminal of the helper.
    terminal: String,
    #[serde(flatten)]
    owner: Asks,
}

/// The agent that asks.
#[derive(Deserialize)]
enum Asks {
    /// Its terminal.
    #[serde(rename = "owner")]
    Here(String),
    /// Its chat on another computer.
    #[serde(rename = "owner_chat")]
    Afar(Chat),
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

/// For the search of the user, which also finds a chat that no window shows any more.
pub(super) async fn tell(State(host): State<Arc<Host>>) -> Result<Json<Vec<ClosedChat>>, Failure> {
    Ok(Json(waiting(move || host.store.closed_chats()).await?))
}

/// Answers with the helper and all helpers under it.
pub async fn close(State(host): State<Arc<Host>>, Json(wanted): Json<Wanted>) -> Result<Json<Vec<Closed>>, Failure> {
    Ok(Json(host.close_helper(&wanted).await?))
}

impl Host {
    async fn close_helper(&self, Wanted { terminal, owner }: &Wanted) -> Result<Vec<Closed>, Failure> {
        let keepers = self.keepers().ok_or_else(|| Failure::refused("The agents have no terminals for helpers"))?;
        let family = keepers.family(terminal).await?;
        let is_owner = |helper: &Member| match owner {
            Asks::Here(terminal) => helper.owner.as_ref() == Some(terminal),
            Asks::Afar(chat) => {
                let session = &helper.chat.session;
                keepers.has_owner_afar(session)
                    && keepers.owner_of(session).is_some_and(|owner| Chat::from(owner) == *chat)
            }
        };
        check(&family, terminal, is_owner)?;

        // The lowest ones first: the core ends the helpers of an agent with it, and a failure leaves no helper without
        // its owner.
        for member in family.iter().rev() {
            let Member { chat, owner, .. } = member;
            let connection = self.running(self.slot(&chat.agent)?).await?;
            if keepers.has_unread(&chat.session) {
                read_rest(&connection, chat).await;
            }
            // The files of the chat go away with it.
            let about = About {
                title: keepers.chat_in(&member.terminal).and_then(|chat| chat.title),
                folder: Some(chat.folder.clone()),
                owner: keepers.owner_of(&chat.session).map(|Knock { agent, session, .. }| Owner { agent, session }),
            };
            keepers.end_for(owner.as_deref().expect("each member has an owner"), member).await?;
            connection.ask("session/close", json!({ "sessionId": chat.session }), CLOSE_LIMIT).await?;
            keepers.forget(&chat.session).await?;
            let (store, agent, session) = (self.store.clone(), chat.agent.clone(), chat.session.clone());
            waiting(move || store.close(Conversation { agent: &agent, session: &session }, &about)).await?;
            self.store.empty_pictures_soon();
            self.announce_helper(&chat.agent, &chat.session)?;
        }
        let closed = family.into_iter().map(|Member { chat, terminal, .. }| Closed {
            agent: chat.agent,
            session: chat.session,
            terminal,
        });
        Ok(closed.collect())
    }

    /// Goes on with what the last host left, and once takes the chats that were closed before the history knew of it: all
    /// that are not in the list and have no terminal.
    pub fn empty_old_pictures(&self, list: Arc<List>) -> JoinHandle<()> {
        let (store, sessions) = (self.store.clone(), self.keepers().map(|keepers| keepers.sessions()));
        thread::spawn(move || {
            let work = || {
                let open = list.chats()?;
                // A window did not bring its chats yet.
                if !open.is_empty() {
                    let running: HashSet<_> = sessions.transpose()?.unwrap_or_default().into_iter().collect();
                    store.let_old_pictures_go(|of| {
                        let chat = Chat { agent: of.agent.to_owned(), session: of.session.to_owned() };
                        open.contains(&chat) || running.contains(of.session)
                    })?;
                }
                store.empty_pictures()
            };
            if let Err(error) = work() {
                eprintln!("The pictures of closed chats are still in the history: {error:#}");
            }
        })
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

/// The agent worked on while no host ran, and the history has nothing of that yet. The helper ends also without it.
async fn read_rest(connection: &Connection, Knock { session, folder, .. }: &Knock) {
    let from_start = json!({ "type": "start" });
    let params = json!({ "sessionId": session, "cwd": folder, "mcpServers": [], "replayFrom": from_start });
    if let Err(error) = connection.ask("session/resume", params, CLOSE_LIMIT).await {
        println!("The history has no end of {session}: {error:#}");
    }
}

/// An agent must not take a chat from the user or from another agent, so one such chat stops everything.
fn check(family: &[Member], terminal: &str, is_owner: impl Fn(&Member) -> bool) -> Result<(), Failure> {
    let Some(helper) = family.first() else {
        return Err(Failure::refused(format!(
            "{terminal} has no chat of Circus. End it with `circus kill {terminal}`"
        )));
    };
    match &helper.owner {
        None => return Err(Failure::refused(format!("{terminal} is not your helper"))),
        Some(owner) if !is_owner(helper) => {
            return Err(Failure::refused(format!("{terminal} works for another agent, {owner}")));
        }
        Some(_) => {}
    }
    for Member { terminal, with_user, is_claimed, .. } in family {
        if *is_claimed {
            let way = format!("Let it go with `circus agents release {terminal}`");
            return Err(Failure::refused(format!("{terminal} is no chat that an agent started. {way}")));
        }
        if *with_user {
            return Err(Failure::refused(format!("The user talks with {terminal}, so it stays open")));
        }
    }
    Ok(())
}
