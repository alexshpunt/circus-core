//! What the agents know, for `hc memory` and for the windows. The memory itself is in [crate::memory]. Here is who can read
//! and write what.

use std::{collections::HashMap, sync::Arc};

use anyhow::{Context, Result};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Query, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    Failure, Host, MAX_MESSAGE_BYTES,
    history::{self, Reader, page_of},
    recall::Recaller,
};
use crate::{
    clowns::{Clowns, Named},
    history::Conversation,
    later,
    list::{Access, Caller, Chat, Home, LEFT_OUT, List},
    memory::{
        Catalog, Correction, Counts, Draft, Import, Links, Meaning, Memory, PERSONAL_CLOSED, Place, Record, Refused,
        Rights, Step, Target,
    },
    summaries::SettingsFile,
    waiting::waiting,
    work::Stale,
};

/// The type of the entry in a chat that its agent changed the memory. It has no text of the record.
const ENTRY: &str = "memory";
const HITS: usize = 10;
const MAX_HITS: usize = 100;
const STEPS: u32 = 100;
const MAX_STEPS: u32 = 1000;
const PERSONAL: &str = "personal";
/// How a clown sees its own part of the memory.
const OWN: &str = "own";
const NO_OWN_CATALOG: &str = "You have no catalog of your own yet. `hc memory add` makes one from the name in --catalog and \
     the description in --about.";

pub(super) struct Shared {
    chats: history::Shared,
    memory: Memory,
    recaller: Arc<Recaller>,
}

pub fn router(
    host: Arc<Host>,
    list: Arc<List>,
    clowns: Arc<Clowns>,
    memory: Memory,
    recaller: Arc<Recaller>,
) -> Router {
    let shared = Arc::new(Shared { chats: history::Shared { host, list, clowns }, memory, recaller });
    shared.recaller.serve(&shared);
    Router::new()
        .route("/memory", get(tell_all))
        .route("/memory/steps", get(tell_steps))
        .route("/memory/list", post(list_records))
        .route("/memory/search", post(search))
        .route("/memory/show", post(show))
        .route("/memory/add", post(add))
        .route("/memory/correct", post(correct))
        .route("/memory/delete", post(delete))
        .route("/memory/undo", post(undo))
        .route("/memory/catalog", post(change_catalog))
        .route("/memory/import", post(import))
        .route("/memory/export", post(export))
        .route("/memory/models", get(tell_models))
        .route("/memory/model", post(choose_model))
        .route("/memory/key", post(set_key))
        .route("/memory/wake", post(wake))
        .route(later::ROUTE, post(tell_later_records))
        .layer(DefaultBodyLimit::max(MAX_MESSAGE_BYTES))
        .with_state(shared)
}

#[derive(Deserialize)]
struct Later {
    agent: String,
    session: String,
}

/// The hook of an agent asks this after each tool, so it must not wait for anything.
async fn tell_later_records(State(shared): State<Arc<Shared>>, Json(asked): Json<Later>) -> Json<Value> {
    Json(json!({ "text": shared.host().later_records(&asked.agent, &asked.session) }))
}

/// Who asks.
#[derive(Deserialize)]
struct By {
    /// The terminal of the agent.
    terminal: Option<String>,
    /// A window asks for its user.
    #[serde(default)]
    user: bool,
}

/// Which part of the memory. Without a choice, it is the project of the agent.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Part {
    Personal,
    /// The own project of the agent. A clown without a project has a part of its own.
    Own,
    /// A project by its name.
    Project(String),
}

/// Everything for the window of the user.
#[derive(Serialize)]
struct All {
    catalogs: Vec<Placed<Catalog>>,
    records: Vec<Placed<Record>>,
}

#[derive(Serialize)]
struct Placed<T> {
    #[serde(flatten)]
    place: ToldPlace,
    #[serde(flatten)]
    of: T,
}

/// The personal part has neither of them.
#[derive(Serialize)]
struct ToldPlace {
    /// Its row in the list.
    project: Option<String>,
    clown: Option<Named>,
}

#[derive(Serialize)]
struct ToldStep {
    #[serde(flatten)]
    step: Step,
    /// Where the record is after this change.
    place: CatalogPlace,
}

#[derive(Serialize)]
struct CatalogPlace {
    #[serde(flatten)]
    place: ToldPlace,
    /// Its name.
    catalog: String,
}

