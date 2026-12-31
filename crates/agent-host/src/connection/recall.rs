//! The records of the memory that help with a message. The search for them takes a moment, so the message waits here, and
//! the later messages of the session wait behind it.

use std::{
    collections::{HashMap, VecDeque},
    fmt::Debug,
    mem,
    sync::{Mutex, MutexGuard},
};

use futures_util::future::BoxFuture;
use serde_json::Value;
use tokio::task::AbortHandle;

use super::Connection;
use crate::{
    asides::{self, prompt_of},
    convert::meta::FROM_CORE,
    history::{Item, Role},
    list::Chat,
    waiting::waiting,
};

pub trait Recall: Debug + Send + Sync {
    /// Whether a search can find something now. Without this, no message waits.
    fn is_on(&self) -> bool;

    /// What the model has to know, or nothing. It answers soon, also when the search fails.
    fn recall(&self, asked: Asked) -> BoxFuture<'_, Option<String>>;
}

pub struct Asked {
    pub chat: Chat,
    pub message: String,
    /// The last answer of the agent. A short message often means something in it.
    pub reply: String,
}

/// A message for the agent, and the journal line that it comes from.
type Given = (Value, Option<usize>);

/// The search of each session that has one.
#[derive(Default)]
pub struct Searches(Mutex<HashMap<String, Search>>);

struct Search {
    prompt: Given,
    later: VecDeque<Given>,
    task: AbortHandle,
}

impl Searches {
    fn all(&self) -> MutexGuard<'_, HashMap<String, Search>> {
        self.0.lock().expect("no code panics while it holds the searches")
    }
}

impl Search {
    fn has(&self, request: &Value) -> bool {
        self.messages().any(|(message, _)| message["id"] == *request)
    }

    fn messages(&self) -> impl Iterator<Item = &Given> {
        [&self.prompt].into_iter().chain(&self.later)
    }
}

/// The words of a message of the user. An agent searches the memory itself for the rest: Circus writes only notices, and a
/// parent writes to its helper without the mark of Core, but with a tag.
fn words_of(message: &Value) -> Option<String> {
    if message["params"]["_meta"][FROM_CORE] == true {
        return None;
    }
    let texts: Vec<_> = prompt_of(message)?.iter().filter_map(|block| block["text"].as_str()).collect();
    Some(texts.join("\n")).filter(|text| !text.trim().is_empty() && !text.trim_start().starts_with("<hc from=\""))
}

impl Connection {
    /// Whoever calls this holds the lock of the outbox.
    pub(super) fn give(&self, message: Value, cause: Option<usize>) {
        let mut searches = self.searches.all();
        let session = message["params"]["sessionId"].as_str().map(str::to_owned);
        let stopped = match message["method"].as_str() {
            Some("session/cancel" | "session/close") => session.clone(),
            Some("$/cancel_request") => {
                let request = &message["params"]["requestId"];
                searches.iter().find(|(_, search)| search.has(request)).map(|(session, _)| session.clone())
            }
            _ => None,
        };
        if let Some(search) = stopped.and_then(|session| searches.remove(&session)) {
            self.give_without_records(search);
        }
        match session.and_then(|session| searches.get_mut(&session)) {
            Some(search) => search.later.push_back((message, cause)),
            None => self.give_in_turn(&mut searches, [(message, cause)].into()),
        }
    }

    /// Before the agent ends. A message that waits must not be lost with it.
    pub(super) fn end_searches(&self) {
        for (_, search) in mem::take(&mut *self.searches.all()) {
            self.give_without_records(search);
        }
    }

    fn give_without_records(&self, Search { prompt, later, task }: Search) {
        task.abort();
        for (message, cause) in [prompt].into_iter().chain(later) {
            self.pass(message, cause);
        }
    }

    /// Gives messages of one session until one of them needs a search.
    fn give_in_turn(&self, searches: &mut HashMap<String, Search>, mut messages: VecDeque<Given>) {
        while let Some((message, cause)) = messages.pop_front() {
            let Some((session, task)) = self.search(&message) else {
                self.pass(message, cause);
                continue;
            };
            searches.insert(session, Search { prompt: (message, cause), later: messages, task });
            return;
        }
    }

    fn search(&self, message: &Value) -> Option<(String, AbortHandle)> {
        let recall = self.agent.recall.clone().filter(|recall| recall.is_on())?;
        let words = words_of(message)?;
        let session = message["params"]["sessionId"].as_str()?.to_owned();
        let connection = self.itself.upgrade()?;
        let (chat, request) = (Chat { agent: self.agent.id.clone(), session: session.clone() }, message["id"].clone());
        let task = self.runtime.spawn(async move {
            let reply = connection.last_reply(&chat.session).await;
            let session = chat.session.clone();
            let text = recall.recall(Asked { chat, message: words, reply }).await;
            connection.found(&session, &request, text);
        });
        Some((session, task.abort_handle()))
    }

    async fn last_reply(&self, session: &str) -> String {
        let (recorder, session) = (self.recorder.clone(), session.to_owned());
        let page = waiting(move || recorder.page(&session, None)).await;
        let updates = page.map(|page| page.updates).unwrap_or_else(|error| {
            self.log.note(format!("The memory does not know the last answer: {error:#}"));
            Vec::new()
        });
        let mut items = updates.into_iter().rev().map(|update| Item { key: String::new(), update });
        items.find(|item| item.role() == Role::Reply).map(|item| item.text()).unwrap_or_default()
    }

    fn found(&self, session: &str, request: &Value, text: Option<String>) {
        let mut searches = self.searches.all();
        // A stop can be faster, and then the session can have the search for a later message.
        if searches.get(session).is_none_or(|search| search.prompt.0["id"] != *request) {
            return;
        }
        let Some(Search { prompt: (mut message, cause), later, .. }) = searches.remove(session) else {
            return;
        };
        if let Some(text) = text {
            asides::MEMORY.add(&mut message, &text);
        }
        self.pass(message, cause);
        self.give_in_turn(&mut searches, later);
    }
}
