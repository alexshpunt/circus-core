//! Parents and children: news about a child is typed into its parent agent
//! as a marked note, only when the parent can take it and hasn't seen it.

use crate::followed::{Caller, Following, Overdue, WaitsFor};
use crate::input::{Author, Step, message};
use crate::rpc::RpcError;
use crate::runtime::{Core, State, now_ms};
use crate::terminals::{Terminal, parse_id};
use std::sync::Arc;
use std::time::Duration;

/// Work that can't happen on the thread that noticed it.
pub enum Job {
    /// Try to type pending notes into this parent.
    Notes(u32),
    /// The parent finished: end children that asked to die with it.
    Orphaned(u32),
    /// News for a parent on a core that dialed in (`desktop/t3`).
    NotesAfar(String),
}

fn parent_id(t: &Terminal) -> Option<u32> {
    t.parent.as_deref().and_then(parse_id)
}

fn says(t: &Terminal, word: &str) -> bool {
    t.is_live() && crate::status::state(t) == Some(word)
}

fn blocked(t: &Terminal) -> bool {
    says(t, "blocked")
}

/// Blocked or errored: stuck in a way it can't report itself.
fn stuck(t: &Terminal) -> bool {
    blocked(t) || says(t, "error")
}

/// Whether the parent has to hear of the child now. A followed child has more to tell than a stuck one.
fn calls_parent(t: &Terminal) -> bool {
    match t.following {
        Some(_) => crate::followed::reason(t).is_some_and(crate::followed::Reason::wakes_owner),
        None => stuck(t) || t.state == "finished",
    }
}

/// Whether the owner still has to get the reminder. It can come late, and by then the child can work again.
fn is_reminder(t: &Terminal) -> bool {
    let is_due = |following: &Following| following.reminder == crate::followed::Reminder::Due;
    t.following.as_ref().is_some_and(is_due) && t.seen < t.news && calls_parent(t)
}

/// Whether the owner of a followed child that ended is there and does not know of the end yet.
pub(crate) fn must_hear_end(st: &State, t: &Terminal) -> bool {
    let has_owner = || match parent_id(t) {
        Some(id) => st.reg.terminals.get(&id).is_some_and(|parent| parent.state != "finished"),
        None => t.parent.as_deref().is_some_and(|parent| crate::remote::called_there(st, parent).is_some()),
    };
    t.following.is_some() && t.notify && t.news > t.seen.max(t.noted) && has_owner()
}

/// For an agent whose turn began while the core put its terminal to sleep.
const CUT_TURN: &str = "<circus>Your terminal went to sleep just as your last turn began, and that cut the turn off. \
                        Nobody stopped you: go on with it.</circus>";

/// The label of the terminals that the tools of Pi open for its commands.
const PI_COMMAND: &str = "pi.shell";

/// Whether Pi runs the terminal in the background. It starts to work again by itself when such a command ends.
pub(crate) fn is_background_of_pi(t: &Terminal) -> bool {
    let label = t.labels.get(PI_COMMAND).and_then(|label| serde_json::from_str::<serde_json::Value>(label).ok());
    t.is_live() && label.is_some_and(|label| label["background"] == true)
}

/// The terminal that a program in `t` has as its own. A command of Pi works for the agent above it: the terminal of the
/// command ends with it, so nobody could answer there, and what the command started must stay.
pub(crate) fn own_id(t: &Terminal) -> u32 {
    parent_id(t).filter(|_| t.labels.contains_key(PI_COMMAND)).unwrap_or(t.id())
}

/// Where to go on after the end of the program in `t`.
pub(crate) fn hint_after_end(t: &Terminal) -> String {
    let agent = own_id(t);
    if agent == t.id() {
        return format!("circus read {}", t.address);
    }
    let agent = crate::terminals::address(agent);
    format!("it was a command of the agent in {agent}. To reach that agent: circus send {agent}")
}

/// What starts the next turn of `id`, as far as the core knows.
pub(crate) fn caller(st: &State, id: u32) -> Caller {
    let address = crate::terminals::address(id);
    let children = st.reg.terminals.values().filter(|t| t.parent.as_deref() == Some(address.as_str()));
    let tells = st.reg.terminals[&id].following.as_ref().is_some_and(|following| following.own_work);
    let own = if tells { Caller::Program } else { Caller::Nobody };
    children.map(call_of).fold(own, Caller::max)
}

