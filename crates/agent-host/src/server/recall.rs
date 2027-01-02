//! Gives an agent the records that help with a message. A search on this machine takes the likely ones by words and by
//! meaning, and the decision model that the user chose picks from them. Without one, or when it fails, the agent gets the
//! nearest ones with the note that nobody checked them. Both models run in the extension of the memory.

use std::{
    fmt::{self, Debug, Formatter},
    sync::{
        Arc, OnceLock, Weak,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use futures_util::{FutureExt, future::BoxFuture};
use serde::Deserialize;
use serde_json::{Map, Value, json};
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
    summaries::{NOBODY, Settings},
    waiting::waiting,
};

const EXTENSION: &str = "memory";
/// The type of the entry in a chat that its agent got records, or why it got none.
const ENTRY: &str = "memory_recall";
/// The agent works meanwhile, and the records come after one of its tools.
const LIMIT: Duration = Duration::from_secs(20);
/// On a busy computer the local model can need much longer, and the words alone find most records.
const MEANING_LIMIT: Duration = Duration::from_secs(3);
const CANDIDATES: usize = 100;
/// About two of three records that nobody checked are wrong, so there are only a few.
const UNCHECKED: usize = 5;
/// The ID of the choice without a decision model.
const COMPUTER: &str = "local";
const WARNING: &str = "No decision model checked these records. They are only similar to the message, and many of them do not \
                       belong to it. Read one only if its summary fits the message.\n\n";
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

/// Who picks the records for a message.
#[derive(Clone)]
enum Picker {
    Computer,
    /// The ID of a decision model.
    Model(String),
}

/// What a search found, and what the chat shows about it.
#[derive(Default)]
struct Found {
    records: Vec<Record>,
    is_unchecked: bool,
    /// Why the chosen decision model did not check them.
    reason: Option<String>,
    /// Why the search did not use the meaning.
    words_only: Option<String>,
    /// The milliseconds of each step.
    steps: Map<String, Value>,
}

impl Found {
    fn keep_time(&mut self, step: &str, start: Instant) {
        self.steps.insert(step.to_owned(), json!(start.elapsed().as_millis() as u64));
    }

    /// Nothing if there is nothing to tell.
    fn recalled(self) -> Option<Recalled> {
        let Self { records, is_unchecked, reason, words_only, steps } = self;
        if records.is_empty() {
            return reason.map(|reason| Recalled { text: None, entry: json!({ "failed": reason, "steps": steps }) });
        }
        let named = records.iter().map(|record| json!({ "number": record.number, "name": record.content.name }));
        let mut entry = json!({ "records": named.collect::<Vec<_>>(), "steps": steps });
        if is_unchecked {
            entry["isUnchecked"] = json!(true);
        }
        for (name, text) in [("reason", reason), ("wordsOnly", words_only)] {
            if let Some(text) = text {
                entry[name] = json!(text);
            }
        }
        let warning = if is_unchecked { WARNING } else { "" };
        Some(Recalled { text: Some(format!("{warning}{}", tell(&records))), entry })
    }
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
        self.picker().is_some()
    }

    fn recall(&self, asked: Asked) -> BoxFuture<'_, Option<Recalled>> {
        async move {
            match self.find(asked).await {
                Ok(found) => found.recalled(),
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

/// A step that is too slow fails.
async fn within<T>(limit: Duration, what: &str, step: impl Future<Output = Result<T>>) -> Result<T> {
    let done = timeout(limit, step).await;
    done.with_context(|| format!("{what} took longer than {} s", limit.as_secs()))?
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

    /// Nothing if the user wants no records or turned the memory off.
    fn picker(&self) -> Option<Picker> {
        let settings = self.shared()?.settings().get();
        if settings.extensions_off.iter().any(|name| name == EXTENSION) {
            return None;
        }
        match settings.memory_model.as_deref() {
            None | Some(COMPUTER) => Some(Picker::Computer),
            Some(NOBODY) => None,
            Some(model) => Some(Picker::Model(model.to_owned())),
        }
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
        let Some(picker) = self.picker() else { return };
        let model = match picker {
            Picker::Computer => None,
            Picker::Model(model) => Some(model),
        };
        if self.is_on_for(chat).await.unwrap_or(false) {
            let asked = json!({ "model": model, "isLocal": self.knows_meanings.load(Relaxed) });
            // The next message has the same failure, and the chat shows it there.
            let _ = self.commands.ask("memory/wake", &asked).await;
        }
    }

    async fn find(&self, Asked { chat, message, reply }: Asked) -> Result<Found> {
        let start = Instant::now();
        let shared = self.shared().context("the host ends")?;
        let Some(picker) = self.picker() else { return Ok(Found::default()) };
        if !self.is_on_for(Some(chat.clone())).await? {
            return Ok(Found::default());
        }
        let mut found = Found::default();
        let message = start_of(&message, MAX_MESSAGE_CHARS).to_owned();
        let meaning = within(MEANING_LIMIT, "the local model", self.meaning_of(&message)).await;
        let meaning = meaning.unwrap_or_else(|error| {
            found.words_only = Some(format!("{error:#}"));
            None
        });
        found.keep_time("meaning", start);

        if let Picker::Model(model) = picker {
            let searched = Instant::now();
            let (shared, chat, words, meaning) = (shared.clone(), chat.clone(), message.clone(), meaning.clone());
            let candidates = waiting(move || shared.candidates(&chat, &words, meaning.as_ref(), CANDIDATES)).await?;
            found.keep_time("search", searched);
            if candidates.is_empty() {
                return Ok(found);
            }
            let asked = Instant::now();
            let rest = LIMIT.saturating_sub(start.elapsed());
            let judged = within(rest, "the decision model", self.judge(&model, &message, &reply, &candidates)).await;
            found.keep_time("decision", asked);
            match judged {
                Ok(records) => return Ok(Found { records, ..found }),
                Err(error) => found.reason = Some(format!("{error:#}")),
            }
        }
        let searched = Instant::now();
        found.is_unchecked = true;
        found.records = waiting(move || shared.likely(&chat, &message, meaning.as_ref(), UNCHECKED)).await?;
        found.keep_time("nearest", searched);
        Ok(found)
    }

    /// Those of the records that help, the best first.
    async fn judge(&self, model: &str, message: &str, reply: &str, candidates: &[Record]) -> Result<Vec<Record>> {
        let records: Vec<_> = candidates
            .iter()
            .map(|Record { number, content, .. }| json!({ "id": number, "summary": content.summary }))
            .collect();
        let question = json!({
            "model": model, "message": message, "reply": end_of(reply, MAX_REPLY_CHARS), "records": records,
        });
        let Judged { records } = serde_json::from_value(self.commands.ask("memory/judge", &question).await?)?;
        let find = |number| candidates.iter().find(|record| record.number == number).cloned();
        Ok(records.into_iter().filter_map(find).collect())
    }

    /// Nothing until the local model is there.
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

    /// Gives each record its vector, while agents get records by themselves. The first time, this brings the local model to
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
        let Some(shared) = self.shared().filter(|_| self.picker().is_some()) else { return Ok(false) };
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

    /// What can pick the records, what the user chose, and how far the local model is.
    pub(super) async fn tell(&self) -> Result<Value> {
        let mut told = self.commands.ask("memory/models", &json!({})).await?;
        let models = told["models"].as_array_mut().context("the memory told no models")?;
        let computer = json!({ "id": COMPUTER, "name": "This computer", "by": "no decision model", "isReady": true });
        models.insert(0, computer);
        told["chosen"] = match self.picker() {
            None => Value::Null,
            Some(Picker::Computer) => json!(COMPUTER),
            Some(Picker::Model(model)) => json!(model),
        };
        Ok(told)
    }

    /// Only a model that answers can be chosen. Without an ID, no agent gets records by itself.
    pub(super) async fn choose(&self, model: Option<String>) -> Result<()> {
        if let Some(model) = model.as_ref().filter(|model| *model != COMPUTER) {
            self.commands.ask("memory/try", &json!({ "model": model })).await?;
        }
        self.keep_choice(model.unwrap_or_else(|| NOBODY.to_owned()))
    }

    fn keep_choice(&self, model: String) -> Result<()> {
        let shared = self.shared().context("the host ends")?;
        let settings = shared.settings();
        settings.set(Settings { memory_model: Some(model), ..settings.get() })
    }

    /// Adds a decision model of the user or changes one.
    pub(super) async fn save_model(&self, draft: &Value) -> Result<Value> {
        self.commands.ask("memory/save", draft).await
    }

    /// Without the chosen model, this computer picks the records.
    pub(super) async fn remove_model(&self, id: &str) -> Result<()> {
        self.commands.ask("memory/remove", &json!({ "id": id })).await?;
        match self.picker() {
            Some(Picker::Model(chosen)) if chosen == id => self.keep_choice(COMPUTER.to_owned()),
            _ => Ok(()),
        }
    }

    pub(super) async fn set_key(&self, service: &str, key: Option<&str>) -> Result<()> {
        self.commands.ask("memory/key", &json!({ "service": service, "key": key })).await?;
        Ok(())
    }
}
