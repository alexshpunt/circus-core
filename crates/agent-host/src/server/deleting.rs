//! The user deletes a chat. It leaves the windows, and its history stays until the user deletes that too. No command of
//! `hc` leads here, because an agent must not delete what the user could need.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use serde::Deserialize;

use super::{Failure, Host, SessionName};
use crate::{
    history::{About, Conversation, Fork, Size},
    waiting::waiting,
};

#[derive(Deserialize)]
pub struct Deleted {
    #[serde(flatten)]
    of: SessionName,
    #[serde(flatten)]
    about: About,
}

#[derive(Deserialize)]
pub struct Wanted {
    #[serde(flatten)]
    of: SessionName,
    /// The forks that the user saw and wants to delete too.
    forks: Vec<String>,
}

impl SessionName {
    fn conversation(&self) -> Conversation<'_> {
        Conversation { agent: &self.agent, session: &self.session }
    }
}

/// The window already stopped the agents of these chats.
pub async fn close(State(host): State<Arc<Host>>, Json(chats): Json<Vec<Deleted>>) -> Result<StatusCode, Failure> {
    for Deleted { of, about } in chats {
        let store = host.store.clone();
        let of = waiting(move || store.close(of.conversation(), &about).map(|()| of)).await?;
        host.announce_helper(&of.agent, &of.session)?;
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn sizes(State(host): State<Arc<Host>>) -> Result<Json<Vec<Size>>, Failure> {
    Ok(Json(waiting(move || host.store.closed_sizes()).await?))
}

pub(super) async fn forks(
    State(host): State<Arc<Host>>,
    Query(of): Query<SessionName>,
) -> Result<Json<Vec<Fork>>, Failure> {
    Ok(Json(waiting(move || host.store.forks(of.conversation())).await?))
}

/// Goes on when the window closes meanwhile.
pub async fn delete(State(host): State<Arc<Host>>, Json(wanted): Json<Wanted>) -> Result<StatusCode, Failure> {
    let deletion = tokio::spawn(async move { host.delete_history(wanted).await });
    deletion.await.expect("no code panics while it deletes")?;
    Ok(StatusCode::NO_CONTENT)
}

impl Host {
    async fn delete_history(&self, Wanted { of, forks }: Wanted) -> Result<(), Failure> {
        let store = self.store.clone();
        let (of, forks, sessions) = waiting(move || {
            let sessions = store.to_delete(of.conversation(), &forks)?;
            anyhow::Ok((of, forks, sessions))
        })
        .await?;
        // The files of an agent have its last words. If this fails, the user can delete the chat again.
        if let Some(keepers) = self.keepers() {
            for session in &sessions {
                keepers.forget(session).await?;
            }
        }
        let recordings = self.agents.iter().find_map(|slot| slot.spec.recordings.clone());
        let store = self.store.clone();
        waiting(move || store.delete(of.conversation(), &forks, recordings.as_ref())).await?;
        for session in &sessions {
            self.announce_helper(&of.agent, session)?;
        }
        Ok(())
    }
}