/// How the child starts the next turn of its parent.
fn call_of(child: &Terminal) -> Caller {
    if !child.notify {
        return if is_background_of_pi(child) { Caller::Program } else { Caller::Nobody };
    }
    if calls_parent(child) && child.news > child.seen.max(child.noted) {
        return Caller::Helper;
    }
    match crate::followed::reason(child) {
        Some(reason) if reason.wakes_owner() => Caller::Nobody,
        Some(_) => Caller::Program,
        None if says(child, "working") => Caller::Helper,
        // A plain program, whose end is news. With `--rm` it is gone before the parent can hear of it.
        None if child.is_live() && !child.reported && (child.following.is_some() || !child.rm) => Caller::Program,
        None => Caller::Nobody,
    }
}

/// The last lines a plain program wrote, for its exit note: blanks dropped,
/// long lines cut, no control characters (the note is typed in).
fn last_lines(text: &str) -> Vec<String> {
    const LINES: usize = 20;
    const WIDTH: usize = 300;
    let mut lines: Vec<String> = text
        .lines()
        .rev()
        .map(|l| l.chars().filter(|c| !c.is_control() || *c == '\t').take(WIDTH).collect::<String>())
        .filter(|l| !l.trim().is_empty())
        .take(LINES)
        .collect();
    lines.reverse();
    lines
}

/// A parent can take a note: a live agent with current status, not on a dialog
/// (typing could answer it), with a program to type into. Never relies on the
/// sticky `reported` flag, which stays true after an agent exits back to a shell.
pub(crate) fn can_take_note(t: &Terminal) -> bool {
    t.is_live() && t.status.is_some() && !blocked(t) && t.check_program().is_ok()
}

/// A queued remote note for a local parent terminal.
/// Retained in `State.afar_notes` until delivered or pruned so total queued + in-flight
/// notes stay bounded at `MAX_AFAR_NOTES_PER_PARENT`.
#[derive(Clone)]
pub struct AfarNote {
    pub seq: u64,
    pub text: String,
    pub grant: String,
    pub(crate) peer: Option<crate::network::Peer>,
}

/// How many terminals can be between a command and its agent.
pub(crate) const MAX_DEPTH: usize = 8;

/// The name of a script as a sender. It must not look like the address of an agent or end the tag.
pub fn sender(name: &str) -> Result<String, String> {
    if name.trim().is_empty() || name.contains(['"', '<', '>']) || name.contains(char::is_control) {
        return Err("a sender needs a name without quotes, < and >".into());
    }
    let first = name.split_whitespace().next().unwrap_or_default();
    if parse_id(first.rsplit('/').next().unwrap_or_default()).is_some() {
        return Err(format!("{first} is the address of a terminal, not the name of a script"));
    }
    Ok(name.to_owned())
}

/// `t7 reviewer`: address, then name or template.
pub fn who(t: &Terminal) -> String {
    match t.name.as_ref().or(t.template.as_ref()) {
        Some(name) => format!("{} {name}", t.address),
        None => t.address.clone(),
    }
}

/// Keeps the trailing lines that fit in `budget` bytes (trimming from the front
/// so the final diagnostic survives). If even the last line alone exceeds `budget`,
/// keeps its valid UTF-8 suffix.
fn fit_tail_lines(lines: &[String], budget: usize) -> Vec<&str> {
    if lines.is_empty() || budget == 0 {
        return Vec::new();
    }
    let mut kept = Vec::new();
    let mut used = 0usize;
    for line in lines.iter().rev() {
        let sep = usize::from(!kept.is_empty());
        if used + sep + line.len() <= budget {
            kept.push(line.as_str());
            used += sep + line.len();
        } else {
            if kept.is_empty() {
                let mut start = line.len().saturating_sub(budget);
                while start < line.len() && !line.is_char_boundary(start) {
                    start += 1;
                }
                if start < line.len() {
                    kept.push(&line[start..]);
                }
            }
            break;
        }
    }
    kept.reverse();
    kept
}

