//! What Circus Core adds to the viewers of Herdr Core: observers that type, notices for viewers,
//! sleeping terminals and the focus of a program. `viewers.rs` only calls it, so that its updates merge.
use super::{AttachRequest, Viewer};
use crate::runtime::{Core, State};
use crate::wire::{Conn, Outbox};
use std::collections::HashMap;
use std::sync::{Arc, Weak};

/// Our part of an `AttachRequest`.
#[derive(Clone, Copy, Default)]
pub struct AttachExtra {
    pub observer_input: bool,
    pub input_notifications: bool,
    pub loss_notifications: bool,
    pub paint_end: bool,
}

/// Our part of a `Viewer`.
pub(super) struct ViewerExtra {
    /// This observer types, without taking the size.
    observer_input: bool,
    input_notifications: bool,
    /// Its window has focus: it said so last (viewers start unfocused).
    focused: bool,
}

/// What leaves a terminal with its viewers.
pub(super) struct Leaving {
    id: u32,
    typing_observer: bool,
    focused: bool,
}

impl AttachRequest {
    pub(super) fn viewer_extra(&self) -> ViewerExtra {
        ViewerExtra {
            observer_input: self.observe && self.extra.observer_input,
            input_notifications: self.extra.input_notifications,
            focused: false,
        }
    }
}

impl AttachExtra {
    pub(super) fn prepare(self, out: &mut Outbox, channel: u32, id: u32) {
        out.set_loss_notifications(channel, self.loss_notifications);
        out.set_paint_end(channel, self.paint_end);
        out.set_terminal(channel, &crate::terminals::address(id));
    }
}

impl Viewer {
    pub(super) fn only_watches(&self) -> bool {
        self.observe && !self.extra.observer_input
    }

    fn looks(&self) -> bool {
        self.extra.focused && !self.observe
    }
}

pub(super) fn asleep(st: &State, id: u32) -> bool {
    st.reg.terminals.get(&id).is_some_and(|t| matches!(t.state.as_str(), "asleep" | "waking"))
}

/// Keeps the end of what a terminal printed since the restart of the core.
pub(super) fn keep_printed(since_restart: &mut Option<HashMap<u32, Vec<u8>>>, id: u32, out: &[u8]) {
    let Some(printed) = since_restart.as_mut().and_then(|all| all.get_mut(&id)) else { return };
    printed.extend_from_slice(out);
    if printed.len() > 2 * crate::wait::SEEN_MAX {
        printed.drain(..printed.len() - crate::wait::SEEN_MAX);
    }
}

/// A program that asks for focus reports learns where focus is now, not at the next change,
/// unless the same output turned them off again.
pub(super) fn answer_focus(
    relay: &mut crate::relay::Relay,
    screen: &ghostty_vt::Terminal,
    viewers: Option<&Vec<Viewer>>,
    replies: &mut Vec<u8>,
) {
    if std::mem::take(&mut relay.focus_asked) && screen.dec_mode(1004) {
        replies.extend_from_slice(if looked_at(viewers) { b"\x1b[I" } else { b"\x1b[O" });
    }
}

/// Whether a typing viewer's window has focus: the program counts as focused.
fn looked_at(viewers: Option<&Vec<Viewer>>) -> bool {
    viewers.is_some_and(|vs| vs.iter().any(Viewer::looks))
}

impl Core {
    /// A sleeping terminal shows its last screen, also after a restart of the core.
    pub(super) fn show_asleep(&self, st: &mut State, id: u32) {
        if asleep(st, id)
            && !st.screens.contains_key(&id)
            && let Ok(saved) = std::fs::read(self.snapshot_path(id))
            && let Some(screen) = ghostty_vt::Terminal::restore(&saved, self.history_bytes())
        {
            st.screens.insert(id, screen);
        }
    }

    /// Whether the program can get input now. Input of a person counts as activity.
    pub(super) fn takes_input(st: &mut State, id: u32, automatic: bool) -> bool {
        let Some(t) = st.reg.terminals.get_mut(&id).filter(|t| t.is_live() && !t.sleeping) else { return false };
        if !automatic {
            t.activity_ms = crate::runtime::now_ms();
        }
        true
    }

