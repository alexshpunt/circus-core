//! The tasks of the agents. An agent names its terminal, and it sees only what its project can see. The windows read
//! everything and change nothing.

use std::sync::Arc;

use anyhow::Result;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Failure, MAX_MESSAGE_BYTES, SessionName};
use crate::{
    home::TASK_AGAIN,
    list::Chat,
    tasks::{
        All, CopyChange, CopyState, Earlier, Edit, Edited, EditedAll, End, Filter, Found, Full, FullMilestone,
        Imported, MilestoneBrief, MilestoneEdit, Named, Own, Reader, Restored, Statistics, StepsChange, Tasks,
    },
    waiting::waiting,
};

pub fn router(tasks: Arc<Tasks>) -> Router {
    Router::new()
        .route("/tasks", get(list))
        .route("/tasks/{number}", get(show))
        .route("/tasks/statistics", get(statistics))
        .route("/todo", get(of_chat).post(change_steps))
        .route("/tasks/own", post(show_own))
        .route("/tasks/read", post(read))
        .route("/tasks/find", post(find))
        .route("/tasks/new", post(add))
        .route("/tasks/edit", post(edit))
        .route("/tasks/edit-all", post(edit_all))
        .route("/tasks/milestones", post(milestones))
        .route("/tasks/milestones/read", post(show_milestone))
        .route("/tasks/milestones/new", post(add_milestone))
        .route("/tasks/milestones/edit", post(edit_milestone))
        .route("/tasks/milestones/remove", post(remove_milestone))
        .route("/tasks/note", post(note))
        .route("/tasks/take", post(take))
        .route("/tasks/leave", post(leave))
        .route("/tasks/end", post(end))
        .route("/tasks/import", post(import))
        .route("/tasks/restore", post(restore))
        .route(TASK_AGAIN, post(again))
        .route("/tasks/copy", get(copies).post(change_copy))
        .layer(DefaultBodyLimit::max(MAX_MESSAGE_BYTES))
        .with_state(tasks)
}

/// A request of an agent.
#[derive(Deserialize)]
struct Asked<T> {
    /// The terminal of the agent. Without it, the caller is no agent and sees no private project.
    terminal: Option<String>,
    #[serde(flatten)]
    wanted: T,
}

#[derive(Deserialize)]
struct Nothing {}

#[derive(Deserialize)]
struct Numbered {
    number: String,
}

#[derive(Deserialize)]
struct Note {
    number: String,
    text: String,
}

#[derive(Deserialize)]
struct Import {
    /// The name, the ID or the address of the project in Linear.
    linear: String,
    /// The name or the ID of the project in Circus, or that of the caller.
    project: Option<String>,
}

/// Apart from the terminal and the number, because it refuses names that it does not know.
#[derive(Deserialize)]
struct Wanted<T> {
    wanted: T,
}

#[derive(Deserialize)]
struct WantedEdit {
    number: String,
    wanted: Edit,
}

#[derive(Deserialize)]
struct WantedEdits {
    numbers: Vec<String>,
    wanted: Edit,
}

#[derive(Deserialize)]
struct InProject {
    /// The name or the ID, or that of the caller.
    project: Option<String>,
}

#[derive(Deserialize)]
struct NewMilestone {
    project: Option<String>,
    wanted: MilestoneEdit,
}

#[derive(Deserialize)]
struct WantedMilestone {
    #[serde(flatten)]
    named: Named,
    wanted: MilestoneEdit,
}

type Answer<T> = Result<Json<T>, Failure>;

/// Runs the work for the agent where it can wait for the disk.
async fn answer<T: Serialize + Send + 'static>(
    tasks: Arc<Tasks>,
    terminal: Option<String>,
    work: impl FnOnce(&Tasks, &Reader) -> Result<T> + Send + 'static,
) -> Answer<T> {
    let done = waiting(move || work(&tasks, &tasks.agent(terminal.as_deref())?)).await;
    Ok(Json(done?))
}

async fn list(State(tasks): State<Arc<Tasks>>) -> Answer<All> {
    Ok(Json(waiting(move || tasks.list()).await?))
}

async fn statistics(State(tasks): State<Arc<Tasks>>) -> Answer<Statistics> {
    Ok(Json(waiting(move || tasks.statistics()).await?))
}

async fn show(State(tasks): State<Arc<Tasks>>, Path(number): Path<String>) -> Answer<Full> {
    Ok(Json(waiting(move || tasks.show(&tasks.user()?, &number)).await?))
}

async fn of_chat(
    State(tasks): State<Arc<Tasks>>,
    Query(SessionName { agent, session }): Query<SessionName>,
) -> Answer<Own> {
    Ok(Json(waiting(move || tasks.of_chat(Chat { agent, session })).await?))
}

async fn show_own(State(tasks): State<Arc<Tasks>>, Json(asked): Json<Asked<Nothing>>) -> Answer<Own> {
    answer(tasks, asked.terminal, |tasks, reader| tasks.show_own(reader)).await
}

async fn read(State(tasks): State<Arc<Tasks>>, Json(asked): Json<Asked<Numbered>>) -> Answer<Full> {
    answer(tasks, asked.terminal, move |tasks, reader| tasks.show(reader, &asked.wanted.number)).await
}

async fn find(State(tasks): State<Arc<Tasks>>, Json(asked): Json<Asked<Wanted<Filter>>>) -> Answer<Found> {
    answer(tasks, asked.terminal, move |tasks, reader| tasks.find(reader, &asked.wanted.wanted)).await
}

