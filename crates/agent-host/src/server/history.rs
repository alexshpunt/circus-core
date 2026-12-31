//! The history of all chats, for the agents: `hc history` asks here. An agent gets only what [`View::lets_read`] opens to
//! it. The search of the user has no such limit and uses `/search`.

use std::{
    cmp::Reverse,
    collections::HashMap,
    sync::{Arc, atomic::AtomicBool},
};

use anyhow::Result;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post},
};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use similar::TextDiff;

use super::{Cancel, Failure, Host};
use crate::{
    clowns::Clowns,
    context::{Change, Kind, Prompt},
    history::{ClosedChat, Conversation, Hit, Place, PromptVersion, Search, Step, Writer},
    list::{Access, Caller, Chat, LEFT_OUT, List, Reads, View},
    waiting::waiting,
};

const LIMIT: usize = 10;
const MAX_LIMIT: usize = 100;
/// How many steps stand before and after the wanted one.
const AROUND: usize = 3;
const MAX_AROUND: usize = 30;
/// About two thousand tokens.
const PART_CHARS: usize = 8000;
/// The steps around it only show what happened.
const SHORT_CHARS: usize = 300;
const NAME_CHARS: usize = 60;

/// Stands for a pipe in the ID of a step, because a shell would start another command there.
const TOLD_PIPE: &str = "%7C";

pub struct Shared {
    pub(super) host: Arc<Host>,
    pub(super) list: Arc<List>,
    pub(super) clowns: Arc<Clowns>,
}

pub fn router(host: Arc<Host>, list: Arc<List>, clowns: Arc<Clowns>) -> Router {
    Router::new()
        .route("/history/search", post(search))
        .route("/history/show", post(show))
        .route("/history/prompt", post(show_prompt))
        .route("/agents/{id}/prompts", get(list_prompts))
        .route("/agents/{id}/prompts/changes", get(tell_changes))
        .with_state(Arc::new(Shared { host, list, clowns }))
}

#[derive(Deserialize)]
struct Wanted {
    /// The terminal of the agent that asks.
    terminal: Option<String>,
    words: Vec<String>,
    /// A part of its name.
    project: Option<String>,
    agent: Option<String>,
    /// A part of its name, or its ID.
    chat: Option<String>,
    /// Only the chat of the agent that asks.
    #[serde(default)]
    own: bool,
    since: Option<Timestamp>,
    until: Option<Timestamp>,
    /// Only messages, without steps.
    #[serde(default)]
    messages: bool,
    #[serde(default)]
    failed: bool,
    limit: Option<usize>,
}

#[derive(Serialize)]
struct Answer {
    /// The newest one is the first.
    hits: Vec<Told>,
    /// Of all hits, also of those that are not here.
    count: usize,
    chats: usize,
    /// Why there can be more that this agent does not see.
    notes: Vec<String>,
}

#[derive(Serialize)]
struct Told {
    chat: ToldChat,
    /// Its ID names the chat too, for `hc history show` and for a link in an answer.
    #[serde(flatten)]
    hit: Hit,
}

#[derive(Clone, Serialize)]
pub(super) struct ToldChat {
    agent: String,
    session: String,
    name: String,
    project: Option<String>,
    /// `closed` or `deleted`, for a chat that is not in the list any more.
    gone: Option<&'static str>,
}

/// What one agent can read now.
pub(super) struct Reader {
    pub(super) caller: Caller,
    pub(super) view: View,
    pub(super) reads: Reads,
    closed: HashMap<Chat, Option<String>>,
}

async fn search(State(shared): State<Arc<Shared>>, Json(wanted): Json<Wanted>) -> Result<Json<Answer>, Failure> {
    let cancel = Cancel(Arc::default());
    let is_cancelled = cancel.0.clone();
    waiting(move || shared.search(&wanted, &is_cancelled)).await.map(Json)
}

#[derive(Deserialize)]
struct WantedStep {
    terminal: Option<String>,
    id: String,
    /// How many steps to show before and after it.
    around: Option<usize>,
    /// Which part of a long step. The first one is 1.
    part: Option<usize>,
}

async fn show(State(shared): State<Arc<Shared>>, Json(wanted): Json<WantedStep>) -> Result<Json<Value>, Failure> {
    waiting(move || shared.show(&wanted)).await.map(Json)
}

