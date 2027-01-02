//! Answers for the agents of chats that are in the list here and work on another machine. The host there asks over the core,
//! and the core tells from which machine the question came.

use std::sync::Arc;

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{DefaultBodyLimit, State},
    http::{Request, header::CONTENT_TYPE},
    routing::post,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tower::ServiceExt;

use super::{Failure, MAX_MESSAGE_BYTES, history};
use crate::{home::is_of_agents, list::Chat, waiting::waiting};

struct Shared {
    chats: history::Shared,
    /// What answers the agents here.
    of_agents: Router,
}

pub fn router(chats: history::Shared, of_agents: Router) -> Router {
    Router::new()
        .route("/afar", post(answer))
        .layer(DefaultBodyLimit::max(MAX_MESSAGE_BYTES))
        .with_state(Arc::new(Shared { chats, of_agents }))
}

#[derive(Deserialize)]
struct Asked {
    machine: String,
    /// The chat that asks, then the chat that started it, and so on.
    chats: Vec<Chat>,
    /// The terminals here whose agents have helpers on the machine.
    #[serde(default)]
    owners: Vec<String>,
    /// Without it, the question is only whether one of the chats is in the list.
    path: Option<String>,
    #[serde(default)]
    body: Value,
}

/// Nothing if none of the chats is in the list with this machine, or is the owner of a helper there.
async fn answer(State(shared): State<Arc<Shared>>, Json(asked): Json<Asked>) -> Result<Json<Option<Value>>, Failure> {
    let Asked { machine, chats, owners, path, mut body } = asked;
    let caller = {
        let shared = shared.clone();
        waiting(move || shared.caller(&machine, &chats, &owners)).await?
    };
    let Some(caller) = caller else { return Ok(Json(None)) };
    let Some(path) = path else { return Ok(Json(Some(json!({ "status": 204, "text": "" })))) };
    if !is_of_agents(&path) {
        return Err(Failure::refused(format!("An agent on another machine cannot ask {path}")));
    }
    let fields = body.as_object_mut().ok_or_else(|| Failure::refused("The body is no object"))?;
    fields.remove("user");
    fields.insert("terminal".to_owned(), caller.afar().into());
    let request = Request::post(path)
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .map_err(anyhow::Error::from)?;
    let Ok(response) = shared.of_agents.clone().oneshot(request).await;
    let status = response.status().as_u16();
    let text = to_bytes(response.into_body(), MAX_MESSAGE_BYTES).await.map_err(anyhow::Error::from)?;
    Ok(Json(Some(json!({ "status": status, "text": String::from_utf8_lossy(&text) }))))
}

impl Shared {
    /// The chat that asks, if it or one of its owners is in the list with this machine. The owner can also be an agent
    /// here. The core knows which ones started or claimed something on the machine, so the machine cannot name any other.
    fn caller(&self, machine: &str, chats: &[Chat], owners: &[String]) -> anyhow::Result<Option<Chat>> {
        let view = self.chats.reader(None)?.view;
        let keepers = self.chats.host.keepers();
        let here = owners.iter().filter_map(|terminal| keepers.as_ref()?.session_in(terminal));
        let here: Vec<Chat> = here.map(Chat::from).collect();
        // No agent here can ask from there.
        let is_helper_of_ours = |at: usize| at > 0 && here.contains(&chats[at]);
        let mut all = 0..chats.len();
        let Some(known) = all.find(|at| view.is_listed_on(machine, &chats[*at]) || is_helper_of_ours(*at)) else {
            return Ok(None);
        };
        let helpers = &chats[..known];
        // A machine must not get the rights of a chat of another one as its helper.
        if helpers.iter().any(|chat| view.is_known(chat)) {
            return Ok(None);
        }
        self.chats.list.know_owners(helpers.iter().cloned().zip(chats[1..].iter().cloned()));
        Ok(chats.first().cloned())
    }
}