async fn add(State(tasks): State<Arc<Tasks>>, Json(asked): Json<Asked<Wanted<Edit>>>) -> Answer<Full> {
    answer(tasks, asked.terminal, move |tasks, reader| tasks.add(reader, &asked.wanted.wanted)).await
}

async fn edit(State(tasks): State<Arc<Tasks>>, Json(asked): Json<Asked<WantedEdit>>) -> Answer<Edited> {
    let WantedEdit { number, wanted } = asked.wanted;
    answer(tasks, asked.terminal, move |tasks, reader| tasks.edit(reader, &number, &wanted)).await
}

async fn edit_all(State(tasks): State<Arc<Tasks>>, Json(asked): Json<Asked<WantedEdits>>) -> Answer<EditedAll> {
    let WantedEdits { numbers, wanted } = asked.wanted;
    answer(tasks, asked.terminal, move |tasks, reader| tasks.edit_all(reader, &numbers, &wanted)).await
}

async fn milestones(State(tasks): State<Arc<Tasks>>, Json(asked): Json<Asked<InProject>>) -> Answer<Value> {
    answer(tasks, asked.terminal, move |tasks, reader| {
        Ok(json!({ "milestones": tasks.milestones(reader, asked.wanted.project.as_deref())? }))
    })
    .await
}

async fn show_milestone(State(tasks): State<Arc<Tasks>>, Json(asked): Json<Asked<Named>>) -> Answer<FullMilestone> {
    answer(tasks, asked.terminal, move |tasks, reader| tasks.show_milestone(reader, &asked.wanted)).await
}

async fn add_milestone(
    State(tasks): State<Arc<Tasks>>,
    Json(asked): Json<Asked<NewMilestone>>,
) -> Answer<MilestoneBrief> {
    let NewMilestone { project, wanted } = asked.wanted;
    answer(tasks, asked.terminal, move |tasks, reader| tasks.add_milestone(reader, project.as_deref(), &wanted)).await
}

async fn edit_milestone(
    State(tasks): State<Arc<Tasks>>,
    Json(asked): Json<Asked<WantedMilestone>>,
) -> Answer<MilestoneBrief> {
    let WantedMilestone { named, wanted } = asked.wanted;
    answer(tasks, asked.terminal, move |tasks, reader| tasks.edit_milestone(reader, &named, &wanted)).await
}

async fn remove_milestone(State(tasks): State<Arc<Tasks>>, Json(asked): Json<Asked<Named>>) -> Answer<MilestoneBrief> {
    answer(tasks, asked.terminal, move |tasks, reader| tasks.remove_milestone(reader, &asked.wanted)).await
}

async fn note(State(tasks): State<Arc<Tasks>>, Json(asked): Json<Asked<Note>>) -> Answer<Full> {
    let Note { number, text } = asked.wanted;
    answer(tasks, asked.terminal, move |tasks, reader| tasks.note(reader, &number, &text)).await
}

async fn take(State(tasks): State<Arc<Tasks>>, Json(asked): Json<Asked<Numbered>>) -> Answer<Full> {
    answer(tasks, asked.terminal, move |tasks, reader| tasks.take(reader, &asked.wanted.number)).await
}

async fn leave(State(tasks): State<Arc<Tasks>>, Json(asked): Json<Asked<Nothing>>) -> Answer<Full> {
    answer(tasks, asked.terminal, |tasks, reader| tasks.leave(reader)).await
}

async fn end(State(tasks): State<Arc<Tasks>>, Json(asked): Json<Asked<End>>) -> Answer<Full> {
    answer(tasks, asked.terminal, move |tasks, reader| tasks.end(reader, &asked.wanted)).await
}

async fn import(State(tasks): State<Arc<Tasks>>, Json(asked): Json<Asked<Import>>) -> Answer<Imported> {
    Ok(Json(tasks.import(asked.terminal, asked.wanted.linear, asked.wanted.project).await?))
}

async fn restore(State(tasks): State<Arc<Tasks>>, Json(asked): Json<Asked<Wanted<Earlier>>>) -> Answer<Restored> {
    answer(tasks, asked.terminal, move |tasks, reader| tasks.restore(reader, &asked.wanted.wanted)).await
}

async fn again(State(tasks): State<Arc<Tasks>>, Json(asked): Json<Asked<Nothing>>) -> Answer<Option<String>> {
    answer(tasks, asked.terminal, |tasks, reader| tasks.again(reader)).await
}

async fn copies(State(tasks): State<Arc<Tasks>>) -> Answer<Value> {
    let copies = waiting(move || tasks.copies()).await?;
    Ok(Json(json!({ "copies": copies })))
}

async fn change_copy(
    State(tasks): State<Arc<Tasks>>,
    Json(asked): Json<Asked<Wanted<CopyChange>>>,
) -> Answer<CopyState> {
    Ok(Json(tasks.change_copy(asked.terminal, asked.wanted.wanted).await?))
}

async fn change_steps(
    State(tasks): State<Arc<Tasks>>,
    Json(asked): Json<Asked<Wanted<Option<StepsChange>>>>,
) -> Answer<Value> {
    answer(tasks, asked.terminal, move |tasks, reader| {
        let steps = match asked.wanted.wanted {
            Some(wanted) => tasks.change_steps(reader, wanted)?,
            None => tasks.steps(reader)?,
        };
        Ok(json!({ "steps": steps }))
    })
    .await
}
