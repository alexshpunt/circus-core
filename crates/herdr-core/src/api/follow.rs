//! Who works for whom: an agent becomes the followed child of another one, and stops being it.

use super::{Ctx, Public, record, resolve};
use crate::followed::{Following, Stop, WaitsFor};
use crate::rpc::RpcError;
use crate::runtime::State;
use crate::terminals::{Terminal, address, parse_id};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize, JsonSchema)]
pub struct FollowParams {
    pub terminal: String,
    /// The agent that it works for from now on. Null ends that.
    pub owner: Option<String>,
    /// End it when the owner ends, as for a helper that the owner started for its own work.
    #[serde(default)]
    pub ends_with_owner: bool,
}

/// What the program in a terminal tells about its stop. An absent field stays as it is.
#[derive(Deserialize, JsonSchema)]
pub struct StoppedParams {
    pub terminal: String,
    pub stop: Option<Stop>,
    /// True when a person writes to it, false when they give it back to its owner.
    pub with_user: Option<bool>,
}

pub async fn follow(core: Ctx<'_>, p: FollowParams) -> Result<Public, RpcError> {
    let id = resolve(core, &p.terminal)?;
    let owner = p.owner.as_deref().map(|owner| resolve(core, owner)).transpose()?;
    {
        let mut st = core.lock();
        if let Some(owner) = owner {
            check_owner(&st, id, owner)?;
        }
        let owner = owner.map(address);
        let t = st.reg.terminals.get_mut(&id).expect("resolved terminal");
        let is_new = match owner {
            Some(_) => t.following.is_none() || t.parent != owner,
            // An ordinary child keeps its parent.
            None => t.following.is_some(),
        };
        if is_new {
            t.following = owner.is_some().then(Following::default);
            t.notify = owner.is_some();
            t.die_with_parent = owner.is_some() && p.ends_with_owner;
            // What happened before is not news for the new owner.
            t.seen = t.news;
            t.parent = owner;
        }
        core.save(&st);
        told(core, &mut st, id);
    }
    core.flush_saved().await?;
    Ok(Public(record(core, id)?))
}

fn check_owner(st: &State, id: u32, owner: u32) -> Result<(), RpcError> {
    let child = &st.reg.terminals[&id];
    let parent = child.parent.as_deref().and_then(parse_id).filter(|parent| *parent != owner);
    let is_taken = child.following.is_some()
        && parent.is_some_and(|parent| st.reg.terminals.get(&parent).is_some_and(|parent| parent.state != "finished"));
    if is_taken {
        let hint = "ask that agent to release it";
        return Err(RpcError::new("conflict", format!("{} works for another agent", child.address), hint));
    }

    let mut above = Some(owner);
    while let Some(next) = above {
        if next == id {
            let hint = "name an agent outside its own helpers";
            return Err(RpcError::new("invalid_params", format!("{} would work for itself", child.address), hint));
        }
        above = st.reg.terminals.get(&next).and_then(|t| t.parent.as_deref()).and_then(parse_id);
    }
    Ok(())
}

pub async fn stopped(core: Ctx<'_>, p: StoppedParams) -> Result<Public, RpcError> {
    let id = resolve(core, &p.terminal)?;
    let mut st = core.lock();
    let is_called = is_called_by_child(&st, id);
    let t = st.reg.terminals.get_mut(&id).expect("resolved terminal");
    let Some(following) = &mut t.following else {
        drop(st);
        return Ok(Public(record(core, id)?));
    };
    if let Some(mut stop) = p.stop {
        if is_called && matches!(stop.waits_for, WaitsFor::Nothing | WaitsFor::Unknown) {
            stop.waits_for = WaitsFor::OwnWork;
        }
        following.stop = Some(stop);
        following.told_ms = None;
    }
    let is_back = following.with_user && p.with_user == Some(false);
    following.with_user = p.with_user.unwrap_or(following.with_user);
    if is_back && crate::followed::reason(t).is_some() {
        core.news(&mut st, id);
    }
    core.save_facts(&st, [id]);
    told(core, &mut st, id);
    drop(st);
    Ok(Public(record(core, id)?))
}

/// Whether a child of `id` starts its next turn, which its program cannot know. The child works, waits for something
/// itself, or has news that `id` did not get yet.
fn is_called_by_child(st: &State, id: u32) -> bool {
    let address = address(id);
    let mut children = st.reg.terminals.values().filter(|t| t.parent.as_deref() == Some(address.as_str()));
    children.any(|child| {
        child.notify
            && match crate::followed::reason(child) {
                Some(reason) => !reason.wakes_owner() || child.news > child.seen.max(child.noted),
                None => child.is_live() && crate::status::state(child) == Some("working"),
            }
    })
}

/// Windows show the owner, and who talks with the child.
fn told(core: Ctx<'_>, st: &mut State, id: u32) {
    let Terminal { parent, following, .. } = &st.reg.terminals[&id];
    let with_user = following.as_ref().is_some_and(|following| following.with_user);
    let data = json!({"parent": parent, "followed": following.is_some(), "with_user": with_user});
    core.emit(st, "follow", id, data);
}