async fn tell_all(State(shared): State<Arc<Shared>>) -> Result<Json<All>, Failure> {
    let all = waiting(move || {
        let clowns = shared.chats.clowns.names()?;
        let catalogs = shared.memory.catalogs()?.into_iter();
        let catalogs = catalogs.map(|(catalog, _)| Placed { place: tell_place(&catalog.place, &clowns), of: catalog });
        let records = shared.memory.records()?.into_iter();
        let records = records.map(|record| Placed { place: tell_place(&record.place, &clowns), of: record });
        anyhow::Ok(All { catalogs: catalogs.collect(), records: records.collect() })
    });
    Ok(Json(all.await?))
}

#[derive(Deserialize)]
struct WantedSteps {
    /// Only the changes of this record.
    number: Option<i64>,
    limit: Option<u32>,
}

/// The newest changes, for the window of the user.
async fn tell_steps(
    State(shared): State<Arc<Shared>>,
    Query(WantedSteps { number, limit }): Query<WantedSteps>,
) -> Result<Json<Vec<ToldStep>>, Failure> {
    let limit = limit.unwrap_or(STEPS).min(MAX_STEPS);
    let steps = waiting(move || {
        let clowns = shared.chats.clowns.names()?;
        let steps = shared.memory.steps(number, limit)?.into_iter().map(|step| {
            let Catalog { place, name, .. } = shared.memory.catalog(&step.now.catalog)?;
            Ok(ToldStep { step, place: CatalogPlace { place: tell_place(&place, &clowns), catalog: name } })
        });
        steps.collect::<Result<_>>()
    });
    Ok(Json(steps.await?))
}

#[derive(Deserialize)]
struct WantedList {
    #[serde(flatten)]
    by: By,
    part: Option<Part>,
    /// With it, the answer has the records of the catalogs with this name.
    catalog: Option<String>,
}

async fn list_records(
    State(shared): State<Arc<Shared>>,
    Json(wanted): Json<WantedList>,
) -> Result<Json<Value>, Failure> {
    waiting(move || shared.list_records(&wanted)).await.map(Json)
}

#[derive(Deserialize)]
struct WantedSearch {
    #[serde(flatten)]
    by: By,
    words: Vec<String>,
    part: Option<Part>,
    limit: Option<usize>,
}

async fn search(State(shared): State<Arc<Shared>>, Json(wanted): Json<WantedSearch>) -> Result<Json<Value>, Failure> {
    waiting(move || shared.search(&wanted)).await.map(Json)
}

#[derive(Deserialize)]
struct WantedRecord {
    #[serde(flatten)]
    by: By,
    number: i64,
    /// An older version of it.
    version: Option<i64>,
    page: Option<usize>,
    #[serde(default)]
    history: bool,
}

async fn show(State(shared): State<Arc<Shared>>, Json(wanted): Json<WantedRecord>) -> Result<Json<Value>, Failure> {
    waiting(move || shared.show(&wanted)).await.map(Json)
}

#[derive(Deserialize)]
struct WantedAdd {
    #[serde(flatten)]
    by: By,
    part: Option<Part>,
    #[serde(flatten)]
    draft: Draft,
}

async fn add(State(shared): State<Arc<Shared>>, Json(wanted): Json<WantedAdd>) -> Result<Json<Value>, Failure> {
    let WantedAdd { by, part, draft } = wanted;
    let change = move |shared: &Shared, reader: &Reader, by: Option<&Chat>| {
        let place = shared.place(reader, part.as_ref())?;
        Ok(shared.memory.add(by, &shared.rights(reader).as_ref(), &place, draft)?)
    };
    waiting(move || shared.write(&by, change)).await.map(Json)
}

#[derive(Deserialize)]
struct WantedCorrection {
    #[serde(flatten)]
    by: By,
    #[serde(flatten)]
    target: Target,
    /// Moves it there.
    part: Option<Part>,
    #[serde(flatten)]
    new: Correction,
}

async fn correct(
    State(shared): State<Arc<Shared>>,
    Json(wanted): Json<WantedCorrection>,
) -> Result<Json<Value>, Failure> {
    let WantedCorrection { by, target, part, new } = wanted;
    let change = move |shared: &Shared, reader: &Reader, by: Option<&Chat>| {
        let to = part.map(|part| shared.place(reader, Some(&part))).transpose()?;
        shared
            .memory
            .correct(by, &shared.rights(reader).as_ref(), target, to.as_ref(), new)
            .map_err(|error| failure(target, error))
    };
    waiting(move || shared.write(&by, change)).await.map(Json)
}

