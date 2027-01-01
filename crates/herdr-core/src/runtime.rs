//! The core's live side: its link to the holder, one parsed screen per live
//! terminal, adoption after a restart, and what happens when a program ends.

use crate::api::CoreInfo;
use crate::holder_proto::{self as proto, Exit, Goodbye};
use crate::paths::Paths;
use crate::paths::{read_state, write_atomic};
use crate::platform::{self, Stream as UnixStream, signal};
use crate::relay::Relay;
use crate::terminals::Registry;
use crate::viewers::Viewer;
use ghostty_vt::Terminal as Screen;
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::{Notify, oneshot};

mod documents;
mod exit_fallback;
pub(crate) use exit_fallback::await_fallback;
mod finish;
mod holder_adoption;
mod holder_log;
mod holders;
mod persistence;
mod recovery;
mod registry_store;
use persistence::RegistryWriter;
use registry_store::{RegistryStore, TerminalFacts};

pub struct Core {
    pub info: CoreInfo,
    pub(crate) network: Mutex<Option<Arc<crate::network::Network>>>,
    pub(crate) network_enrollment: crate::network::Enrollment,
    pub(crate) network_login: crate::network::LoginFlow,
    pub login_session: Option<platform::LoginSession>,
    pub started: Instant,
    pub stop: Notify,
    pub(crate) rpc_stats: crate::rpc_stats::Stats,
    /// Set by `server.restart`: on stop, hand over instead of ending programs.
    pub restart: std::sync::atomic::AtomicBool,
    pub paths: Paths,
    pub state: Mutex<State>,
    /// Woken on every lifecycle change; waiters re-check what they need.
    pub changed: Notify,
    /// Work for the runtime that the holder thread can't do itself.
    pub jobs: tokio::sync::mpsc::UnboundedSender<crate::notes::Job>,
    pub jobs_rx: Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<crate::notes::Job>>>,
    /// Sweeps of lost terminals in flight: stop and restart wait for them.
    pub(crate) sweeps: Arc<std::sync::atomic::AtomicUsize>,
    /// Holder startup and goodbye cannot cross, or a stop could leave a new holder behind.
    holder_start: Mutex<()>,
    /// Accessed under the state lock, in the same order as registry submissions.
    deferred_facts: Mutex<DeferredFacts>,
    save_due: Notify,
    pub(crate) image_due: Notify,
    registry_writer: RegistryWriter,
}

#[derive(Default)]
struct DeferredFacts {
    ids: HashSet<u32>,
    deadline: Option<tokio::time::Instant>,
}

pub(crate) type WakeResult = Result<crate::terminals::Terminal, crate::rpc::RpcError>;
pub(crate) type WakeReceiver = tokio::sync::watch::Receiver<Option<WakeResult>>;