/// What a child can't say itself: it is blocked, it hit an error, or it is
/// gone. Everything else it reports with circus send. `address`: the child as
/// its parent calls it (`rohan/t7` from another machine). `last`: the last
/// lines of a plain program that ended, shown before where to read more.
fn note(t: &Terminal, address: &str, last: &[String], max_bytes: Option<usize>) -> String {
    let status = crate::status::active(t);
    // The status of a stuck child and the exit code say more than the reason.
    let stopped = crate::followed::reason(t).filter(|reason| match reason {
        crate::followed::Reason::Exited => false,
        crate::followed::Reason::WithUser => true,
        _ => !stuck(t),
    });
    let (what, look) = if let Some(reason) = stopped {
        (reason.text().to_string(), "See")
    } else if blocked(t) {
        let kind = status.and_then(|s| s.kind.as_deref()).unwrap_or("waiting");
        (format!("is blocked ({kind})"), "See")
    } else if stuck(t) {
        match status.and_then(|s| s.msg.lines().next()).map(|m| m.trim_end_matches('.')).filter(|m| !m.is_empty()) {
            Some(msg) => (format!("hit an error: {}", msg.chars().take(200).collect::<String>()), "See"),
            None => ("hit an error".into(), "See"),
        }
    } else {
        let how = match (t.exit_code, t.signal) {
            (Some(code), _) => format!("exit {code}"),
            (_, Some(sig)) => format!("signal {sig}"),
            _ => t.reason.clone().unwrap_or_else(|| "ended".into()),
        };
        (format!("exited ({how})"), "Read")
    };
    let name = t.name.as_ref().or(t.template.as_ref()).map(|n| format!(" {n}")).unwrap_or_default();
    let still = if is_reminder(t) { "still waits for you: it " } else { "" };
    let head = format!("<circus>{address}{name} {still}{what}");
    let label = if t.following.is_some() { "Its answer" } else { "Last lines" };
    let tail = format!("{look}: circus read {address}</circus>");
    let kept: Vec<&str> = match max_bytes {
        Some(limit) => {
            let overhead = head.len() + format!(". {label}:\n\n").len() + tail.len();
            fit_tail_lines(last, limit.saturating_sub(overhead))
        }
        None => last.iter().map(String::as_str).collect(),
    };
    if kept.is_empty() { format!("{head}. {tail}") } else { format!("{head}. {label}:\n{}\n{tail}", kept.join("\n")) }
}

impl Core {
    /// The note about child `id`, called `address` by its parent.
    fn note_for(&self, st: &State, id: u32, address: &str, max_bytes: Option<usize>) -> String {
        let t = &st.reg.terminals[&id];
        // Any end the parent hasn't seen is news, a success too: a background
        // build that worked is what it waits to hear. A plain program's shows its last lines.
        let last = match &t.following {
            // The owner has the answer already.
            Some(Following { told_ms: Some(_), .. }) => Vec::new(),
            Some(Following { stop: Some(stop), .. }) => crate::followed::shown_answer(&stop.answer),
            _ if t.state == "finished" && !t.reported => last_lines(&self.screen_text(st, id).unwrap_or_default()),
            _ => Vec::new(),
        };
        note(t, address, &last, max_bytes)
    }

    /// Something notable happened to `id` (a turn ended, it got stuck, it exited).
    pub fn news(&self, st: &mut State, id: u32) {
        let Some(t) = st.reg.terminals.get_mut(&id) else { return };
        t.news += 1;
        if let Some(following) = &mut t.following {
            following.reminder = Default::default();
        }
        // A message of a followed child can be about anything, so its owner hears of the stop too.
        if std::mem::take(&mut t.told_parent) && t.following.is_none() && !stuck(t) && t.is_live() {
            t.seen = t.news; // a turn that ended after reporting to the parent
        }
        match (parent_id(t), &t.parent) {
            (Some(p), _) if t.notify => drop(self.jobs.send(Job::Notes(p))),
            (None, Some(afar)) if t.notify => {
                let parent = afar.clone();
                drop(self.jobs.send(Job::NotesAfar(crate::remote::stable_address(st, &parent))));
            }
            _ => {}
        }
    }

    /// An ordinary child tells its parent nothing about a wake that failed.
    pub fn wake_failed_news(&self, st: &mut State, id: u32) {
        if st.reg.terminals.get(&id).is_some_and(|t| t.following.is_some()) {
            self.news(st, id);
        }
    }

    /// The caller looked at `id`; if it is the parent, that news is seen.
    pub fn saw(&self, caller: Option<&str>, id: u32) {
        let caller = self.looker(caller.map(str::to_owned), id);
        let mut st = self.lock();
        let caller = caller.map(|c| crate::remote::display_address(&st, &c));
        if let Some(t) = st.reg.terminals.get_mut(&id)
            && caller.is_some()
            && t.parent == caller
            && t.seen < t.news
        {
            t.seen = t.news;
            t.seen_ms = Some(now_ms());
            self.save_facts(&st, [id]);
        }
    }

