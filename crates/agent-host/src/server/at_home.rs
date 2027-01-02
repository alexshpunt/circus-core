//! Brings the questions of an agent to the home of its chat, before this machine answers them. See [crate::home].

use std::{cmp::Reverse, sync::Arc};

use anyhow::Result;
use axum::{
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{Method, StatusCode, header::CONTENT_TYPE},
    middleware::Next,
    response::{IntoResponse, Response},
};
use jiff::Timestamp;
use serde_json::{Value, json};

use super::{Failure, Host, MAX_MESSAGE_BYTES, history, memory};
use crate::{
    history::Conversation,
    home::{Answer, Home, is_of_agents},
    list::{Caller, Chat},
    waiting::waiting,
};

/// Each one shows an entry in the chat.
const MEMORY_CHANGES: [&str; 4] = ["/memory/add", "/memory/correct", "/memory/delete", "/memory/undo"];

pub struct Shared {
    pub home: Arc<Home>,
    pub host: Arc<Host>,
}

pub async fn ask_home(State(shared): State<Arc<Shared>>, request: Request, next: Next) -> Result<Response, Failure> {
    if request.method() != Method::POST || !is_of_agents(request.uri().path()) {
        return Ok(next.run(request).await);
    }
    let (parts, body) = request.into_parts();
    let bytes = to_bytes(body, MAX_MESSAGE_BYTES).await.map_err(anyhow::Error::from)?;
    let here = |bytes: Vec<u8>| next.run(Request::from_parts(parts.clone(), Body::from(bytes)));
    // What is no JSON gets its refusal there.
    let body: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let terminal = body["terminal"].as_str().filter(|_| body["user"] != true).map(str::to_owned);
    let keepers = shared.home.keepers().clone();
    let caller = waiting(move || anyhow::Ok(Caller::in_terminal(&keepers, terminal.as_deref()))).await?;
    let path = parts.uri.path();
    let Some(chat) = caller.chat().filter(|chat| !is_about_own_steps(path, &body, chat)) else {
        return Ok(here(bytes.into()).await);
    };
    let answer = shared
        .home
        .ask(chat, path, &body)
        .await
        .map_err(|error| Failure { status: StatusCode::SERVICE_UNAVAILABLE, message: format!("{error:#}") })?;
    let Some(answer) = answer else { return Ok(here(bytes.into()).await) };
    if path == "/history/search" {
        let mut own = body;
        own["own"] = true.into();
        // Its project is known only at home.
        own["project"] = Value::Null;
        let found = here(own.to_string().into()).await;
        return with_own(answer, found, history::limit_of(own["limit"].as_u64().map(|limit| limit as usize))).await;
    }
    if MEMORY_CHANGES.contains(&path) && answer.status == 200 {
        shared.note(chat.clone(), &answer.text).await?;
    }
    Ok(respond(answer))
}

/// The steps of the chat are only on the machine where its agent works.
fn is_about_own_steps(path: &str, body: &Value, chat: &Chat) -> bool {
    let name = format!("{}/{}", chat.agent, chat.session);
    match path {
        "/history/search" => body["own"] == true,
        "/history/show" => body["id"].as_str().is_some_and(|id| history::read_id(id).starts_with(&format!("{name}/"))),
        "/history/prompt" => body["chat"].is_null() || body["chat"] == name,
        _ => false,
    }
}

fn respond(Answer { status, text }: Answer) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    if status.is_success() {
        (status, [(CONTENT_TYPE, "application/json")], text).into_response()
    } else {
        (status, text).into_response()
    }
}

/// The home searched in all chats that it has, and this machine in the own one. A filter can fit only one of them.
async fn with_own(home: Answer, own: Response, limit: usize) -> Result<Response, Failure> {
    if own.status() != StatusCode::OK {
        return Ok(respond(home));
    }
    let own = to_bytes(own.into_body(), MAX_MESSAGE_BYTES).await.map_err(anyhow::Error::from)?;
    let own: Value = serde_json::from_slice(&own).map_err(anyhow::Error::from)?;
    if own["count"] == 0 {
        return Ok(respond(home));
    }
    let mut all = match home.status {
        200 => serde_json::from_str(&home.text).map_err(anyhow::Error::from)?,
        400 => json!({ "hits": [], "count": 0, "chats": 0, "notes": [] }),
        _ => return Ok(respond(home)),
    };
    for count in ["count", "chats"] {
        all[count] = json!(all[count].as_u64().unwrap_or_default() + own[count].as_u64().unwrap_or_default());
    }
    let hits = |found: &Value| found["hits"].as_array().cloned().unwrap_or_default();
    let (mut joined, own) = (hits(&all), hits(&own));
    joined.extend(own);
    joined.sort_by_cached_key(|hit| Reverse(hit["time"].as_str().and_then(|time| time.parse::<Timestamp>().ok())));
    joined.truncate(limit);
    all["hits"] = joined.into();
    Ok(respond(Answer { status: 200, text: all.to_string() }))
}

impl Shared {
    /// The chat shows a change of the memory. Only its own host can keep that.
    async fn note(&self, chat: Chat, answer: &str) -> Result<()> {
        let answer: Value = serde_json::from_str(answer)?;
        let number = answer["id"].as_str().and_then(|id| id.strip_prefix('m')?.parse::<i64>().ok());
        let (Some(number), Some(version)) = (number, answer["version"].as_i64()) else { return Ok(()) };
        let host = self.host.clone();
        waiting(move || {
            let of = Conversation { agent: &chat.agent, session: &chat.session };
            host.keep_entry(of, memory::ENTRY, &json!({ "number": number, "version": version }))
        })
        .await?;
        Ok(())
    }
}