#[derive(Default)]
pub struct State {
    pub reg: Registry,
    pub(crate) docs: documents::Documents,
    pub screens: HashMap<u32, Screen>,
    pub relays: HashMap<u32, Relay>,
    /// One deadline per terminal; image streams replace it instead of spawning timers.
    pub image_deadlines: HashMap<u32, (u64, tokio::time::Instant)>,
    pub viewers: HashMap<u32, Vec<Viewer>>,
    pub events: crate::events::Events,
    pub gates: HashMap<u32, crate::input::Gate>,
    pub queues: HashMap<u32, Arc<tokio::sync::Mutex<()>>>,
    pub sends: HashMap<u32, Arc<tokio::sync::Mutex<()>>>,
    pub foreground: HashMap<u32, Vec<oneshot::Sender<i32>>>,
    pub process_requests: HashMap<String, oneshot::Sender<proto::ProcessReply>>,
    fallback_requests: HashMap<String, exit_fallback::Pending>,
    /// Waits matching output: they get every byte viewers get.
    pub output_watch: HashMap<u32, Vec<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>>,
    /// The turn of each caller's last send to a terminal, until a bare wait reports it.
    pub last_send: HashMap<(String, u32), u64>,
    /// Waits in progress by (caller, terminal): a parent waiting needs no note.
    pub waiting: HashMap<(String, u32), usize>,
    /// Waited runs and kills that hold a `--rm` terminal until they have its result.
    pub waited_removals: HashSet<u32>,
    /// Of those, the runs whose caller may still come back after the core restarted.
    pub unclaimed_runs: HashSet<u32>,
    /// What each terminal printed since the core restarted, while callers may still come back.
    pub since_restart: Option<HashMap<u32, Vec<u8>>>,
    /// A message was typed into this agent while it worked (so it sits in its
    /// queue) and no wait of its has returned since: who sent it.
    pub messages: HashMap<u32, Option<String>>,
    /// Parents with a note delivery running.
    pub note_tasks: HashSet<u32>,
    /// When each terminal last printed anything, and how many times.
    pub last_output: HashMap<u32, Instant>,
    pub output_seq: HashMap<u32, u64>,
    /// Terminals a read is scrolling right now (viewers paused).
    pub stitching: HashSet<u32>,
    /// The last stitched read per terminal, good while it prints nothing:
    /// (output count after it, what it captured).
    pub stitched: HashMap<u32, (u64, crate::stitch::Capture)>,
    /// Every holder we talk to: one of our build takes new terminals, older ones drain.
    pub holders: Vec<Link>,
    pub pending: HashMap<u32, oneshot::Sender<Result<crate::terminals::Terminal, String>>>,
    pub killing: HashSet<u32>,
    /// Sleep transitions being completed by background tasks.
    pub(crate) sleep_ops: HashSet<u32>,
    /// A wake's spawn acknowledgement belongs to every caller, even if it exits immediately.
    pub(crate) wake_ops: HashMap<u32, tokio::sync::watch::Sender<Option<WakeResult>>>,
    pub stopping: bool,
    pub machines: Vec<crate::machines::Machine>,
    /// The line to each machine, by its core id, and the task keeping it up.
    pub lines: HashMap<String, crate::remote::LineState>,
    pub line_tasks: HashMap<String, tokio::task::AbortHandle>,
    /// Viewers here on terminals there, by (connection, channel here).
    pub relayed: HashMap<(usize, u32), crate::remote::Relayed>,
    /// Cores that dialed in, by id (kept), and the line to each while connected.
    pub peers: std::collections::BTreeMap<String, crate::remote::Peer>,
    pub peer_lines: HashMap<String, (Arc<crate::wire::Conn>, Arc<crate::remote::Line>)>,
    /// Notes from other machines for parents here, until typed.
    pub afar_notes: HashMap<u32, Vec<crate::notes::AfarNote>>,
    /// Monotonic sequence number for queued `afar_notes`.
    pub next_note_seq: u64,
    /// Active network id, mirrored here so state-locked paths never acquire `core.network`.
    pub network_id: Option<[u8; 32]>,
    /// Provisional callback grants: (parent, machine) -> (runs pending, keep after failure).
    pub afar_runs: HashMap<(u32, String), (usize, bool)>,
    /// What a machine must hear once its line is back (a parent here finished).
    pub machine_outbox: HashMap<String, Vec<serde_json::Value>>,
    /// When each holder was last reconnected to after our reading of it failed.
    pub relinked: HashMap<String, Instant>,
    /// Failed relinks still own programs; explicit stop must tell them to exit.
    pub disconnected: HashMap<String, PathBuf>,
    /// Each connected machine's terminals as seen from here, kept current by
    /// its events: machine id -> address (`rohan/t7`) -> record.
    pub mirrors: HashMap<String, std::collections::BTreeMap<String, serde_json::Value>>,
    /// Approximate retained JSON bytes per machine mirror (capped per machine).
    pub mirror_bytes: HashMap<String, usize>,
    /// Puts arriving in pieces from other cores, by transfer handle.
    pub puts: HashMap<String, crate::put::Transfer>,
}