    /// Sends input of a viewer to the program. Input of a `person` is announced to the other viewers.
    pub(super) fn forward_input(
        &self,
        st: &mut State,
        id: u32,
        (conn, channel): (&Arc<Conn>, u32),
        bytes: &[u8],
        person: bool,
    ) {
        let held = person && st.gates.entry(id).or_default().note_human_input(conn, channel);
        if let Some(link) = st.link(id)
            && link.try_input(id, bytes)
            && person
            && !held
        {
            self.notify_input_elsewhere(st, id, &Arc::downgrade(conn), channel);
        }
    }

    /// Notify other opted-in streams after human input was queued to the holder.
    pub(crate) fn notify_input_elsewhere(&self, st: &State, id: u32, source: &Weak<Conn>, channel: u32) {
        for viewer in st.viewers.get(&id).into_iter().flatten() {
            if viewer.extra.input_notifications
                && !(viewer.channel == channel && Weak::ptr_eq(&Arc::downgrade(&viewer.conn), source))
            {
                viewer.conn.with(|out| out.ordered_input_elsewhere(viewer.channel));
            }
        }
    }

    /// Keeps the focus of this viewer's window. Returns whether the program learns of it: not when
    /// focus went to the window of another viewer, which may have reported it first.
    pub(super) fn focus_moved(st: &mut State, id: u32, conn: &Arc<Conn>, channel: u32, focused: bool) -> bool {
        if let Some((_, _, viewer)) = Self::viewer(st, conn, channel) {
            viewer.extra.focused = focused;
        }
        focused || !looked_at(st.viewers.get(&id))
    }

    /// What the viewers of `detach` take with them. Call it while they are still there.
    pub(super) fn leaving(st: &State, conn: &Arc<Conn>, channel: Option<u32>) -> Vec<Leaving> {
        let leaves = |v: &&Viewer| Arc::ptr_eq(&v.conn, conn) && channel.is_none_or(|c| c == v.channel);
        let left = |(&id, vs): (&u32, &Vec<Viewer>)| Leaving {
            id,
            typing_observer: vs.iter().filter(leaves).any(|v| v.extra.observer_input),
            focused: vs.iter().filter(leaves).any(Viewer::looks),
        };
        st.viewers.iter().map(left).filter(|l| l.typing_observer || l.focused).collect()
    }

    /// The viewers of `leaving` are gone. `touched` are the terminals that lost a viewer with a say
    /// in the display. Returns those whose display did not go back to the grid of their run.
    pub(super) fn left(&self, st: &mut State, leaving: Vec<Leaving>, mut touched: Vec<u32>) -> Vec<u32> {
        for Leaving { id, typing_observer, focused } in leaving {
            // The last focused viewer left: nobody looks at the program any more.
            if focused
                && !looked_at(st.viewers.get(&id))
                && st.screens.get(&id).is_some_and(|s| s.dec_mode(1004))
                && let Some(link) = st.link(id)
            {
                link.input(id, b"\x1b[O");
            }
            if typing_observer && !touched.contains(&id) {
                touched.push(id);
            }
        }
        touched.retain(|&id| !self.restore_run_size(st, id));
        touched
    }

    /// With only observers that type left (a run's own viewer), the terminal goes back to
    /// the grid its run asked for. Returns whether that applies.
    pub(super) fn restore_run_size(&self, st: &mut State, id: u32) -> bool {
        let here = st.viewers.get(&id).map_or(&[][..], |vs| vs);
        if here.iter().any(|v| !v.observe)
            || !here.iter().any(|v| v.extra.observer_input)
            || !st.screens.contains_key(&id)
        {
            return false;
        }
        let Some(size) = st.reg.terminals.get(&id).and_then(|t| t.run_size) else { return false };
        self.apply_grid(st, id, None, size);
        true
    }
}