    /// The agent that calls. It can run its commands in terminals of their own, below its terminal.
    pub fn speaker(&self, caller: Option<&str>) -> Option<String> {
        let st = self.lock();
        let mut next = caller.and_then(parse_id);
        for _ in 0..MAX_DEPTH {
            let Some(terminal) = next.and_then(|id| st.reg.terminals.get(&id)) else { break };
            if terminal.reported {
                return Some(terminal.address.clone());
            }
            next = terminal.parent.as_deref().and_then(parse_id);
        }
        caller.map(str::to_owned)
    }

    /// Who looks at `id`: its parent, also when that agent runs the command in a terminal below its own.
    pub fn looker(&self, caller: Option<String>, id: u32) -> Option<String> {
        let speaker = self.speaker(caller.as_deref());
        let is_parent = speaker.is_some() && self.lock().reg.terminals.get(&id).is_some_and(|t| t.parent == speaker);
        if is_parent { speaker } else { caller }
    }

    /// Text from the agent `from` (a caller address) to the agent `to`, wrapped in
    /// a tag that says who sent it. As is when either isn't an agent: a person,
    /// a shell, a dialog. A script can give its `name` instead. `reach`: also say how to answer (a worker's first
    /// message).
    pub fn tagged(&self, from: Option<&str>, name: Option<&str>, to: u32, text: &str, reach: bool) -> String {
        // `notes = false`: nothing circus adds on its own, tags included.
        if !self.notes_on() {
            return text.to_string();
        }
        let st = self.lock();
        let sender = from.and_then(parse_id).filter(|f| *f != to).and_then(|f| st.reg.terminals.get(&f));
        let target = st.reg.terminals.get(&to);
        // A child on another machine calling back (`rohan/t7`), not a shell there (`rohan/ppid:12`).
        if let Some(afar) = from.filter(|f| f.rsplit_once('/').is_some_and(|(_, local)| parse_id(local).is_some()))
            && target.is_some_and(|t| t.status.is_some())
        {
            let afar = crate::remote::display_address(&st, afar);
            return format!("<circus from=\"{afar}\">{text}</circus>");
        }
        match sender.filter(|s| s.reported && target.is_some_and(|t| t.reported)) {
            Some(s) if reach => {
                format!(
                    "<circus from=\"{}\" reach=\"circus send {} when done or stuck\">{text}</circus>",
                    who(s),
                    s.address
                )
            }
            Some(s) => format!("<circus from=\"{}\">{text}</circus>", who(s)),
            None => match name.filter(|_| target.is_some_and(|t| t.status.is_some())) {
                Some(name) => format!("<circus from=\"{name}\">{text}</circus>"),
                None => text.to_string(),
            },
        }
    }

    /// Children of `parent` that are stuck or gone with news it hasn't seen,
    /// been told, or isn't already waiting for.
    fn unseen(&self, st: &State, address: &str) -> Vec<u32> {
        let key = crate::remote::stable_address(st, address);
        st.reg
            .terminals
            .values()
            .filter(|t| t.parent.as_deref() == Some(address) && t.notify)
            .filter(|t| (t.news > t.seen.max(t.noted) || is_reminder(t)) && calls_parent(t))
            .filter(|t| !st.waited_removals.contains(&t.id()) && !st.waiting.contains_key(&(key.clone(), t.id())))
            .map(Terminal::id)
            .collect()
    }

    /// Stops of followed children that need nothing from `parent`. They go along with what it gets anyway.
    fn quiet(&self, st: &State, address: &str) -> Vec<u32> {
        st.reg
            .terminals
            .values()
            .filter(|t| t.parent.as_deref() == Some(address) && t.notify && t.following.is_some())
            .filter(|t| t.news > t.seen.max(t.noted) && !calls_parent(t) && crate::followed::reason(t).is_some())
            .map(Terminal::id)
            .collect()
    }

    /// The quiet stops for `parent` as notes, with the news that they tell, for a message that it gets now.
    pub fn quiet_stops(&self, parent: u32) -> (Vec<String>, Vec<(u32, u64)>) {
        let st = self.lock();
        let quiet = self.quiet(&st, &crate::terminals::address(parent)).into_iter();
        quiet
            .map(|id| {
                let child = &st.reg.terminals[&id];
                (self.note_for(&st, id, &child.address, None), (id, child.news))
            })
            .unzip()
    }