pub struct Link {
    /// Frames for the holder, written by their own thread: the core never
    /// blocks on the socket while holding its lock (the holder writes to us
    /// under its own lock; both waiting would freeze the session).
    writer: mpsc::Sender<Vec<u8>>,
    pub pid: u32,
    pub instance: String,
    /// Same build as this core: new terminals go here.
    pub current: bool,
    pub(crate) exit_fallback: bool,
    exit_fallback_ready: bool,
    bye: mpsc::Sender<()>,
    bye_rx: Option<mpsc::Receiver<()>>,
}

impl State {
    /// The holder that runs terminal `id`.
    pub fn link(&self, id: u32) -> Option<&Link> {
        let instance = self.reg.terminals.get(&id)?.holder.as_deref()?;
        self.holders.iter().find(|l| l.instance == instance)
    }

    /// The holder new terminals go to.
    pub fn current(&self) -> Option<&Link> {
        self.holders.iter().find(|l| l.current)
    }
}

impl Link {
    pub fn send(&self, frame: &[u8]) {
        let _ = self.writer.send(frame.to_vec());
    }

    pub fn input(&self, id: u32, bytes: &[u8]) {
        self.try_input(id, bytes);
    }

    /// True only when a nonempty input frame was queued for the holder.
    pub(crate) fn try_input(&self, id: u32, bytes: &[u8]) -> bool {
        !bytes.is_empty() && self.writer.send(proto::frame(proto::INPUT, id, bytes)).is_ok()
    }
}

#[cfg(debug_assertions)]
thread_local! {
    static STATE_LOCK_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Returns `true` if the current thread currently holds `Core`'s state lock.
/// Used by debug assertions to enforce the global `network.view` -> `core.state` lock order.
pub(crate) fn holding_state_lock() -> bool {
    #[cfg(debug_assertions)]
    {
        STATE_LOCK_DEPTH.with(|depth| depth.get() > 0)
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

/// Guard for `Core.state` that tracks lock nesting in debug builds to catch lock-order inversions.
pub struct StateGuard<'a>(MutexGuard<'a, State>);

impl std::ops::Deref for StateGuard<'_> {
    type Target = State;
    fn deref(&self) -> &State {
        &self.0
    }
}

impl std::ops::DerefMut for StateGuard<'_> {
    fn deref_mut(&mut self) -> &mut State {
        &mut self.0
    }
}

#[cfg(debug_assertions)]
impl Drop for StateGuard<'_> {
    fn drop(&mut self) {
        STATE_LOCK_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

const SAVE_SOON: Duration = Duration::from_secs(2);
/// How long after a start the callers whose waits the restart cut off may come back. `circus` looks
/// for the new core for 10 s, and a loaded machine needs more.
const CALLERS_RETURN: Duration = Duration::from_secs(30);
/// At most one reconnect per holder in this long: a failure that comes back is not retried.
const RELINK_GAP: Duration = Duration::from_secs(5);
/// How long a reconnect waits for the holder's welcome.
const RELINK_WAIT: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 5000 });

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn finish_reason(killed: bool, stopping: bool, host_shutdown: bool) -> &'static str {
    if killed {
        "killed"
    } else if stopping {
        "server_stop"
    } else if host_shutdown {
        "host_shutdown"
    } else {
        "exited"
    }
}

impl Core {
    /// Ask the owning holder; a draining older holder may not support the request.
    pub(crate) async fn observe_process(
        &self,
        id: u32,
        pid: i32,
        token: Option<String>,
    ) -> Option<proto::ProcessReply> {
        let request = platform::random_hex();
        let (tx, rx) = oneshot::channel();
        {
            let mut st = self.lock();
            st.process_requests.retain(|_, tx| !tx.is_closed());
            if st.process_requests.len() >= 256 {
                return None;
            }
            let link = st.link(id)?;
            link.send(&proto::json_frame(
                proto::PROCESS,
                id,
                &proto::ProcessRequest { request: request.clone(), pid, token },
            ));
            st.process_requests.insert(request.clone(), tx);
        }
        let reply = tokio::time::timeout(Duration::from_secs(1), rx).await.ok().and_then(Result::ok);
        self.lock().process_requests.remove(&request);
        reply
    }

