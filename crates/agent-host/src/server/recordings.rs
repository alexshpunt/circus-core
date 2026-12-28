//! Voice messages for agents that do not hear, and the texts of all voice messages. The interface asks for the text
//! and tells it here, because the chat can be on another machine than the one that makes the texts.

use std::{path::Path, sync::Arc};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    routing::{post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::task::spawn_blocking;

use super::{Failure, MAX_MESSAGE_BYTES};
use crate::{
    history::{Conversation, Store},
    pi::Recordings,
};

type Kept = (Recordings, Arc<Store>);

pub fn router(recordings: Recordings, store: Arc<Store>) -> Router {
    Router::new()
        .route("/recordings", post(keep))
        .route("/transcripts", put(keep_transcript))
        .layer(DefaultBodyLimit::max(MAX_MESSAGE_BYTES))
        .with_state((recordings, store))
}

async fn keep(State((recordings, _)): State<Kept>, sound: Bytes) -> Result<Json<Value>, Failure> {
    if !sound.starts_with(b"RIFF") {
        return Err(Failure::refused("A recording must be a WAV file"));
    }
    let path = spawn_blocking(move || recordings.write(&sound)).await.expect("no code panics while it writes");
    Ok(Json(json!({ "path": path.map_err(anyhow::Error::from)? })))
}

#[derive(Deserialize)]
struct TranscriptRequest {
    agent: String,
    session: String,
    /// The interface decides what else is in it.
    transcript: Value,
}

async fn keep_transcript(
    State((recordings, store)): State<Kept>,
    Json(TranscriptRequest { agent, session, transcript }): Json<TranscriptRequest>,
) -> Result<StatusCode, Failure> {
    let Some(recording) = transcript["recording"].as_str().map(str::to_owned) else {
        return Err(Failure::refused("The transcript names no recording"));
    };
    let kept = spawn_blocking(move || {
        if let Some(words) = transcript["text"].as_str() {
            recordings.write_words(Path::new(&recording), words)?;
        }
        store.keep_transcript(Conversation { agent: &agent, session: &session }, &recording, &transcript)
    });
    kept.await.expect("no code panics while it writes")?;
    Ok(StatusCode::NO_CONTENT)
}