    /// The parent knows this news of its children now.
    pub fn mark_told(&self, told: &[(u32, u64)]) {
        let now = now_ms();
        let mut st = self.lock();
        for (id, news) in told {
            if let Some(t) = st.reg.terminals.get_mut(id) {
                t.noted = t.noted.max(*news);
                let was_reminder = is_reminder(t);
                if let Some(following) = &mut t.following {
                    following.told_ms = Some(now);
                    if was_reminder {
                        following.reminder = crate::followed::Reminder::Sent;
                    }
                }
            }
        }
        self.save_facts(&st, told.iter().map(|(id, _)| *id));
        for (id, _) in told {
            self.remove_if_done(&mut st, *id);
        }
    }

    /// Reminds each owner once about a child that it left alone.
    fn remind(&self, limit: Duration) {
        let now = now_ms();
        let mut st = self.lock();
        let forgotten = |t: &&mut Terminal| t.notify && crate::followed::is_forgotten(t, now, limit);
        let mut reminded = Vec::new();
        for t in st.reg.terminals.values_mut().filter(forgotten) {
            let job = match (parent_id(t), &t.parent) {
                (Some(owner), _) => Job::Notes(owner),
                (None, Some(owner)) => Job::NotesAfar(owner.clone()),
                (None, None) => continue,
            };
            if let Some(following) = &mut t.following {
                following.reminder = crate::followed::Reminder::Due;
            }
            reminded.push(t.id());
            let _ = self.jobs.send(job);
        }
        self.save_facts(&st, reminded);
    }

    /// Tells each owner about a child that waits for its own work in vain or for too long.
    fn end_waits(&self, limit: Duration) {
        let now = now_ms();
        let mut st = self.lock();
        let followed: Vec<u32> =
            st.reg.terminals.values().filter(|t| t.following.is_some()).map(Terminal::id).collect();
        let mut told = Vec::new();
        for id in followed {
            let caller = caller(&st, id);
            let t = st.reg.terminals.get_mut(&id).expect("listed");
            let Some(overdue) = crate::followed::overdue(t, caller, now, limit) else { continue };
            let following = t.following.as_mut().expect("followed");
            match overdue {
                Overdue::Long => following.waits_long = true,
                Overdue::Lost => {
                    if let Some(stop) = &mut following.stop {
                        stop.waits_for = WaitsFor::Nothing;
                    }
                }
            }
            self.news(&mut st, id);
            told.push(id);
        }
        self.save_facts(&st, told);
    }

    /// Reminds owners for as long as the core runs.
    pub async fn run_reminders(self: Arc<Self>) {
        let limit = crate::followed::remind_after();
        let mut look = tokio::time::interval((limit / 20).max(Duration::from_millis(50)));
        loop {
            look.tick().await;
            self.end_waits(limit);
            self.remind(limit);
        }
    }