    pub fn start(paths: Paths, info: CoreInfo) -> io::Result<Arc<Core>> {
        let mut reg: Registry = read_state(&paths.state.join("terminals.json"))?;
        let store = RegistryStore::new(&paths.state, reg.label_checkpoint.clone());
        store.load(&mut reg)?;
        let sleep_after = crate::config::load(&paths.config)
            .unwrap_or_default()
            .sleep_after
            .unwrap_or(crate::terminals::DEFAULT_SLEEP_AFTER);
        for t in reg.terminals.values_mut() {
            // Old records have no activity timestamp; give them a full idle period.
            if t.activity_ms == 0 {
                t.activity_ms = now_ms();
            }
            t.migrate_legacy_recover();
            t.effective_sleep_after = t.sleep_after.unwrap_or(sleep_after);
            t.sleep_after_source = if t.sleep_after.is_some() { "override" } else { "machine" }.into();
            if t.state == "waking" {
                t.state = "asleep".into();
                t.pid = None;
                t.holder = None;
                t.wake_error = Some("core restarted during wake".into());
                t.resume = None;
            }
        }
        crate::resume::prepare_state(&paths.state, &mut reg);
        let docs = documents::Documents::load(&paths.state)?;
        std::fs::create_dir_all(paths.state.join("screens"))?;
        let mut machines: Vec<crate::machines::Machine> = read_state(&paths.state.join("machines.json"))?;
        machines.retain(|machine| !machine.is_network());
        let peers = read_state(&paths.state.join("peers.json"))?;
        let (jobs, jobs_rx) = tokio::sync::mpsc::unbounded_channel();
        let core = Arc::new(Core {
            info,
            network: Default::default(),
            network_enrollment: Default::default(),
            network_login: Default::default(),
            login_session: platform::login_session(),
            started: Instant::now(),
            stop: Notify::new(),
            rpc_stats: Default::default(),
            restart: Default::default(),
            registry_writer: RegistryWriter::new(store)?,
            paths,
            state: Mutex::new(State { reg, docs, machines, peers, ..Default::default() }),
            changed: Notify::new(),
            jobs,
            jobs_rx: Mutex::new(Some(jobs_rx)),
            sweeps: Default::default(),
            holder_start: Default::default(),
            deferred_facts: Default::default(),
            save_due: Notify::new(),
            image_due: Notify::new(),
        });
        core.attach_all()?;
        Ok(core)
    }

    /// Settings from config.toml, read fresh (a broken file means defaults here;
    /// `run` reports it).
    pub fn settings(&self) -> crate::config::Config {
        crate::config::load(&self.paths.config).unwrap_or_default()
    }

    pub fn history_bytes(&self) -> usize {
        self.settings().history_bytes()
    }

