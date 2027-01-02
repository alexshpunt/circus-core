//! Who works for whom: an agent becomes the followed child of another one, and stops being it.

use super::{AgentsChat, Ctx, Public, from_afar, record, resolve};
use crate::followed::{Following, Reason, Stop, WaitsFor, reason};
use crate::remote::{display_address, handed_over_afar};
use crate::rpc::RpcError;
use crate::runtime::{Core, State};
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
    /// The chat of the owner, if that is on another computer than the terminal.
    #[serde(default)]
    pub owner_chat: Option<AgentsChat>,
}

/// Another agent goes on with the work of the one in `terminal`.
#[derive(Deserialize, JsonSchema)]
pub struct HandOverParams {
    pub terminal: String,
    /// The terminal of the agent that goes on.
    pub to: String,
    /// The chat in it. The children on other machines tell it to the windows.
    #[serde(default)]
    pub chat: Option<AgentsChat>,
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
    let (owner, owner_chat) = match p.owner.as_deref() {
        Some(owner) if from_afar(core) && owner.contains('/') => (Some(owner_afar(core, owner)?), p.owner_chat),
        // The host here knows the chat of an owner here, so no one else can name it.
        Some(owner) => (Some(address(resolve(core, owner)?)), None),
        None => (None, None),
    };
    {
        let mut st = core.lock();
        if let Some(owner) = &owner {
            check_owner(&st, id, owner)?;
        }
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
        if let Some(following) = &mut t.following {
            following.owner_chat = owner_chat;
        }
        core.save(&st);
        told(core, &mut st, id);
    }
    core.flush_saved().await?;
    Ok(Public(record(core, id)?))
}

pub async fn hand_over(core: Ctx<'_>, p: HandOverParams) -> Result<Public, RpcError> {
    let (from, to) = (resolve(core, &p.terminal)?, resolve(core, &p.to)?);
    {
        let mut st = core.lock();
        if is_below(&st, to, from) || is_below(&st, from, to) {
            let hint = "name an agent that is neither a helper nor an owner of the first one";
            return Err(RpcError::new("invalid_params", format!("{} and {} work together", p.terminal, p.to), hint));
        }
        let (old, new) = (address(from), address(to));
        let mut moved: Vec<u32> = Vec::new();
        for t in st.reg.terminals.values_mut().filter(|t| t.parent.as_ref() == Some(&old)) {
            // The Pi that waited for this command does not hear of its end any more.
            t.notify |= crate::notes::is_background_of_pi(t);
            t.parent = Some(new.clone());
            moved.push(t.id());
        }
        let has_owner = st.reg.terminals[&to].following.is_some();
        let first = st.reg.terminals.get_mut(&from).expect("resolved terminal");
        if first.following.is_some() && !has_owner {
            let (following, owner) = (first.following.take(), first.parent.take());
            let (notify, ends) = (std::mem::take(&mut first.notify), std::mem::take(&mut first.die_with_parent));
            let second = st.reg.terminals.get_mut(&to).expect("resolved terminal");
            (second.following, second.parent, second.notify, second.die_with_parent) = (following, owner, notify, ends);
            second.seen = second.news;
            moved.extend([from, to]);
        }
        handed_over_afar(core, &mut st, from, to, p.chat.as_ref());
        core.save(&st);
        for id in moved {
            told(core, &mut st, id);
        }
        let _ = core.jobs.send(crate::notes::Job::Notes(to));
    }
    core.flush_saved().await?;
    Ok(Public(record(core, to)?))
}

/// Only the computer that dialed in can name its own agents.
fn owner_afar(core: Ctx<'_>, owner: &str) -> Result<String, RpcError> {
    let peer = core.conn.and_then(|conn| conn.peer_id.get());
    let is_its_own = owner
        .split_once('/')
        .is_some_and(|(computer, terminal)| peer.is_some_and(|peer| peer == computer) && parse_id(terminal).is_some());
    if !is_its_own {
        return Err(RpcError::new("denied", format!("{owner} is no agent of the computer that asks"), ""));
    }
    Ok(display_address(&core.lock(), owner))
}

fn check_owner(st: &State, id: u32, owner: &str) -> Result<(), RpcError> {
    let child = &st.reg.terminals[&id];
    // Nobody here knows whether an agent on another computer still works.
    let works = |parent: &str| {
        parse_id(parent)
            .is_none_or(|parent| st.reg.terminals.get(&parent).is_some_and(|parent| parent.state != "finished"))
    };
    let is_taken = child.following.is_some() && child.parent.as_deref().is_some_and(|p| p != owner && works(p));
    if is_taken {
        let hint = format!("ask that agent to release it, or use `circus agents release {}`", child.address);
        return Err(RpcError::new("conflict", format!("{} works for another agent", child.address), hint));
    }

    if parse_id(owner).is_some_and(|owner| is_below(st, owner, id)) {
        let hint = "name an agent outside its own helpers";
        return Err(RpcError::new("invalid_params", format!("{} would work for itself", child.address), hint));
    }
    Ok(())
}

/// Whether `id` is `top` or one of its children, or one of theirs.
fn is_below(st: &State, id: u32, top: u32) -> bool {
    let mut above = Some(id);
    while let Some(next) = above {
        if next == top {
            return true;
        }
        above = st.reg.terminals.get(&next).and_then(|t| t.parent.as_deref()).and_then(parse_id);
    }
    false
}

pub async fn stopped(core: Ctx<'_>, p: StoppedParams) -> Result<Public, RpcError> {
    let id = resolve(core, &p.terminal)?;
    let mut st = core.lock();
    let is_called = crate::notes::caller(&st, id) != crate::followed::Caller::Nobody;
    let t = st.reg.terminals.get_mut(&id).expect("resolved terminal");
    // The program tells of a stop before it reports the new status, so an idle one has only more to tell about its stop.
    let was_waiting = matches!(reason(t), Some(Reason::WaitsForOwnWork | Reason::WaitsLong));
    let is_idle = crate::status::state(t) == Some("idle");
    let Some(following) = &mut t.following else {
        drop(st);
        return Ok(Public(record(core, id)?));
    };
    if let Some(mut stop) = p.stop {
        following.own_work = stop.waits_for == WaitsFor::OwnWork;
        let is_open = matches!(stop.waits_for, WaitsFor::Nothing | WaitsFor::Unknown);
        // An agent whose last work ended just now can start again by itself. If it does not, its owner hears of it.
        if is_open && (is_called || was_waiting) {
            stop.waits_for = WaitsFor::OwnWork;
        }
        let had_stop = following.stop.replace(stop).is_some();
        if !(is_idle && had_stop) {
            following.told_ms = None;
            following.waits_long = false;
        }
    }
    let is_back = following.with_user && p.with_user == Some(false);
    following.with_user = p.with_user.unwrap_or(following.with_user);
    if is_back && reason(t).is_some() {
        core.news(&mut st, id);
    }
    core.save_facts(&st, [id]);
    told(core, &mut st, id);
    drop(st);
    Ok(Public(record(core, id)?))
}

/// Windows show the owner, and who talks with the child.
pub(crate) fn told(core: &Core, st: &mut State, id: u32) {
    let Terminal { parent, following, .. } = &st.reg.terminals[&id];
    let with_user = following.as_ref().is_some_and(|following| following.with_user);
    let owner_chat = following.as_ref().and_then(|following| following.owner_chat.as_ref());
    let followed = following.is_some();
    let data = json!({"parent": parent, "followed": followed, "with_user": with_user, "owner_chat": owner_chat});
    core.emit(st, "follow", id, data);
}