#[derive(Deserialize)]
struct WantedTarget {
    #[serde(flatten)]
    by: By,
    #[serde(flatten)]
    target: Target,
}

async fn delete(
    State(shared): State<Arc<Shared>>,
    Json(WantedTarget { by, target }): Json<WantedTarget>,
) -> Result<Json<Value>, Failure> {
    let change = move |shared: &Shared, reader: &Reader, by: Option<&Chat>| {
        shared.memory.delete(by, &shared.rights(reader).as_ref(), target).map_err(|error| failure(target, error))
    };
    waiting(move || shared.write(&by, change)).await.map(Json)
}

async fn undo(
    State(shared): State<Arc<Shared>>,
    Json(WantedTarget { by, target }): Json<WantedTarget>,
) -> Result<Json<Value>, Failure> {
    let change = move |shared: &Shared, reader: &Reader, by: Option<&Chat>| {
        shared.memory.undo(by, &shared.rights(reader).as_ref(), target).map_err(|error| failure(target, error))
    };
    waiting(move || shared.write(&by, change)).await.map(Json)
}

#[derive(Deserialize)]
struct WantedCatalog {
    #[serde(flatten)]
    by: By,
    part: Option<Part>,
    catalog: String,
    name: Option<String>,
    about: Option<String>,
}

async fn change_catalog(
    State(shared): State<Arc<Shared>>,
    Json(wanted): Json<WantedCatalog>,
) -> Result<Json<Value>, Failure> {
    waiting(move || {
        let reader = shared.reader(&wanted.by)?;
        let place = shared.place(&reader, wanted.part.as_ref())?;
        let (name, about) = (wanted.name.as_deref(), wanted.about.as_deref());
        let rights = shared.rights(&reader);
        let catalog = shared.memory.change_catalog(&rights.as_ref(), &place, &wanted.catalog, name, about)?;
        Ok(Json(json!({ "name": catalog.name, "description": catalog.description })))
    })
    .await
}

#[derive(Deserialize)]
struct WantedImport {
    #[serde(flatten)]
    by: By,
    part: Option<Part>,
    #[serde(flatten)]
    import: Import,
}

/// The chat gets no entry for it: hundreds of them would hide the talk.
async fn import(State(shared): State<Arc<Shared>>, Json(wanted): Json<WantedImport>) -> Result<Json<Counts>, Failure> {
    waiting(move || {
        let reader = shared.known_reader(&wanted.by)?;
        let place = shared.place(&reader, wanted.part.as_ref())?;
        let rights = shared.rights(&reader);
        let counts = shared.memory.import(reader.caller.chat(), &rights.as_ref(), &place, wanted.import)?;
        shared.recaller.look();
        Ok(Json(counts))
    })
    .await
}

#[derive(Deserialize)]
struct WantedExport {
    #[serde(flatten)]
    by: By,
    part: Option<Part>,
}

async fn export(State(shared): State<Arc<Shared>>, Json(wanted): Json<WantedExport>) -> Result<Json<Value>, Failure> {
    waiting(move || shared.export(&wanted)).await.map(Json)
}

/// The decision models that can choose the records for a message, for the settings and for `hc memory model`.
async fn tell_models(State(shared): State<Arc<Shared>>) -> Result<Json<Value>, Failure> {
    shared.recaller.tell().await.map(Json).map_err(refused)
}

#[derive(Deserialize)]
struct WantedModel {
    model: Option<String>,
}

