//! The extensions as the listeners of each session: they hear that an agent came to rest, and their entries keep what the
//! agent gets with its next message or after a compaction.

use std::{
    collections::HashMap,
    fmt::{self, Debug, Formatter},
    sync::{Arc, Mutex, MutexGuard},
};

use anyhow::Result;
use futures_util::{FutureExt, future::BoxFuture};
use serde::Deserialize;
use serde_json::{Value, json};

use super::extensions::Scopes;
use crate::{
    connection::Listeners,
    extensions::commands::Commands,
    history::{Conversation, Store},
    list::Chat,
};

/// The agent and its session.
type Key = (String, String);

pub struct Extensions {
    commands: Arc<Commands>,
    store: Arc<Store>,
    scopes: Scopes,
    notes: Mutex<HashMap<Key, Vec<String>>>,
}

#[derive(Deserialize)]
struct Said {
    from: String,
    text: String,
}

impl Debug for Extensions {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        formatter.write_str("Extensions")
    }
}

impl Extensions {
    pub fn new(commands: Arc<Commands>, store: Arc<Store>, scopes: Scopes) -> Self {
        Self { commands, store, scopes, notes: Mutex::default() }
    }

    async fn tell_rest(&self, chat: &Chat, params: &Value) -> Result<Vec<Said>> {
        let of_projects = self.scopes.clone().of_chat(chat.clone()).await?;
        let said = self.commands.tell("rest", params, &of_projects).await?;
        said.into_iter().map(|said| Ok(serde_json::from_value(said)?)).collect()
    }

    fn notes(&self) -> MutexGuard<'_, HashMap<Key, Vec<String>>> {
        self.notes.lock().expect("no code panics while it holds the notes")
    }
}

impl Listeners for Extensions {
    fn rest(&self, chat: Chat, by_user: bool) -> BoxFuture<'_, Vec<String>> {
        async move {
            let params = json!({ "agent": chat.agent, "session": chat.session, "byUser": by_user });
            let said = self.tell_rest(&chat, &params).await;
            match said {
                Ok(said) => said
                    .into_iter()
                    .map(|Said { from, text }| format!("<circus from=\"{}\">{text}</circus>", from.replace('"', "")))
                    .collect(),
                Err(error) => {
                    eprintln!("The extensions did not hear that {} rests: {error:#}", chat.session);
                    Vec::new()
                }
            }
        }
        .boxed()
    }

    fn note(&self, chat: Chat, text: String) {
        self.notes().entry((chat.agent, chat.session)).or_default().push(text);
    }

    fn take_note(&self, chat: &Chat) -> Option<String> {
        let notes = self.notes().remove(&(chat.agent.clone(), chat.session.clone()))?;
        Some(notes.join("\n\n"))
    }

    fn context(&self, chat: &Chat) -> Option<String> {
        let of = Conversation { agent: &chat.agent, session: &chat.session };
        self.store.context(of).unwrap_or_else(|error| {
            eprintln!("{} does not get its context again: {error:#}", chat.session);
            None
        })
    }
}
