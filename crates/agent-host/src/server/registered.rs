//! The agents that the user adds, for the settings of a window.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use tokio::task::spawn;

use super::{Failure, Host, Slot};
use crate::{
    registered::{Found, Hello, Offer, Places, Registration},
    waiting::waiting,
};

impl Host {
    /// Takes the agents as their files are now. An agent that changed starts again with its next message, and its
    /// sessions work on.
    pub(super) fn read_registered(&self) {
        let Some(source) = &self.registered else { return };
        let Found { agents, problems } = source.places.find();
        for problem in &problems {
            let id = problem.id.as_deref().unwrap_or_default();
            eprintln!("An agent is not offered: {} {id}: {}", problem.file.display(), problem.message);
        }
        let mut slots = self.agents.write().expect("no code panics while it holds the agents");
        let (mut next, former): (Vec<_>, Vec<_>) = slots.drain(..).partition(|slot| slot.spec.registered.is_none());
        let mut gone = former;
        for agent in agents {
            let same = gone.iter().position(|slot| slot.spec.registered.as_ref() == Some(&agent));
            next.push(match same {
                Some(index) => gone.swap_remove(index),
                None => Slot::new((source.extend)(agent)),
            });
        }
        // An agent of a file with a fault stays as it was, because the user is at work on the file.
        gone.retain(|slot| {
            let id = &slot.spec.id;
            let is_broken = problems.iter().any(|problem| problem.id.as_ref().is_none_or(|broken| broken == id));
            let stays = is_broken && !next.iter().any(|other| other.spec.id == *id);
            if stays {
                next.push(slot.clone());
            }
            !stays
        });
        *slots = next;
        drop(slots);
        for slot in gone {
            spawn(async move { slot.leave().await });
        }
    }

    fn places(&self) -> Result<Arc<Places>, Failure> {
        let source = self.registered.as_ref();
        Ok(source.ok_or_else(|| Failure::refused("This host runs only the agents of Circus"))?.places.clone())
    }
}

pub async fn list(State(host): State<Arc<Host>>) -> Result<Json<Found>, Failure> {
    let places = host.places()?;
    Ok(Json(waiting(move || places.find()).await))
}

/// Starts the agent once before it goes into the list, so the answer says why a command does not work.
pub async fn save(
    State(host): State<Arc<Host>>,
    Path(id): Path<String>,
    Json(registration): Json<Registration>,
) -> Result<Json<Hello>, Failure> {
    let hello = host.places()?.save(&id, registration).await.map_err(refused)?;
    host.read_registered();
    Ok(Json(hello))
}

/// Ends the agent with its chats. Their history stays.
pub async fn remove(State(host): State<Arc<Host>>, Path(id): Path<String>) -> Result<StatusCode, Failure> {
    let places = host.places()?;
    let slot = host.slot(&id)?;
    if !places.remove(&id).await.map_err(refused)? {
        return Err(Failure::refused("An extension brings this agent. Turn the extension off or remove it"));
    }
    slot.stop().await;
    host.read_registered();
    waiting(move || places.clean(&id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn offers(State(host): State<Arc<Host>>) -> Result<Json<Vec<Offer>>, Failure> {
    Ok(Json(host.places()?.offers().await?))
}

/// Also brings an agent from the registry to its newest version.
pub async fn add(State(host): State<Arc<Host>>, Path(id): Path<String>) -> Result<Json<Hello>, Failure> {
    let places = host.places()?;
    // A window that leaves must not stop an install in the middle.
    let added = spawn(async move {
        let hello = places.add(&id).await?;
        host.read_registered();
        anyhow::Ok(hello)
    });
    Ok(Json(added.await.expect("no code panics while it installs an agent").map_err(refused)?))
}

/// The fault is in what the user gave or in the agent, not in the host.
fn refused(error: anyhow::Error) -> Failure {
    Failure::refused(format!("{error:#}"))
}