#[derive(Deserialize)]
struct WantedPrompt {
    terminal: Option<String>,
    /// `AGENT/CHAT`. Without it, the chat of the agent that asks.
    chat: Option<String>,
    at: Option<Moment>,
    /// Shows what changed since the version of this moment.
    since: Option<Moment>,
    /// The name of one part, to read its text.
    part: Option<String>,
    /// Which page of a long text. The first one is 1.
    page: Option<usize>,
}

/// Names the version that the session had then.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Moment {
    Start,
    Time(Timestamp),
    /// The ID of a step, as `hc history search` prints it.
    Step(String),
}

async fn show_prompt(
    State(shared): State<Arc<Shared>>,
    Json(wanted): Json<WantedPrompt>,
) -> Result<Json<Value>, Failure> {
    waiting(move || shared.show_prompt(&wanted)).await.map(Json)
}

#[derive(Deserialize)]
struct OfSession {
    session: String,
}

/// The versions for the window of the user: when each began, and what changed in it.
async fn list_prompts(
    State(shared): State<Arc<Shared>>,
    Path(agent): Path<String>,
    Query(OfSession { session }): Query<OfSession>,
) -> Result<Json<Value>, Failure> {
    let versions = waiting(move || {
        let versions = shared.host.store.prompt_versions(Conversation { agent: &agent, session: &session })?;
        anyhow::Ok(brief_versions(&versions))
    });
    Ok(Json(json!({ "versions": versions.await? })))
}

#[derive(Deserialize)]
struct OfVersion {
    session: String,
    since: Timestamp,
}

/// The texts of the parts that changed in the version from this time.
async fn tell_changes(
    State(shared): State<Arc<Shared>>,
    Path(agent): Path<String>,
    Query(OfVersion { session, since }): Query<OfVersion>,
) -> Result<Json<Vec<Change>>, Failure> {
    let versions =
        waiting(move || shared.host.store.prompt_versions(Conversation { agent: &agent, session: &session })).await?;
    let place = versions.iter().position(|version| version.since == since).filter(|place| *place > 0);
    let place = place.ok_or_else(|| Failure::refused("The system prompt did not change at this time"))?;
    Ok(Json(versions[place].prompt.changes_since(&versions[place - 1].prompt)))
}

impl Shared {
    fn show_prompt(&self, wanted: &WantedPrompt) -> Result<Value, Failure> {
        self.host.save_all();
        let reader = self.reader(wanted.terminal.as_deref())?;
        let chat = match (&wanted.chat, reader.caller.chat()) {
            (Some(name), _) => {
                let (agent, session) = name
                    .split_once('/')
                    .ok_or_else(|| Failure::refused("Name the chat as AGENT/CHAT, as `hc history search` prints it"))?;
                Chat { agent: agent.to_owned(), session: session.to_owned() }
            }
            (None, Some(own)) => own.clone(),
            (None, None) => return Err(Failure::refused("You are not in a chat of Circus, so name the chat")),
        };
        let name = format!("{}/{}", chat.agent, chat.session);
        let of = Conversation { agent: &chat.agent, session: &chat.session };
        // A closed chat answers in the same way as one that is not there.
        let versions = if reader.can_read(&chat) { self.host.store.prompt_versions(of)? } else { Vec::new() };
        let Some(newest) = versions.last() else {
            let notes: String = reader.notes().iter().map(|note| format!(" {note}")).collect();
            return Err(Failure::refused(format!("There is no system prompt of {name} that you can read.{notes}")));
        };
        let version = wanted.at.as_ref().map_or(Ok(newest), |at| self.version_at(of, &versions, at))?;
        let mut answer = json!({
            "chat": self.tell_chat(&reader, &chat)?,
            "versions": brief_versions(&versions),
            "since": version.since,
            "missing": version.prompt.missing_names(),
        });
        let texts: Vec<(Kind, String, String)> = match &wanted.since {
            Some(since) => {
                let older = self.version_at(of, &versions, since)?;
                answer["compared_with"] = json!(older.since);
                let changes = version.prompt.changes_since(&older.prompt).into_iter();
                changes.map(|change| (change.kind, change.name.clone(), diff_of(&change))).collect()
            }
            None => parts_of(&version.prompt),
        };
        match &wanted.part {
            None => {
                let parts = texts.iter().map(
                    |(kind, name, text)| json!({ "kind": kind, "name": name, "characters": text.chars().count() }),
                );
                answer["parts"] = parts.collect();
            }
            Some(part) => {
                let found: Vec<_> = texts.iter().filter(|(_, name, _)| name == part).collect();
                let Some((_, name, _)) = found.first() else {
                    return Err(Failure::refused(format!(
                        "There is no part {part}. Leave out --part to see the names"
                    )));
                };
                // Some parts of Pi share a name.
                let whole = found.iter().map(|(_, _, text)| text.as_str()).collect::<Vec<_>>().join("\n\n");
                let (text, pages) = page_of(&whole, wanted.page)?;
                answer["part"] =
                    json!({ "name": name, "text": text, "page": wanted.page.unwrap_or(1), "pages": pages });
            }
        }
        Ok(answer)
    }