    /// Runs jobs for as long as the core runs.
    pub async fn run_jobs(self: Arc<Self>, mut jobs: tokio::sync::mpsc::UnboundedReceiver<Job>) {
        while let Some(job) = jobs.recv().await {
            match job {
                Job::Notes(parent) => {
                    let start = self.lock().note_tasks.insert(parent);
                    if start {
                        tokio::spawn(self.clone().deliver_notes(parent));
                    }
                }
                Job::NotesAfar(parent) => {
                    let mut st = self.lock();
                    let parent = crate::remote::display_address(&st, &parent);
                    let Some((called, network)) = crate::remote::called_there(&st, &parent) else { continue };
                    let kids = self.unseen(&st, &parent);
                    if kids.is_empty() {
                        continue;
                    }
                    let notes: Vec<String> = kids
                        .iter()
                        .map(|id| {
                            self.note_for(
                                &st,
                                *id,
                                &format!("{called}/{}", crate::terminals::address(*id)),
                                network.then_some(crate::remote::MAX_AFAR_NOTE_BYTES),
                            )
                        })
                        .collect();
                    crate::remote::tell_peer(&self, &mut st, &parent, &notes);
                    let told: Vec<_> = kids.iter().map(|id| (*id, st.reg.terminals[id].news)).collect();
                    drop(st);
                    self.mark_told(&told);
                }
                Job::Orphaned(parent) => {
                    let address = crate::terminals::address(parent);
                    let kids: Vec<u32> = self
                        .lock()
                        .reg
                        .terminals
                        .values()
                        .filter(|t| {
                            t.state != "finished" && t.die_with_parent && t.parent.as_deref() == Some(address.as_str())
                        })
                        .map(Terminal::id)
                        .collect();
                    for id in kids {
                        let core = self.clone();
                        tokio::spawn(async move {
                            loop {
                                let live = {
                                    let mut st = core.lock();
                                    let Some(t) = st.reg.terminals.get(&id) else { return };
                                    if t.sleeping || t.state == "waking" {
                                        None
                                    } else if t.state == "asleep" {
                                        core.record_finish(
                                            &mut st,
                                            id,
                                            crate::holder_proto::Exit { code: None, signal: None },
                                            "killed",
                                        );
                                        core.save(&st);
                                        core.changed.notify_waiters();
                                        return;
                                    } else if t.is_live() {
                                        st.killing.insert(id);
                                        Some(true)
                                    } else {
                                        return;
                                    }
                                };
                                if live == Some(true) {
                                    core.kill(&[id]).await;
                                    return;
                                }
                                core.wait_for(Duration::from_secs(60), |st| {
                                    st.reg.terminals.get(&id).is_none_or(|t| !t.sleeping && t.state != "waking")
                                })
                                .await;
                            }
                        });
                    }
                }
            }
        }
    }

    fn notes_on(&self) -> bool {
        crate::config::load(&self.paths.config).map(|c| c.notes.unwrap_or(true)).unwrap_or(true)
    }

