//! Gives an agent the records that help with a message. A search on this machine takes the likely ones by words and by
//! meaning, and the decision model that the user chose picks from them. Both models run in the extension of the memory.

use std::{
    fmt::{self, Debug, Formatter},
    sync::{
        Arc, OnceLock, Weak,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use futures_util::{FutureExt, future::BoxFuture};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    sync::{Notify, watch},
    time::{sleep, timeout},
};

use super::memory::Shared;
use crate::{
    connection::{Asked, Recall, Recalled},
    extensions::commands::Commands,
    history::Conversation,
    later::Hooks,
    list::Chat,
    memory::{Meaning, Memory, Record},
    summaries::Settings,
    waiting::waiting,
};

const EXTENSION: &str = "memory";
/// The type of the entry in a chat that its agent got records, or why it got none.
const ENTRY: &str = "memory_recall";
/// The agent works meanwhile, and the records come after one of its tools.
const LIMIT: Duration = Duration::from_secs(20);
const CANDIDATES: usize = 100;
/// The beginning of a long message tells what it is about, and the end of a long answer is the nearest to the message.
const MAX_MESSAGE_CHARS: usize = 8000;
const MAX_REPLY_CHARS: usize = 4000;
/// A message must not wait for a long list of records.
const AT_ONCE: u32 = 16;
const TRY_AGAIN: Duration = Duration::from_secs(10 * 60);

pub struct Recaller {
    commands: Arc<Commands>,
    memory: Memory,
    hooks: Arc<Hooks>,
    /// The host starts the agents, and each agent has this.
    shared: OnceLock<Weak<Shared>>,
    /// Whether the local model is there and each record had its vector once.
    knows_meanings: AtomicBool,
    changed: Notify,
}

#[derive(Deserialize)]
struct Judged {
    /// The numbers of the records, the best first.
    records: Vec<i64>,
}

#[derive(Deserialize)]
struct Meanings {
    vectors: Vec<Vec<f32>>,
}

impl Debug for Recaller {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        formatter.write_str("Recaller")
    }
}

impl Recall for Recaller {
    fn is_on(&self) -> bool {
        self.model().is_some()
    }

    fn recall(&self, asked: Asked) -> BoxFuture<'_, Option<Recalled>> {
        async move {
            let found = timeout(LIMIT, self.find(asked)).await;
            let found = found.unwrap_or_else(|_| bail_late());
            match found {
                Ok(records) if records.is_empty() => None,
                Ok(records) => {
                    let named =
                        records.iter().map(|record| json!({ "number": record.number, "name": record.content.name }));
                    let entry = json!({ "records": named.collect::<Vec<_>>() });
                    Some(Recalled { text: Some(tell(&records)), entry })
                }
                Err(error) => Some(Recalled { text: None, entry: json!({ "failed": format!("{error:#}") }) }),
            }
        }
        .boxed()
    }

    fn note(&self, chat: Chat, entry: Value) -> BoxFuture<'_, ()> {
        async move {
            let Some(shared) = self.shared() else { return };
            let kept = waiting(move || {
                shared.host().keep_entry(Conversation { agent: &chat.agent, session: &chat.session }, ENTRY, &entry)
            });
            if let Err(error) = kept.await {
                println!("A chat does not show the records that its agent got: {error:#}");
            }
        }
        .boxed()
    }
}

fn bail_late() -> Result<Vec<Record>> {
    bail!("the search took longer than {} s", LIMIT.as_secs())
}

/// The records as `circus memory search` prints them.
fn tell(records: &[Record]) -> String {
    let line = |record: &Record| {
        let content = &record.content;
        format!("m{} {} ({}): {}\n", record.number, content.name, content.date, content.summary)
    };
    records.iter().map(line).collect()
}

fn start_of(text: &str, limit: usize) -> &str {
    text.char_indices().nth(limit).map_or(text, |(end, _)| &text[..end])
}

fn end_of(text: &str, limit: usize) -> &str {
    text.char_indices().rev().nth(limit - 1).map_or(text, |(start, _)| &text[start..])
}

impl Recaller {
    pub fn new(commands: Arc<Commands>, memory: Memory, hooks: Arc<Hooks>) -> Self {
        Self {
            commands,
            memory,
            hooks,
            shared: OnceLock::new(),
            knows_meanings: AtomicBool::new(false),
            changed: Notify::new(),
        }
    }

    pub(super) fn serve(&self, shared: &Arc<Shared>) {
        // The router is made once.
        let _ = self.shared.set(Arc::downgrade(shared));
        self.changed.notify_one();
    }

    /// A record changed.
    pub(super) fn look(&self) {
        self.changed.notify_one();
    }

    fn shared(&self) -> Option<Arc<Shared>> {
        self.shared.get()?.upgrade()
    }

    /// The chosen model, unless the user turned the memory off.
    fn model(&self) -> Option<String> {
        let settings = self.shared()?.settings().get();
        settings.memory_model.filter(|_| !settings.extensions_off.iter().any(|name| name == EXTENSION))
    }

    async fn is_on_for(&self, chat: Option<Chat>) -> Result<bool> {
        let shared = self.shared().context("the host ends")?;
        let is_general = shared.settings().get().memory_recall;
        let is_on = waiting(move || shared.recalls(chat.as_ref())).await?;
        if is_on && !is_general {
            // The user turned it on for this chat alone, and the list does not tell when.
            self.look();
        }
        Ok(is_on)
    }