    fn version_at<'a>(
        &self,
        of: Conversation,
        versions: &'a [PromptVersion],
        moment: &Moment,
    ) -> Result<&'a PromptVersion, Failure> {
        let time = match moment {
            Moment::Start => return Ok(&versions[0]),
            Moment::Time(time) => *time,
            Moment::Step(name) => {
                let id = read_id(name);
                let id = id.strip_prefix(&format!("{}/{}/", of.agent, of.session));
                let found = id.map(|id| self.host.store.around(of, id, 0, 0)).transpose()?.flatten();
                let found = found.ok_or_else(|| Failure::refused(format!("This chat has no step {name}")))?;
                let time = found.step.time.as_str().and_then(|time| time.parse().ok());
                time.ok_or_else(|| Failure::refused("The agent told no time for this step. Name a time"))?
            }
        };
        versions.iter().rfind(|version| version.since <= time).ok_or_else(|| {
            Failure::refused(format!("The system prompt of this chat is known only since {}", versions[0].since))
        })
    }

    pub(super) fn reader(&self, terminal: Option<&str>) -> Result<Reader> {
        let keepers = self.host.keepers();
        let caller =
            keepers.map_or(Ok(Caller::Unknown), |keepers| Caller::in_terminal(keepers, &self.clowns, terminal))?;
        let helpers = keepers.map(|keepers| keepers.helpers()).transpose()?.unwrap_or_default();
        let closed = self.host.store.closed_chats()?;
        let titles = closed.iter().map(|ClosedChat { agent, session, about, .. }| {
            (Chat { agent: agent.clone(), session: session.clone() }, about.title.clone())
        });
        let titles = titles.collect();
        let view = self.list.view(helpers, closed)?.with_homes(self.clowns.homes()?);
        Ok(Reader { caller, view, reads: self.host.settings.get().agents_read, closed: titles })
    }

    fn search(&self, wanted: &Wanted, is_cancelled: &AtomicBool) -> Result<Answer, Failure> {
        if wanted.words.iter().all(|word| word.trim().is_empty()) {
            return Err(Failure::refused("A search needs a word"));
        }
        self.host.save_all();
        let reader = self.reader(wanted.terminal.as_deref())?;
        let limit = wanted.limit.unwrap_or(LIMIT).min(MAX_LIMIT);
        let all = self.host.store.conversations()?.into_iter().map(|(agent, session)| Chat { agent, session });
        let all: Vec<_> = all.collect();
        let notes = reader.notes_about(&all);
        let search = Search {
            words: wanted.words.clone(),
            messages: !wanted.failed,
            steps: !wanted.messages,
            sessions: self.places(&reader, all, wanted, &notes)?,
            limit,
            since: wanted.since,
            until: wanted.until,
            failed: wanted.failed,
            without_searches: true,
        };
        let found = self.host.store.search(&search, is_cancelled)?;
        let (count, chats) = (found.iter().map(|chat| chat.count).sum(), found.len());

        let mut hits: Vec<_> = found
            .into_iter()
            .flat_map(|found| {
                let chat = Chat { agent: found.agent, session: found.session };
                found.hits.into_iter().map(move |hit| (chat.clone(), hit))
            })
            .collect();
        // A step without a time stands behind the others.
        hits.sort_by_cached_key(|(_, hit)| Reverse(hit.time.as_str().and_then(|time| time.parse::<Timestamp>().ok())));
        hits.truncate(limit);

        let mut told = HashMap::new();
        let hits = hits.into_iter().map(|(chat, mut hit)| {
            if !told.contains_key(&chat) {
                told.insert(chat.clone(), self.tell_chat(&reader, &chat)?);
            }
            hit.id = told_id(&chat.agent, &chat.session, &hit.id);
            Ok(Told { chat: told[&chat].clone(), hit })
        });
        let hits = hits.collect::<Result<_>>()?;
        Ok(Answer { hits, count, chats, notes })
    }

    /// The conversations that the agent can read and that it asks for.
    fn places(
        &self,
        reader: &Reader,
        all: Vec<Chat>,
        wanted: &Wanted,
        notes: &[String],
    ) -> Result<Vec<Place>, Failure> {
        let own = reader.caller.chat();
        if wanted.own && own.is_none() {
            return Err(Failure::refused("You are not in a chat of Circus"));
        }
        let open = all.into_iter().filter(|chat| reader.can_read(chat));
        let has = |name: &str, part: &str| name.to_lowercase().contains(&part.to_lowercase());
        let is_wanted = |chat: &Chat| {
            (!wanted.own || own == Some(chat))
                && wanted.agent.as_ref().is_none_or(|agent| *agent == chat.agent)
                && wanted
                    .project
                    .as_ref()
                    .is_none_or(|part| reader.view.projects_of(chat).iter().any(|name| has(name, part)))
                && wanted.chat.as_ref().is_none_or(|part| {
                    *part == chat.session
                        || *part == format!("{}/{}", chat.agent, chat.session)
                        || reader.title_of(chat).is_some_and(|name| has(name, part))
                })
        };
        let places: Vec<_> = open.filter(is_wanted).collect();
        if places.is_empty() && (wanted.agent.is_some() || wanted.project.is_some() || wanted.chat.is_some()) {
            let notes: String = notes.iter().map(|note| format!(" {note}")).collect();
            return Err(Failure::refused(format!("No chat that you can read fits the filters.{notes}")));
        }
        Ok(places.into_iter().map(|Chat { agent, session }| Place { agent, session, before: None }).collect())
    }

    pub(super) fn tell_chat(&self, reader: &Reader, chat: &Chat) -> Result<ToldChat> {
        let name = match reader.title_of(chat) {
            Some(name) => name.to_owned(),
            None => {
                let of = Conversation { agent: &chat.agent, session: &chat.session };
                let words = self.host.store.first_request(of)?.unwrap_or_default();
                short(&words, NAME_CHARS)
            }
        };
        let gone = if reader.closed.contains_key(chat) {
            Some("closed")
        } else {
            // The helper of a chat in the list can have no row of its own while no window is open.
            (!reader.view.is_listed(chat) && reader.view.was_listed(chat)).then_some("deleted")
        };
        Ok(ToldChat {
            agent: chat.agent.clone(),
            session: chat.session.clone(),
            name,
            project: reader.view.project_of(chat).map(|(_, name)| name.to_owned()),
            gone,
        })
    }

    fn show(&self, wanted: &WantedStep) -> Result<Value, Failure> {
        let id = read_id(&wanted.id);
        let mut parts = id.splitn(3, '/');
        let (Some(agent), Some(session), Some(id)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(Failure::refused("The ID of a step is AGENT/CHAT/STEP, as `hc history search` prints it"));
        };
        self.host.save_all();
        let reader = self.reader(wanted.terminal.as_deref())?;
        let chat = Chat { agent: agent.to_owned(), session: session.to_owned() };
        let around = wanted.around.unwrap_or(AROUND).min(MAX_AROUND);
        // A closed chat answers in the same way as one that is not there.
        let found = if reader.can_read(&chat) {
            self.host.store.around(Conversation { agent, session }, id, around, around)?
        } else {
            None
        };
        let Some(found) = found else {
            let notes: String = reader.notes().iter().map(|note| format!(" {note}")).collect();
            return Err(Failure::refused(format!("There is no step {} that you can read.{notes}", wanted.id)));
        };

        let whole = whole_text(&found.step);
        let (text, count) = page_of(&whole, wanted.part)?;
        let part = wanted.part.unwrap_or(1);
        let tell = |step: &Step, text: String| {
            json!({
                "id": told_id(agent, session, &step.id),
                "from": step.from,
                "title": step.title,
                "failed": step.failed,
                "time": step.time,
                "text": text,
            })
        };
        let brief = |steps: &[Step]| -> Vec<Value> {
            steps.iter().map(|step| tell(step, short(&whole_text(step), SHORT_CHARS))).collect()
        };
        Ok(json!({
            "chat": self.tell_chat(&reader, &chat)?,
            "before": brief(&found.before),
            "step": tell(&found.step, text),
            "part": part,
            "parts": count,
            "after": brief(&found.after),
        }))
    }
}