    /// Types notes into `parent` whenever it can take them, until there are none. Wakes it for them if it sleeps.
    async fn deliver_notes(self: Arc<Self>, parent: u32) {
        let enabled = self.notes_on();
        loop {
            let ready = |st: &State| {
                let parent = st.reg.terminals.get(&parent);
                parent.is_none_or(|t| matches!(t.state.as_str(), "finished" | "asleep") || can_take_note(t))
            };
            while !self.wait_for(Duration::from_secs(60), ready).await {}
            let alive = self.lock().reg.terminals.get(&parent).is_some_and(|t| t.state != "finished");
            if !alive || !enabled {
                break;
            }
            let sleeps = |st: &State| st.reg.terminals.get(&parent).is_some_and(|t| t.state == "asleep");
            let must_wake = {
                let mut st = self.lock();
                if sleeps(&st) && !self.has_notes(&st, parent) {
                    st.note_tasks.remove(&parent);
                    return;
                }
                sleeps(&st)
            };
            if must_wake {
                if self.wake_for_send(parent).await.is_err() {
                    let mut st = self.lock();
                    if sleeps(&st) {
                        // The next note tries it again, and each wake starts this task.
                        st.note_tasks.remove(&parent);
                        return;
                    }
                }
                continue;
            }
            match self.type_note(parent).await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(_) => continue, // it got busy while we waited for quiet: try again
            }
            let mut st = self.lock();
            if !self.has_notes(&st, parent) {
                st.note_tasks.remove(&parent);
                return;
            }
        }
        let mut st = self.lock();
        st.note_tasks.remove(&parent);
        st.cut_turns.remove(&parent);
    }

    fn has_notes(&self, st: &State, parent: u32) -> bool {
        !self.unseen(st, &crate::terminals::address(parent)).is_empty()
            || st.afar_notes.contains_key(&parent)
            || st.cut_turns.contains(&parent)
    }

    /// One batch of notes, built at typing time so stale news is dropped.
    /// Keeps pending remote notes in `State.afar_notes` until delivered so the per-parent
    /// cap covers in-flight retries, and drops notes whose sender peer has ended.
    async fn type_note(&self, parent: u32) -> Result<bool, RpcError> {
        let quiet = crate::config::delivery(&self.paths.config).notes_quiet.unwrap_or_else(crate::input::quiet);
        let typed = self
            .type_in(parent, quiet, true, |st, t| {
                if !can_take_note(t) {
                    return Err(RpcError::new("busy", "the parent got busy", ""));
                }
                let address = crate::terminals::address(parent);
                let mut kids = self.unseen(st, &address);
                if !kids.is_empty() {
                    kids.extend(self.quiet(st, &address));
                }
                let is_cut = st.cut_turns.contains(&parent);
                let mut text: Vec<String> = is_cut.then(|| CUT_TURN.to_owned()).into_iter().collect();
                text.extend(kids.iter().map(|id| self.note_for(st, *id, &st.reg.terminals[id].address, None)));
                let mut delivered_seqs = Vec::new();
                let mut stale_seqs = Vec::new();
                if let Some(notes) = st.afar_notes.get(&parent) {
                    for note in notes {
                        if !t.afar.contains(&note.grant)
                            || note.peer.as_ref().is_some_and(crate::network::Peer::is_ended)
                        {
                            stale_seqs.push(note.seq);
                            continue;
                        }
                        text.push(note.text.clone());
                        delivered_seqs.push(note.seq);
                    }
                }
                if text.is_empty() {
                    return Ok(((Vec::new(), is_cut, delivered_seqs, stale_seqs), Vec::new()));
                }
                let told = kids.iter().map(|id| (*id, st.reg.terminals[id].news)).collect();
                let bracketed = st.screens.get(&parent).is_some_and(|s| s.dec_mode(2004));
                let steps = vec![
                    Step::Write(message(t, bracketed, &text.join("\n"), Author::Core)),
                    Step::Pause(crate::input::PASTE_GAP),
                    Step::Write(b"\r".to_vec()),
                ];
                Ok(((told, is_cut, delivered_seqs, stale_seqs), steps))
            })
            .await;
        let (told, is_cut, delivered_seqs, stale_seqs) = match typed {
            Ok(out) => out,
            Err(e) => {
                {
                    let mut st = self.lock();
                    let afar = st.reg.terminals.get(&parent).map(|t| t.afar.clone());
                    if let Some(queue) = st.afar_notes.get_mut(&parent) {
                        match afar {
                            Some(afar) => queue.retain(|n| {
                                afar.contains(&n.grant) && !n.peer.as_ref().is_some_and(crate::network::Peer::is_ended)
                            }),
                            None => queue.clear(),
                        }
                        if queue.is_empty() {
                            st.afar_notes.remove(&parent);
                        }
                    }
                }
                if e.kind == "busy" {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                return Err(e);
            }
        };
        let sent_afar = !delivered_seqs.is_empty();
        let mut st = self.lock();
        if is_cut {
            st.cut_turns.remove(&parent);
        }
        if (!delivered_seqs.is_empty() || !stale_seqs.is_empty())
            && let Some(queue) = st.afar_notes.get_mut(&parent)
        {
            queue.retain(|n| !delivered_seqs.contains(&n.seq) && !stale_seqs.contains(&n.seq));
            if queue.is_empty() {
                st.afar_notes.remove(&parent);
            }
        }
        drop(st);
        self.mark_told(&told);
        Ok(!told.is_empty() || sent_afar || is_cut)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminals::{NewTerminal, Registry};

    #[test]
    fn a_script_cannot_look_like_an_agent() {
        assert_eq!(sender("nightly build").as_deref(), Ok("nightly build"));
        for name in ["", " ", "t7", "t7 boss", "vps/t7 boss", "a\"b", "<circus>", "a\nb"] {
            assert!(sender(name).is_err(), "{name:?}");
        }
    }

    #[test]
    fn notes_say_what_happened_and_where_to_look() {
        let mut r = Registry::default();
        let id = r
            .create(NewTerminal { name: Some("reviewer".into()), argv: vec!["x".into()], ..Default::default() }, 0)
            .unwrap();
        let t = r.terminals.get_mut(&id).unwrap();
        t.turn = 2;
        t.status = Some(crate::status::Status {
            state: "done".into(),
            kind: None,
            progress: None,
            app: String::new(),
            title: String::new(),
            msg: String::new(),
        });
        t.status.as_mut().unwrap().state = "blocked".into();
        t.status.as_mut().unwrap().kind = Some("permission".into());
        assert_eq!(
            note(t, "t1", &[], None),
            "<circus>t1 reviewer is blocked (permission). See: circus read t1</circus>"
        );
        t.status.as_mut().unwrap().state = "error".into();
        t.status.as_mut().unwrap().msg = format!("rate limited\n{}", "x".repeat(500));
        assert_eq!(
            note(t, "t1", &[], None),
            "<circus>t1 reviewer hit an error: rate limited. See: circus read t1</circus>",
            "its first line"
        );
        t.status.as_mut().unwrap().msg.clear();
        assert_eq!(note(t, "t1", &[], None), "<circus>t1 reviewer hit an error. See: circus read t1</circus>");
        r.finish(id, Some(3), None, "exited", 1);
        assert_eq!(
            note(&r.terminals[&id], "vps/t1", &[], Some(crate::remote::MAX_AFAR_NOTE_BYTES)),
            "<circus>vps/t1 reviewer exited (exit 3). Read: circus read vps/t1</circus>"
        );
        let last = last_lines("a\n\n  \nb\x1b[201~\tc\n");
        assert_eq!(last, ["a", "b[201~\tc"], "blanks and control characters dropped");
        assert_eq!(
            note(&r.terminals[&id], "t1", &last, None),
            "<circus>t1 reviewer exited (exit 3). Last lines:\na\nb[201~\tc\nRead: circus read t1</circus>"
        );
    }

    #[test]
    fn long_exit_note_trims_output_from_front_and_keeps_identity_diagnostic_and_read_hint() {
        let mut r = Registry::default();
        let id = r.create(NewTerminal { argv: vec!["sh".into()], ..Default::default() }, 0).unwrap();
        r.finish(id, Some(1), None, "exited", 1);
        let mut lines: Vec<String> = (1..=20).map(|i| format!("early-{i:02}: {}", "x".repeat(240))).collect();
        lines.push("FINAL DIAGNOSTIC: build failed at main.rs:42".into());
        // Local parent (`None`): keeps all lines under existing line-count/width limits without 4 KiB trimming.
        let local = note(&r.terminals[&id], "t1", &lines, None);
        assert!(local.len() > crate::remote::MAX_AFAR_NOTE_BYTES);
        assert!(local.contains("early-01:"));
        assert!(local.contains("FINAL DIAGNOSTIC: build failed at main.rs:42"));

        // Remote parent (`Some(MAX_AFAR_NOTE_BYTES)`): trims from the front so identity, diagnostic, and read hint fit.
        let rendered = note(&r.terminals[&id], "vps/t1", &lines, Some(crate::remote::MAX_AFAR_NOTE_BYTES));
        assert!(rendered.len() <= crate::remote::MAX_AFAR_NOTE_BYTES, "len={}", rendered.len());
        assert!(rendered.starts_with("<circus>vps/t1 exited (exit 1). Last lines:\n"));
        assert!(rendered.contains("FINAL DIAGNOSTIC: build failed at main.rs:42"));
        assert!(rendered.ends_with("\nRead: circus read vps/t1</circus>"));
        assert!(!rendered.contains("early-01:"), "earliest lines should be trimmed from the front");

        // Even a single oversized multibyte line keeps its valid UTF-8 suffix plus identity and read hint.
        let huge_single = vec![format!("{}TAIL_OK", "é".repeat(3000))];
        let rendered_huge = note(&r.terminals[&id], "vps/t1", &huge_single, Some(crate::remote::MAX_AFAR_NOTE_BYTES));
        assert!(rendered_huge.len() <= crate::remote::MAX_AFAR_NOTE_BYTES);
        assert!(rendered_huge.contains("TAIL_OK"));
        assert!(rendered_huge.ends_with("\nRead: circus read vps/t1</circus>"));
    }

    #[test]
    fn a_kept_parent_without_a_program_takes_no_note_until_it_has_one() {
        let mut r = Registry::default();
        let id = r.create(NewTerminal { argv: vec!["x".into()], keep: true, ..Default::default() }, 0).unwrap();
        let idle = crate::status::Status {
            state: "idle".into(),
            kind: None,
            progress: None,
            app: String::new(),
            title: String::new(),
            msg: String::new(),
        };
        let t = r.terminals.get_mut(&id).unwrap();
        t.reported = true;
        t.pid = Some(42);
        // Sticky `reported` without a live status (agent exited back to shell) must NOT take notes.
        assert!(!can_take_note(t));
        t.status = Some(idle.clone());
        assert!(can_take_note(t));
        for reason in ["signaled", "spawn_pending"] {
            t.pid = None;
            t.reason = Some(reason.into());
            assert!(!can_take_note(t), "{reason}: typing would fail, and the delivery loop would retry at once");
        }
        t.pid = Some(43);
        t.reason = None;
        t.reported = false; // a fresh shell, as recovery leaves it
        t.status = None;
        assert!(!can_take_note(t));
        t.reported = true;
        t.status = Some(idle);
        assert!(can_take_note(t), "its new program reported");
    }
}