async fn choose_model(
    State(shared): State<Arc<Shared>>,
    Json(WantedModel { model }): Json<WantedModel>,
) -> Result<StatusCode, Failure> {
    shared.recaller.choose(model).await.map_err(refused)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct NewKey {
    service: String,
    /// Without one, the service has no key any more.
    key: Option<String>,
}

async fn set_key(
    State(shared): State<Arc<Shared>>,
    Json(NewKey { service, key }): Json<NewKey>,
) -> Result<StatusCode, Failure> {
    shared.recaller.set_key(&service, key.as_deref()).await.map_err(refused)?;
    Ok(StatusCode::NO_CONTENT)
}

/// The user begins to write in this chat. A new chat has no session yet.
#[derive(Deserialize)]
struct Writing {
    chat: Option<Chat>,
}

/// Answers at once.
async fn wake(State(shared): State<Arc<Shared>>, Json(Writing { chat }): Json<Writing>) -> StatusCode {
    tokio::spawn(shared.recaller.clone().wake(chat));
    StatusCode::NO_CONTENT
}

/// The extension tells the reason in words for the user.
fn refused(error: anyhow::Error) -> Failure {
    Failure::refused(format!("{error:#}"))
}

/// Whether a search without a chosen part looks there. The rights tell the rest.
fn is_near(reader: &Reader, place: &Place) -> bool {
    match place {
        Place::Project(id) => reader.view.searches_memory(&reader.caller, id),
        Place::Personal | Place::Clown(_) => true,
    }
}

/// What a caller can use now, see [Rights].
struct Owned<'a> {
    reads: Box<dyn Fn(&Place) -> bool + 'a>,
    writes: Box<dyn Fn(&Place) -> bool + 'a>,
}

impl Owned<'_> {
    fn as_ref(&self) -> Rights<'_> {
        Rights { reads: &*self.reads, writes: &*self.writes }
    }
}

impl Shared {
    pub(super) fn host(&self) -> &Host {
        &self.chats.host
    }

    pub(super) fn settings(&self) -> &SettingsFile {
        &self.chats.host.settings
    }

    /// Whether the user wants records with the messages of this chat.
    pub(super) fn recalls(&self, chat: Option<&Chat>) -> Result<bool> {
        let own = match chat {
            Some(chat) => self.chats.reader(None)?.view.recalls(chat),
            None => None,
        };
        Ok(own.unwrap_or(self.settings().get().memory_recall))
    }

    pub(super) fn recalls_anywhere(&self) -> Result<bool> {
        Ok(self.settings().get().memory_recall || self.chats.reader(None)?.view.has_recall())
    }

    /// The records that can help this chat with a message, see [Memory::candidates].
    pub(super) fn candidates(
        &self,
        chat: &Chat,
        message: &str,
        meaning: Option<&Meaning>,
        limit: usize,
    ) -> Result<Vec<Record>> {
        let mut reader = self.chats.reader(None)?;
        reader.caller = Caller::in_chat(&self.chats.clowns, chat.clone())?;
        let rights = self.rights(&reader);
        self.memory.candidates(message, meaning, |place| (rights.reads)(place) && is_near(&reader, place), limit)
    }

    fn reader(&self, by: &By) -> Result<Reader> {
        let mut reader = self.chats.reader(by.terminal.as_deref())?;
        if by.user {
            reader.caller = Caller::User;
        }
        Ok(reader)
    }

    /// For a change: the memory keeps who made it.
    fn known_reader(&self, by: &By) -> Result<Reader, Failure> {
        let reader = self.reader(by)?;
        if reader.caller == Caller::Unknown {
            return Err(Failure::refused("You are not in a chat of Circus, so nothing is stored"));
        }
        Ok(reader)
    }