impl Reader {
    pub(super) fn can_read(&self, chat: &Chat) -> bool {
        self.view.lets_read(&self.caller, chat, self.reads)
    }

    fn title_of(&self, chat: &Chat) -> Option<&str> {
        let name = self.view.name_of(chat).filter(|name| !name.is_empty());
        name.or_else(|| self.closed.get(chat)?.as_deref())
    }

    /// Also tells how many of these chats nobody can check. An older host forgot the project of a deleted chat.
    fn notes_about(&self, chats: &[Chat]) -> Vec<String> {
        let unknown = chats.iter().filter(|chat| self.view.chat(&self.caller, chat) == Access::Unknown).count();
        let unknown = (self.reads == Reads::All && unknown > 0)
            .then(|| format!("Chats left out because it is not known if their project is private: {unknown}."));
        self.notes().into_iter().map(str::to_owned).chain(unknown).collect()
    }

    fn notes(&self) -> Vec<&'static str> {
        let limit = match self.reads {
            _ if matches!(self.caller, Caller::Clown { .. }) => None,
            Reads::Own => Some("Your user lets agents read only their own chat."),
            Reads::Project => Some("Your user lets agents read only the chats of their own project."),
            Reads::All => None,
        };
        limit.into_iter().chain(self.view.has_closed_to(&self.caller).then_some(LEFT_OUT)).collect()
    }
}