    /// Global lock order: `network.view` MUST always be acquired before `core.state`.
    pub fn lock(&self) -> StateGuard<'_> {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        #[cfg(debug_assertions)]
        STATE_LOCK_DEPTH.with(|depth| depth.set(depth.get() + 1));
        StateGuard(guard)
    }

    pub(crate) fn snapshot_path(&self, id: u32) -> PathBuf {
        self.paths.state.join("screens").join(format!("{}.snap", crate::terminals::address(id)))
    }

    /// A live terminal's saved screen, read once: a later loss must not bring back an older one.
    pub(crate) fn take_saved_screen(&self, id: u32) -> Option<Screen> {
        let path = self.snapshot_path(id);
        let bytes = std::fs::read(&path).ok();
        let _ = std::fs::remove_file(&path);
        Screen::restore(&bytes?, self.history_bytes())
    }

    pub fn save(&self, st: &State) {
        *self.deferred_facts.lock().expect("deferred facts lock") = DeferredFacts::default();
        self.registry_writer.save(st.reg.clone());
    }

    pub(crate) fn save_labels(&self, st: &State, id: u32) {
        self.registry_writer.save_labels(id, st.reg.terminals[&id].labels.clone());
    }

    /// Called under the state lock, like a checkpoint, but only copies these terminals' facts.
    pub(crate) fn save_facts(&self, st: &State, ids: impl IntoIterator<Item = u32>) {
        let facts = {
            let mut deferred = self.deferred_facts.lock().expect("deferred facts lock");
            let facts = ids
                .into_iter()
                .filter_map(|id| {
                    deferred.ids.remove(&id);
                    st.reg.terminals.get(&id).map(|t| (id, TerminalFacts::capture(t)))
                })
                .collect();
            if deferred.ids.is_empty() {
                deferred.deadline = None;
            }
            facts
        };
        self.registry_writer.save_facts(facts);
    }

    pub(crate) fn checkpoint_docs(&self) -> io::Result<()> {
        self.lock().docs.checkpoint(&self.paths.state)
    }

    /// Acknowledged mutations wait here without holding the state lock or blocking the executor.
    /// Attach, events.subscribe snapshots, forwarded run `afar`, and NotesAfar replies do not wait.
    /// A failed write is reported here and retried in the background.
    pub async fn flush_saved(&self) -> Result<(), crate::rpc::RpcError> {
        self.wait_for_save().await?.map_err(|e| {
            crate::rpc::RpcError::new(
                "unavailable",
                format!("cannot save terminals: {e}; the operation may already have completed"),
                "check the terminal and disk before retrying",
            )
        })
    }

    /// Return the action's observed result even when a registry write failed.
    pub async fn flush_observed(&self) -> Result<(), crate::rpc::RpcError> {
        self.wait_for_save().await.map(drop)
    }

    async fn wait_for_save(&self) -> Result<io::Result<()>, crate::rpc::RpcError> {
        let limit = crate::input::env_ms("HC_REGISTRY_WAIT_MS", 10_000);
        tokio::time::timeout(limit, self.registry_writer.flush()).await.map_err(|_| {
            crate::rpc::RpcError::new(
                "unavailable",
                "registry persistence timed out; the operation may already have completed",
                "check the terminal and disk before retrying",
            )
        })
    }

    /// Frequent terminal changes can wait for the first change's deadline.
    /// Call with the state lock held so the timer can capture them in order.
    pub(crate) fn save_soon(&self, id: u32) {
        let mut deferred = self.deferred_facts.lock().expect("deferred facts lock");
        deferred.ids.insert(id);
        if deferred.deadline.is_none() {
            deferred.deadline = Some(tokio::time::Instant::now() + SAVE_SOON);
            self.save_due.notify_one();
        }
    }

    pub async fn save_when_due(self: Arc<Self>) {
        loop {
            self.save_due.notified().await;
            while let Some(at) = self.submit_due_facts() {
                tokio::time::sleep_until(at).await;
            }
        }
    }

    fn submit_due_facts(&self) -> Option<tokio::time::Instant> {
        let st = self.lock();
        let ids = {
            let mut deferred = self.deferred_facts.lock().expect("deferred facts lock");
            let at = deferred.deadline?;
            if at > tokio::time::Instant::now() {
                return Some(at);
            }
            std::mem::take(&mut *deferred).ids
        };
        self.save_facts(&st, ids);
        None
    }

    /// Snapshot the active Network handle without retaining the mutex across calls.
    pub(crate) fn network(&self) -> Option<Arc<crate::network::Network>> {
        self.network.lock().unwrap().clone()
    }

    /// The screen text of a live or finished terminal.
    pub fn screen_text(&self, st: &State, id: u32) -> Option<String> {
        match st.screens.get(&id) {
            Some(screen) => Some(screen.plain_text()),
            None => std::fs::read(self.snapshot_path(id))
                .ok()
                .and_then(|bytes| Screen::restore(&bytes, self.history_bytes()))
                .map(|s| s.plain_text()),
        }
    }

    pub fn remove(&self, st: &mut State, id: u32) {
        // Gone before it is announced: a fresh snapshot for a subscriber that
        // fell behind must not bring it back.
        let Some(was) = st.reg.terminals.remove(&id) else { return };
        self.emit_from(st, "removed", id, serde_json::json!({}), Some(&was));
        let _ = std::fs::remove_file(self.snapshot_path(id));
        crate::api::forget_puts(st, |t| t.terminal == id);
        let _ = std::fs::remove_dir_all(crate::put::dir(&self.paths.state, id));
        self.save(st);
    }

    pub fn signal(&self, st: &State, id: u32, signal: i32) {
        if let Some(link) = st.link(id) {
            link.send(&proto::json_frame(proto::SIGNAL, id, &proto::Signal { signal }));
        }
    }

    /// Waits until `done` holds or the timeout passes; returns whether it held.
    pub async fn wait_for(&self, timeout: Duration, done: impl Fn(&State) -> bool) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if done(&self.lock()) {
                return true;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return done(&self.lock());
            }
        }
    }

    /// Hang up, then escalate. Returns once the program ended or KILL timed out.
    pub async fn kill(&self, ids: &[u32]) {
        let all_done = |st: &State| {
            ids.iter().all(|id| !st.reg.terminals.get(id).is_some_and(|t| t.is_live() && t.holder.is_some()))
        };
        {
            let mut st = self.lock();
            for &id in ids {
                if st.killing.contains(&id)
                    && let Some(resume) = st.reg.terminals.get_mut(&id).and_then(|t| t.resume.take())
                {
                    crate::resume::remove_launch(&self.paths.state, resume.launch.as_deref());
                }
                if st
                    .reg
                    .terminals
                    .get(&id)
                    .is_some_and(|t| t.is_live() && (t.holder.is_none() || (t.reason.is_some() && t.pid.is_none())))
                {
                    let reason = if st.killing.contains(&id) { "killed" } else { "server_stop" };
                    if let Some(link) = st.link(id) {
                        link.send(&proto::json_frame(proto::SIGNAL, id, &proto::Signal { signal: signal::KILL }));
                        link.send(&proto::frame(proto::RELEASE, id, &[]));
                    }
                    self.record_finish(&mut st, id, Exit { code: None, signal: None }, reason);
                }
            }
            self.save(&st);
        }
        for (signal, wait) in [(signal::HUP, 500), (signal::TERM, 500), (signal::KILL, 2000)] {
            {
                let st = self.lock();
                for &id in ids {
                    self.signal(&st, id, signal);
                }
            }
            if self.wait_for(Duration::from_millis(wait), all_done).await {
                return;
            }
        }
    }

    /// Ends every link on purpose and waits until each holder confirms.
    fn goodbye(&self, mode: Goodbye) {
        let _starting = self.holder_start.lock().unwrap_or_else(|p| p.into_inner());
        let byes: Vec<mpsc::Receiver<()>> = {
            let mut st = self.lock();
            st.holders
                .iter_mut()
                .filter_map(|link| {
                    link.send(&proto::json_frame(proto::GOODBYE, 0, &mode));
                    link.bye_rx.take()
                })
                .collect()
        };
        if mode == Goodbye::Shutdown {
            let sockets: Vec<_> = self.lock().disconnected.drain().map(|(_, path)| path).collect();
            for path in sockets {
                if let Ok(mut stream) = platform::connect(&path) {
                    let Ok(watch) = stream.try_clone() else { continue };
                    let (done, waiting) = mpsc::channel::<()>();
                    std::thread::spawn(move || {
                        if waiting.recv_timeout(Duration::from_secs(6)) == Err(mpsc::RecvTimeoutError::Timeout) {
                            let _ = watch.shutdown(std::net::Shutdown::Both);
                        }
                    });
                    // The welcome may be unreadable (the reason relink failed).
                    // Shutdown needs no inventory: the holder ends its own programs.
                    let hello = proto::json_frame(
                        proto::HELLO,
                        0,
                        &proto::Hello {
                            version: proto::VERSION,
                            tail_offsets: true,
                            exit_fallback: platform::EXIT_FALLBACK_SUPPORTED,
                        },
                    );
                    if io::Write::write_all(&mut stream, &hello).is_ok()
                        && io::Write::write_all(&mut stream, &proto::json_frame(proto::GOODBYE, 0, &mode)).is_ok()
                    {
                        let _ = io::copy(&mut stream, &mut io::sink());
                    }
                    drop(done);
                }
            }
        }
        for rx in byes {
            // A holder told to shut down ends any unacknowledged programs first.
            let _ = rx.recv_timeout(Duration::from_secs(6));
        }
    }

    /// Crash-only cleanup after losing a holder, never a normal terminal end.
    /// Stop and restart wait for it. Tokens avoid signaling reused session IDs.
    fn sweep_in_background(&self, scopes: Vec<String>) {
        if scopes.is_empty() {
            return;
        }
        self.sweeps.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let sweeps = self.sweeps.clone();
        std::thread::spawn(move || {
            crate::sweep::sweep(&scopes);
            sweeps.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        });
    }

    fn wait_for_sweeps(&self) {
        let deadline = Instant::now() + Duration::from_secs(6);
        while self.sweeps.load(std::sync::atomic::Ordering::SeqCst) > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Planned restart: the holder keeps programs; we save every screen exactly.
    pub async fn handover(&self) -> io::Result<()> {
        self.wait_for_sweeps();
        self.goodbye(Goodbye::Handover);
        self.wait_for_sweeps(); // a holder that died during goodbye left one
        {
            let mut st = self.lock();
            st.holders.clear();
            // Goodbye has consumed all output before the holder's cutoff. Carry
            // replies taken out of the screen, including those from that last output.
            st.reg.replies = st
                .relays
                .iter_mut()
                .filter_map(|(id, relay)| {
                    let replies = relay.end_wait();
                    (!replies.is_empty()).then_some((*id, replies))
                })
                .collect();
            st.reg.drafts = st
                .gates
                .iter()
                .filter(|(id, _)| st.reg.terminals.get(*id).is_some_and(|t| t.is_live()))
                .filter_map(|(id, gate)| Some((*id, gate.snapshot()?)))
                .collect();
            let State { screens, relays, .. } = &mut *st;
            for (id, screen) in screens.iter_mut() {
                if let Some(relay) = relays.get_mut(id) {
                    relay.flush(screen);
                }
                if let Some(snapshot) = screen.snapshot() {
                    let _ = write_atomic(&self.snapshot_path(*id), &snapshot);
                }
            }
            self.save(&st);
        }
        self.registry_writer.flush().await
    }

    /// Server stop: end every program, then let the holder exit.
    pub async fn shutdown(&self) -> Result<(), crate::rpc::RpcError> {
        let live: Vec<u32> = {
            let mut st = self.lock();
            st.stopping = true;
            st.reg.terminals.values().filter(|t| t.is_live()).map(|t| t.id()).collect()
        };
        self.changed.notify_waiters(); // execs end
        self.kill(&live).await;
        crate::exec::wait_all().await;
        self.wait_for_sweeps();
        self.goodbye(Goodbye::Shutdown);
        self.wait_for_sweeps(); // a holder that died during goodbye left one
        {
            let mut st = self.lock();
            for id in live {
                self.record_finish(&mut st, id, Exit { code: None, signal: None }, "server_stop");
            }
            self.save(&st);
        }
        self.flush_saved().await
    }
}

#[cfg(test)]
mod tests;