    /// Starts the models before the message comes, because they need some seconds after a rest. A failure comes with the
    /// message.
    pub(super) async fn wake(self: Arc<Self>, chat: Option<Chat>) {
        let Some(model) = self.model() else { return };
        if self.is_on_for(chat).await.unwrap_or(false) {
            let asked = json!({ "model": model, "isLocal": self.knows_meanings.load(Relaxed) });
            // The next message has the same failure, and the chat shows it there.
            let _ = self.commands.ask("memory/wake", &asked).await;
        }
    }

    async fn find(&self, Asked { chat, message, reply }: Asked) -> Result<Vec<Record>> {
        let shared = self.shared().context("the host ends")?;
        let model = self.model().context("no decision model is chosen")?;
        if !self.is_on_for(Some(chat.clone())).await? {
            return Ok(Vec::new());
        }
        let message = start_of(&message, MAX_MESSAGE_CHARS).to_owned();
        let meaning = self.meaning_of(&message).await?;
        let words = message.clone();
        let candidates = waiting(move || shared.candidates(&chat, &words, meaning.as_ref(), CANDIDATES)).await?;
        if candidates.is_empty() {
            return Ok(candidates);
        }

        let records: Vec<_> = candidates
            .iter()
            .map(|Record { number, content, .. }| json!({ "id": number, "summary": content.summary }))
            .collect();
        let question = json!({
            "model": model, "message": message, "reply": end_of(&reply, MAX_REPLY_CHARS), "records": records,
        });
        let Judged { records } = serde_json::from_value(self.commands.ask("memory/judge", &question).await?)?;
        let find = |number| candidates.iter().find(|record| record.number == number).cloned();
        Ok(records.into_iter().filter_map(find).collect())
    }

    /// Until the local model is there, the words alone find the candidates. After that its failure fails the search, because
    /// the user must see that the agent got less.
    async fn meaning_of(&self, message: &str) -> Result<Option<Meaning>> {
        if !self.knows_meanings.load(Relaxed) {
            return Ok(None);
        }
        let mut meanings = self.meanings(&json!({ "texts": [message], "isMessage": true })).await?;
        Ok(meanings.pop())
    }

    async fn meanings(&self, asked: &Value) -> Result<Vec<Meaning>> {
        let Meanings { vectors } = serde_json::from_value(self.commands.ask("memory/meanings", asked).await?)?;
        Ok(vectors.iter().map(|vector| Meaning::new(vector)).collect())
    }

    /// Gives each record its vector, while the user has a decision model. The first time, this brings the local model to
    /// the machine.
    pub async fn keep_meanings(self: Arc<Self>, mut settings: watch::Receiver<Settings>) {
        loop {
            let added = self.add_meanings().await;
            if let Err(error) = &added {
                println!("The memory does not know the meaning of new records: {error:#}");
            }
            tokio::select! {
                () = self.changed.notified() => {}
                // The user can choose a model or turn the memory on again.
                Ok(()) = settings.changed() => {}
                () = sleep(TRY_AGAIN), if added.is_err() => {}
            }
        }
    }

    async fn needs_meanings(&self) -> Result<bool> {
        let Some(shared) = self.shared().filter(|_| self.model().is_some()) else { return Ok(false) };
        waiting(move || shared.recalls_anywhere()).await
    }

    async fn add_meanings(&self) -> Result<()> {
        if !self.needs_meanings().await? {
            let hooks = self.hooks.clone();
            waiting(move || hooks.codex.remove()).await?;
            return Ok(());
        }
        let memory = self.memory.clone();
        if !waiting(move || memory.has_records()).await? {
            return Ok(());
        }
        self.commands.ask("memory/prepare", &json!({})).await?;
        // The user can turn it off meanwhile.
        while self.needs_meanings().await? {
            let memory = self.memory.clone();
            let records = waiting(move || memory.without_meaning(AT_ONCE)).await?;
            if records.is_empty() {
                self.knows_meanings.store(true, Relaxed);
                return Ok(());
            }
            let text = |Record { content, .. }: &Record| format!("{}. {}", content.name, content.summary);
            let texts: Vec<_> = records.iter().map(text).collect();
            let meanings = self.meanings(&json!({ "texts": texts, "isMessage": false })).await?;
            ensure!(meanings.len() == records.len(), "the local model gave {} vectors", meanings.len());
            let (memory, known) = (self.memory.clone(), records.into_iter().zip(meanings).collect::<Vec<_>>());
            waiting(move || memory.keep_meanings(&known)).await?;
        }
        Ok(())
    }

    /// The decision models of this machine, the chosen one, and how far the local model is.
    pub(super) async fn tell(&self) -> Result<Value> {
        let mut told = self.commands.ask("memory/models", &json!({})).await?;
        told["chosen"] = json!(self.model());
        Ok(told)
    }

    /// Only a model that answers can be chosen. Without a model, no agent gets records by itself.
    pub(super) async fn choose(&self, model: Option<String>) -> Result<()> {
        if let Some(model) = &model {
            self.commands.ask("memory/try", &json!({ "model": model })).await?;
        }
        let shared = self.shared().context("the host ends")?;
        let settings = shared.settings();
        settings.set(Settings { memory_model: model, ..settings.get() })
    }

    pub(super) async fn set_key(&self, service: &str, key: Option<&str>) -> Result<()> {
        self.commands.ask("memory/key", &json!({ "service": service, "key": key })).await?;
        Ok(())
    }
}