/// Without the texts, because a whole prompt has about 100 KB. The first version has no changes.
fn brief_versions(versions: &[PromptVersion]) -> Vec<Value> {
    let olders = [None].into_iter().chain(versions.iter().map(Some));
    let brief = versions.iter().zip(olders).map(|(version, older)| {
        let changes = older.map(|older| version.prompt.changes_since(&older.prompt)).unwrap_or_default();
        let changed: Vec<_> =
            changes.iter().map(|change| json!({ "kind": change.kind, "name": change.name })).collect();
        json!({ "since": version.since, "changed": changed, "missing": version.prompt.missing_names() })
    });
    brief.collect()
}

fn parts_of(prompt: &Prompt) -> Vec<(Kind, String, String)> {
    prompt.parts.iter().map(|part| (part.kind, part.name.clone(), part.text.clone())).collect()
}

fn diff_of(change: &Change) -> String {
    let (before, after) = (change.before.as_deref().unwrap_or_default(), change.after.as_deref().unwrap_or_default());
    TextDiff::from_lines(before, after).unified_diff().context_radius(2).missing_newline_hint(false).to_string()
}

/// A page of a long text, and how many it has.
pub(super) fn page_of(whole: &str, page: Option<usize>) -> Result<(String, usize), Failure> {
    let count = whole.chars().count().div_ceil(PART_CHARS).max(1);
    let page = page.unwrap_or(1);
    if !(1..=count).contains(&page) {
        return Err(Failure::refused(format!("The text has only the parts 1 to {count}")));
    }
    Ok((whole.chars().skip((page - 1) * PART_CHARS).take(PART_CHARS).collect(), count))
}

/// What the agent gave to the tool, and what came back.
fn whole_text(step: &Step) -> String {
    if step.from != Writer::Step || step.title.is_none() {
        return step.text.clone();
    }
    let input = match &step.input {
        Value::Object(fields) => {
            let lines = fields.iter().map(|(name, value)| match value.as_str() {
                Some(text) => format!("{name}: {text}"),
                None => format!("{name}: {value}"),
            });
            lines.collect::<Vec<_>>().join("\n")
        }
        Value::Null => String::new(),
        other => other.to_string(),
    };
    [input, step.text.clone()].into_iter().filter(|text| !text.trim().is_empty()).collect::<Vec<_>>().join("\n\n")
}

/// The ID of a step as an agent writes it into a command. The steps of Codex and Pi can have a pipe in their IDs.
fn told_id(agent: &str, session: &str, step: &str) -> String {
    format!("{agent}/{session}/{step}").replace('|', TOLD_PIPE)
}

/// Reads what [`told_id`] wrote. An agent can also take the link out of an answer.
fn read_id(told: &str) -> String {
    told.trim_start_matches("#step-").replace(TOLD_PIPE, "|")
}

/// The start of the text in one line.
fn short(text: &str, limit: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}