    fn rights<'a>(&self, reader: &'a Reader) -> Owned<'a> {
        let Reader { caller, view, reads, .. } = reader;
        let without_project = self.chats.host.settings.get().personal_memory_without_project;
        let has_personal = view.uses_personal_memory(caller, without_project);
        let own = match home_of(reader) {
            Home::Project(id) => Some(id),
            Home::Alone | Home::Unknown => None,
        };
        let has_clown = move |id: &str| match caller {
            Caller::User => true,
            Caller::Clown { id: own, .. } => own == id,
            Caller::Agent(_) | Caller::Unknown => false,
        };
        Owned {
            reads: Box::new(move |place| match place {
                Place::Personal => has_personal,
                Place::Project(id) => view.lets_read_memory(caller, id, *reads),
                Place::Clown(id) => has_clown(id),
            }),
            writes: Box::new(move |place| match place {
                Place::Personal => has_personal,
                Place::Project(id) => *caller == Caller::User || own == Some(id.as_str()),
                Place::Clown(id) => has_clown(id),
            }),
        }
    }

    /// Where a new record goes.
    fn place(&self, reader: &Reader, part: Option<&Part>) -> Result<Place, Failure> {
        let only_own = "You can write only to the memory of your own project";
        match (part, home_of(reader), &reader.caller) {
            (Some(Part::Project(_)), ..) => Err(Failure::refused(only_own)),
            (None | Some(Part::Own), Home::Project(id), _) => Ok(Place::Project(id.to_owned())),
            (Some(Part::Personal), _, Caller::Clown { personal_memory: false, .. }) => Err(Failure::refused(format!(
                "{PERSONAL_CLOSED} Without --personal it goes into a part of your own, which only you and your user read"
            ))),
            (Some(Part::Personal), ..) | (None, _, Caller::Clown { personal_memory: true, .. }) => Ok(Place::Personal),
            (_, _, Caller::Clown { id, .. }) => Ok(Place::Clown(id.clone())),
            (None, Home::Alone, _) => Ok(Place::Personal),
            (Some(Part::Own), Home::Alone, _) => Err(Failure::refused("Your chat is in no project")),
            _ => Err(Failure::refused("Circus does not know the project of your chat, so nothing is stored")),
        }
    }

    /// The places that the caller asks for and can read.
    fn is_wanted(&self, reader: &Reader, part: Option<&Part>, place: &Place) -> bool {
        match (part, place) {
            (None, _) | (Some(Part::Personal), Place::Personal) => true,
            (Some(Part::Own), _) => self.place(reader, part).is_ok_and(|own| own == *place),
            (Some(Part::Project(wanted)), Place::Project(id)) => {
                reader.view.name_of_project(id).is_some_and(|name| name.to_lowercase() == wanted.to_lowercase())
            }
            (Some(Part::Project(wanted)), Place::Clown(_)) => wanted == OWN,
            _ => false,
        }
    }

    fn write(
        &self,
        by: &By,
        change: impl FnOnce(&Self, &Reader, Option<&Chat>) -> Result<Record, Failure>,
    ) -> Result<Value, Failure> {
        let reader = self.known_reader(by)?;
        let chat = reader.caller.chat();
        let record = change(self, &reader, chat)?;
        self.recaller.look();
        if let Some(chat) = chat {
            self.note(chat, &record);
        }
        let mut told = self.tell(&reader, &record)?;
        told["version"] = json!(record.version);
        Ok(told)
    }

    /// The chat shows the change with an Undo. The record is stored already, so a failure here must not look like one.
    fn note(&self, chat: &Chat, record: &Record) {
        let of = Conversation { agent: &chat.agent, session: &chat.session };
        let data = json!({ "number": record.number, "version": record.version });
        if let Err(error) = self.chats.host.keep_entry(of, ENTRY, &data) {
            println!("{} does not show a change of the memory: {error:#}", chat.session);
        }
    }

    fn name_of(&self, reader: &Reader, place: &Place) -> String {
        match place {
            Place::Personal => PERSONAL,
            Place::Project(id) => reader.view.name_of_project(id).unwrap_or("a deleted project"),
            Place::Clown(_) => OWN,
        }
        .to_owned()
    }

    /// The record in one line, without its text.
    fn tell(&self, reader: &Reader, record: &Record) -> Result<Value> {
        let catalog = self.memory.catalog(&record.content.catalog)?;
        Ok(json!({
            "id": format!("m{}", record.number),
            "project": self.name_of(reader, &record.place),
            "catalog": catalog.name,
            "name": record.content.name,
            "summary": record.content.summary,
            "kind": record.content.kind,
            "date": record.content.date,
        }))
    }

    fn list_records(&self, wanted: &WantedList) -> Result<Value, Failure> {
        let reader = self.reader(&wanted.by)?;
        let rights = self.rights(&reader);
        let part = wanted.part.as_ref();
        let is_open = |place: &Place| (rights.reads)(place) && self.is_wanted(&reader, part, place);
        let catalogs: Vec<_> =
            self.memory.catalogs()?.into_iter().filter(|(catalog, _)| is_open(&catalog.place)).collect();

        let mut answer = json!({ "notes": self.notes(&reader, &rights, part) });
        if let Some(name) = &wanted.catalog {
            let is_named = |id: &str| {
                let mut catalogs = catalogs.iter().map(|(catalog, _)| catalog);
                catalogs.any(|catalog| catalog.id == id && catalog.name.to_lowercase() == name.trim().to_lowercase())
            };
            let records = self.memory.records()?.into_iter().filter(|record| is_named(&record.content.catalog));
            let records = records.map(|record| self.tell(&reader, &record)).collect::<Result<Vec<_>>>()?;
            if records.is_empty() {
                return Err(Failure::refused(format!("There is no catalog {name} that you can read")));
            }
            answer["records"] = json!(records);
            return Ok(answer);
        }
        let own = self.place(&reader, Some(&Part::Own)).ok();
        let told = catalogs.iter().map(|(catalog, count)| {
            json!({
                "project": self.name_of(&reader, &catalog.place),
                "is_own": own.as_ref() == Some(&catalog.place),
                "name": catalog.name,
                "description": catalog.description,
                "records": count,
            })
        });
        let has_own = catalogs.iter().any(|(catalog, _)| own.as_ref() == Some(&catalog.place));
        // A clown stores into the personal memory while it is open.
        let needs_own = own.is_some() && self.place(&reader, None).ok() == own;
        if needs_own && !has_own && matches!(part, None | Some(Part::Own)) {
            answer["notes"].as_array_mut().expect("the notes are a list").push(json!(NO_OWN_CATALOG));
        }
        answer["catalogs"] = told.collect();
        Ok(answer)
    }

    /// One part of the memory in the form that an import takes, with the versions that a change needs.
    fn export(&self, wanted: &WantedExport) -> Result<Value, Failure> {
        let reader = self.reader(&wanted.by)?;
        let place = self.place(&reader, wanted.part.as_ref())?;
        if !(self.rights(&reader).reads)(&place) {
            return Err(Failure::refused(PERSONAL_CLOSED));
        }
        let catalogs = self.memory.catalogs()?.into_iter().map(|(catalog, _)| catalog);
        let catalogs: Vec<_> = catalogs.filter(|catalog| catalog.place == place).collect();
        let names: HashMap<_, _> = catalogs.iter().map(|catalog| (&*catalog.id, &*catalog.name)).collect();
        let records = self.memory.export(&place)?.into_iter().map(|record| {
            let content = &record.content;
            let from = record.from.as_ref();
            json!({
                "id": format!("m{}", record.number),
                "version": record.version,
                "catalog": names.get(&*content.catalog),
                "name": content.name,
                "summary": content.summary,
                "kind": content.kind,
                "date": content.date,
                "text": content.text,
                "from": from.filter(|chat| reader.caller == Caller::User || reader.can_read(chat)),
            })
        });
        let records: Vec<_> = records.collect();
        let catalogs =
            catalogs.iter().map(|catalog| json!({ "name": catalog.name, "description": catalog.description }));
        Ok(json!({ "catalogs": catalogs.collect::<Vec<_>>(), "records": records }))
    }

    /// Agents took the note about the personal memory for a ban on the whole memory, so it comes only when it matters.
    fn notes(&self, reader: &Reader, rights: &Owned, part: Option<&Part>) -> Vec<&'static str> {
        let needs_personal = matches!(part, Some(Part::Personal)) || self.place(reader, Some(&Part::Own)).is_err();
        let personal = (needs_personal && !(rights.reads)(&Place::Personal)).then_some(PERSONAL_CLOSED);
        personal.into_iter().chain(reader.view.has_closed_to(&reader.caller).then_some(LEFT_OUT)).collect()
    }

    fn search(&self, wanted: &WantedSearch) -> Result<Value, Failure> {
        let reader = self.reader(&wanted.by)?;
        let rights = self.rights(&reader);
        let part = wanted.part.as_ref();
        let is_open = |place: &Place| {
            let is_wanted = if part.is_some() { self.is_wanted(&reader, part, place) } else { is_near(&reader, place) };
            (rights.reads)(place) && is_wanted
        };
        let limit = wanted.limit.unwrap_or(HITS).clamp(1, MAX_HITS);
        let found = self.memory.search(&wanted.words.join(" "), is_open, limit)?;
        let records = found.iter().map(|record| self.tell(&reader, record)).collect::<Result<Vec<_>>>()?;
        Ok(json!({ "records": records, "notes": self.notes(&reader, &rights, part) }))
    }

    fn show(&self, wanted: &WantedRecord) -> Result<Value, Failure> {
        let reader = self.reader(&wanted.by)?;
        let rights = self.rights(&reader);
        let found = self.memory.record(wanted.number)?.filter(|record| (rights.reads)(&record.place));
        let mut record = found.ok_or_else(|| Failure::from(anyhow::Error::from(Refused::missing(wanted.number))))?;
        let current = record.version;
        if let Some(version) = wanted.version {
            let steps = self.memory.steps(Some(wanted.number), MAX_STEPS)?;
            let old = steps.into_iter().find(|step| step.version == version && self.can_read(&rights, step));
            let old = old.ok_or_else(|| Failure::refused(format!("m{} has no version {version}", wanted.number)))?;
            record.place = self.memory.catalog(&old.now.catalog)?.place;
            (record.version, record.content) = (old.version, old.now);
        }

        let (text, pages) = page_of(&record.content.text, wanted.page)?;
        let mut told = self.tell(&reader, &record)?;
        told["version"] = json!(record.version);
        if record.version != current {
            told["current_version"] = json!(current);
        }
        if record.content.is_deleted {
            told["deleted"] = json!(true);
        }
        told["text"] = json!(text);
        if pages > 1 {
            told["page"] = json!(wanted.page.unwrap_or(1));
            told["pages"] = json!(pages);
        }
        told["from"] = self.tell_source(&reader, record.from.as_ref())?;
        // Only the links of the current version are stored.
        let links = if record.version == current { self.memory.links(&record)? } else { Links::default() };
        for (name, records) in [("links", links.to), ("linked_from", links.from)] {
            let open = records.iter().filter(|record| (rights.reads)(&record.place));
            told[name] = open
                .map(|record| {
                    let id = format!("m{}", record.number);
                    json!({ "id": id, "name": record.content.name, "summary": record.content.summary })
                })
                .collect();
        }
        if wanted.history {
            let steps = self.memory.steps(Some(wanted.number), MAX_STEPS)?.into_iter();
            let steps = steps.filter(|step| self.can_read(&rights, step)).map(|step| {
                let by = self.tell_source(&reader, step.by.as_ref())?;
                let summary = step.now.summary;
                Ok(json!({ "version": step.version, "time": step.time, "what": step.what, "by": by, "summary": summary }))
            });
            told["history"] = json!(steps.collect::<Result<Vec<_>>>()?);
        }
        Ok(told)
    }

    /// A record that was moved keeps versions from its former place, and that one can be closed.
    fn can_read(&self, rights: &Owned, step: &Step) -> bool {
        self.memory.catalog(&step.now.catalog).is_ok_and(|catalog| (rights.reads)(&catalog.place))
    }

    /// The chat, with an ID that `hc history` takes. A private chat is only an agent.
    fn tell_source(&self, reader: &Reader, chat: Option<&Chat>) -> Result<Value> {
        let Some(chat) = chat else { return Ok(json!("the user")) };
        if reader.caller != Caller::User && !reader.can_read(chat) {
            return Ok(json!("a chat that you cannot read"));
        }
        let told = self.chats.tell_chat(reader, chat).context("name the chat")?;
        let mut told = serde_json::to_value(told)?;
        told["chat"] = json!(format!("{}/{}", chat.agent, chat.session));
        Ok(told)
    }
}

/// A clown stores nothing in a project that the user closed for it, as if it was not in there.
fn home_of(reader: &Reader) -> Home<'_> {
    let Some(chat) = reader.caller.chat() else { return Home::Unknown };
    match (&reader.caller, reader.view.home_of(chat)) {
        (Caller::Clown { .. }, Home::Project(id)) if reader.view.project(&reader.caller, id) != Access::Open => {
            Home::Alone
        }
        (_, home) => home,
    }
}

fn tell_place(place: &Place, clowns: &[Named]) -> ToldPlace {
    match place {
        Place::Personal => ToldPlace { project: None, clown: None },
        Place::Project(id) => ToldPlace { project: Some(id.clone()), clown: None },
        Place::Clown(id) => {
            let known = clowns.iter().find(|clown| clown.id == *id).cloned();
            let unknown = || Named { id: id.clone(), name: "A clown".to_owned(), is_deleted: true };
            ToldPlace { project: None, clown: Some(known.unwrap_or_else(unknown)) }
        }
    }
}

/// Another agent can have changed the record first.
fn failure(Target { number, .. }: Target, error: anyhow::Error) -> Failure {
    let Some(stale) = error.downcast_ref::<Stale>() else { return error.into() };
    let id = format!("m{number}");
    let now = stale.current.map(|version| format!(" Its version is now {version}.")).unwrap_or_default();
    let message =
        format!("{id} changed after you read it, so nothing is stored.{now} Read it again: hc memory show {id}");
    Failure { status: StatusCode::CONFLICT, message }
}
