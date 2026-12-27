//! The holder: owns every PTY, is every program's parent, always reads output.
//! Spawn, pump, resize, signal, reap, and run any armed exit fallback. It keeps
//! a ~1 MB tail per terminal so a core that crashed can rebuild screens, and
//! restarts a crashed core itself.

mod exit_fallback;

mod output;

use self::output::{Abort, OutputQueue, TURN};
use crate::holder_proto::{self as proto, Exit, Goodbye, HeldTerminal};
use crate::paths::Paths;
use crate::platform::{self, Process, Pty, Stream};
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const TAIL_BYTES: usize = 1 << 20;
const EXIT_DRAIN: Duration = Duration::from_millis(200);
const CWD_SAMPLE: Duration = Duration::from_millis(100);
const BYE_DEADLINE: Duration = Duration::from_secs(5);

struct Term {
    /// Keeps the IO threads of a released terminal away from a new one with its id.
    serial: u64,
    pid: u32,
    pty: Arc<Pty>,
    cwd: String,
    fallback: exit_fallback::Fallback,
    /// Set before the PID can be reused, even while the old output drains.
    root_exited: bool,
    /// Input goes through its own thread: a program that stops reading blocks only itself.
    input: Input,
    input_ready: bool,
    cols: u16,
    rows: u16,
    tail: VecDeque<u8>,
    raw_offset: u64,
    saved_offset: u64,
    exit: Option<Exit>,
    reader_done: bool,
    /// Since when its output could drain; None while its reader waits for a
    /// core that fell behind. An exit waits for its output from then on.
    drains_since: Option<Instant>,
    /// Bounded process handles scoped to this terminal, keyed by PID.
    processes: HashMap<i32, (String, platform::ProcessIdentity)>,
}

impl Term {
    /// Adds output to the tail that the next core recovers from.
    fn keep(&mut self, bytes: &[u8]) {
        self.tail.extend(bytes);
        let excess = self.tail.len().saturating_sub(TAIL_BYTES);
        self.tail.drain(..excess);
        self.raw_offset += excess as u64;
    }

    fn signal(&mut self, signal: i32) {
        self.fallback.stop();
        if !self.root_exited {
            self.pty.signal(self.pid, signal);
        }
    }

    fn root_exited(&mut self, at: Instant) {
        self.root_exited = true;
        if self.fallback.root_exited(at) {
            // End jobs still in the dead root's group before reusing its PTY.
            // Unix hasn't reaped the leader yet, so the group id can't be reused.
            self.pty.hang_up(self.pid, !self.reader_done);
        }
    }
}

struct Input {
    queue: std::sync::mpsc::Sender<Vec<u8>>,
    cancellation: Option<(Stream, std::thread::JoinHandle<()>)>,
}

impl Input {
    fn new(pty: &Pty) -> io::Result<Self> {
        let (mut writer, cancel) = pty.writer()?;
        let (queue, queued) = std::sync::mpsc::channel::<Vec<u8>>();
        let worker = std::thread::spawn(move || {
            for bytes in queued {
                if writer.write_all(&bytes).is_err() {
                    break;
                }
            }
        });
        Ok(Self { queue, cancellation: cancel.map(|stop| (stop, worker)) })
    }

    fn retire(self) {
        // A blocked write on Linux wakes when the peer closes. Join before
        // flushing the kernel queue, so no old bytes arrive after the flush.
        drop(self.queue);
        if let Some((stop, worker)) = self.cancellation {
            drop(stop);
            let _ = worker.join();
        }
    }
}

/// The connected core. Frames go out through its own writer thread: a core
/// that stops reading must never block anyone holding the state lock.
struct Core {
    generation: u64,
    exit_fallback: bool,
    output: Arc<OutputQueue>,
    stream: Stream,
}

impl Core {
    /// Closing clones alone does not interrupt a blocked socket or pipe write.
    fn abort(&self, defer_finishing: bool) -> Abort {
        let result = self.output.abort(defer_finishing);
        if result == Abort::Aborted {
            let _ = self.stream.shutdown(std::net::Shutdown::Both);
        }
        result
    }
}

struct State {
    terms: HashMap<u32, Term>,
    core: Option<Core>,
    handover: Option<Core>,
    stopping: bool,
    generation: u64,
    next_term: u64,
    previous: &'static str,
    core_left: Instant,
    restarts: Vec<Instant>,
}

struct Holder {
    login_session: Option<platform::LoginSession>,
    state: Mutex<State>,
    changed: Condvar,
    instance: String,
    grace: Duration,
    paths: Paths,
    socket: std::path::PathBuf,
    /// A newer build took over: exit once the last terminal is gone.
    draining: std::sync::atomic::AtomicBool,
}

/// Runs a holder on `socket` (each holder has its own; the core picks the path).
pub fn run(socket: std::path::PathBuf) -> io::Result<()> {
    let login_session = platform::login_session();
    platform::prepare_holder();
    platform::raise_nofile_limit();
    let paths = Paths::from_env().map_err(|e| io::Error::other(e.message))?;
    paths.create_dirs()?;
    // A taken path means another holder lives there; a stale file is removed by the core.
    let listener = platform::listen(&socket)?;
    let grace = std::env::var("HC_HOLDER_GRACE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or(Duration::from_secs(3), Duration::from_millis);
    let holder = Arc::new(Holder {
        login_session,
        state: Mutex::new(State {
            terms: HashMap::new(),
            core: None,
            handover: None,
            stopping: false,
            generation: 0,
            next_term: 0,
            previous: "none",
            core_left: Instant::now(),
            restarts: Vec::new(),
        }),
        changed: Condvar::new(),
        instance: crate::platform::random_hex(),
        grace,
        paths,
        socket,
        draining: Default::default(),
    });
    let supervisor = holder.clone();
    std::thread::spawn(move || supervisor.supervise());
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(stream) => stream,
            Err(err) => {
                let _ = writeln!(io::stderr(), "holder: accept failed: {err}");
                std::thread::sleep(Duration::from_millis(25));
                continue;
            }
        };
        let holder = holder.clone();
        std::thread::spawn(move || {
            if let Err(e) = holder.serve(stream) {
                let _ = writeln!(io::stderr(), "holder: core connection: {e}");
            }
        });
    }
    Ok(())
}

impl Holder {
    fn exit(&self) -> ! {
        platform::remove_endpoint(&self.socket);
        std::process::exit(0);
    }

    fn exit_if_drained(&self, st: &State) {
        if self.draining.load(std::sync::atomic::Ordering::SeqCst) && st.terms.is_empty() {
            self.exit();
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn respond(&self, st: &mut State, id: u32, frame: Vec<u8>) {
        if st.core.as_ref().is_some_and(|core| !core.output.respond(id, frame)) {
            self.core_gone(st);
        }
    }

    fn core_gone(&self, st: &mut State) {
        if let Some(core) = st.core.take() {
            core.abort(false);
            st.previous = "crash";
            st.core_left = Instant::now();
        }
    }

    fn finish_handover<'a>(&'a self, mut st: MutexGuard<'a, State>, deadline_expired: bool) -> MutexGuard<'a, State> {
        let Some(core) = &st.handover else { return st };
        let generation = core.generation;
        // At expiry, mark the handover aborted before shutting down the
        // transport. Disconnecting a Windows pipe can discard an unread BYE.
        let delivered = match core.abort(!deadline_expired) {
            Abort::Finished => true,
            Abort::Aborted => false,
            Abort::Deferred => {
                let output = core.output.clone();
                drop(st);
                let delivered = output.wait_for_bye_result();
                st = self.lock();
                if st.handover.as_ref().is_none_or(|core| core.generation != generation) {
                    return st;
                }
                delivered
            }
        };
        st.previous = if delivered { "handover" } else { "crash" };
        st.handover = None;
        st.core_left = Instant::now();
        st
    }

    fn write_to_core(&self, generation: u64, mut stream: Stream, output: Arc<OutputQueue>) {
        while let Some(write) = output.next() {
            if stream.write_all(write.frame()).is_err() {
                output.abort(false);
                let _ = stream.shutdown(std::net::Shutdown::Both);
                let mut st = self.lock();
                if st.core.as_ref().is_some_and(|c| c.generation == generation) {
                    self.core_gone(&mut st);
                }
                break;
            }
            output.complete(write);
        }
    }

    fn serve(self: &Arc<Self>, mut stream: Stream) -> io::Result<()> {
        let hello = match proto::read(&mut stream)? {
            Some((proto::HELLO, _, payload)) => proto::parse::<proto::Hello>(&payload)?,
            _ => return Ok(()),
        };
        let (writer, kept) = (stream.try_clone()?, stream.try_clone()?);
        let (generation, output) = {
            let mut st = self.lock();
            if st.stopping {
                return Ok(());
            }
            self.core_gone(&mut st);
            let previous_generation = st.generation;
            st = self.finish_handover(st, false);
            if st.stopping || st.generation != previous_generation {
                return Ok(());
            }
            st.generation += 1;
            // A new connection must adopt the replacement before it can type.
            for term in st.terms.values_mut().filter(|t| t.fallback.started.is_some()) {
                term.input_ready = !hello.exit_fallback;
            }
            let mut ids: Vec<u32> = st.terms.keys().copied().collect();
            ids.sort();
            let legacy_handover = !hello.tail_offsets && st.previous == "handover";
            let tail_start = |t: &Term| {
                if legacy_handover {
                    t.saved_offset.saturating_sub(t.raw_offset).min(t.tail.len() as u64) as usize
                } else {
                    0
                }
            };
            let welcome = proto::Welcome {
                version: proto::VERSION,
                instance: self.instance.clone(),
                pid: std::process::id(),
                build: crate::client::build_id(),
                login_session: self.login_session,
                draining: self.draining.load(std::sync::atomic::Ordering::SeqCst),
                previous: st.previous.into(),
                exit_fallback: platform::EXIT_FALLBACK_SUPPORTED,
                exit_fallback_ready: platform::EXIT_FALLBACK_SUPPORTED,
                terminals: ids
                    .iter()
                    .map(|id| {
                        let t = &st.terms[id];
                        HeldTerminal {
                            id: *id,
                            pid: t.pid,
                            cols: t.cols,
                            rows: t.rows,
                            exit: t.exit,
                            raw_offset: t.raw_offset + tail_start(t) as u64,
                            saved_offset: t.saved_offset,
                            exit_fallback: t.fallback.record(),
                            exit_fallback_started: t.fallback.started.clone(),
                            ready_ms: t.fallback.ready_ms(),
                        }
                    })
                    .collect(),
            };
            let mut out = proto::json_frame(proto::WELCOME, 0, &welcome);
            for id in &ids {
                let t = &st.terms[id];
                let (a, b) = t.tail.as_slices();
                out.extend(proto::frame(proto::TAIL, *id, &[a, b].concat()[tail_start(t)..]));
            }
            let output = Arc::new(OutputQueue::new(out));
            let generation = st.generation;
            st.core =
                Some(Core { generation, exit_fallback: hello.exit_fallback, output: output.clone(), stream: kept });
            (generation, output)
        };
        let holder = self.clone();
        std::thread::spawn(move || holder.write_to_core(generation, writer, output));

        let result = self.commands(&mut stream, generation);
        let mut st = self.lock();
        if st.core.as_ref().is_some_and(|c| c.generation == generation) {
            self.core_gone(&mut st);
        }
        result
    }

    fn commands(self: &Arc<Self>, stream: &mut Stream, generation: u64) -> io::Result<()> {
        while let Some((kind, id, payload)) = proto::read(stream)? {
            let mut st = self.lock();
            if st.core.as_ref().is_none_or(|core| core.generation != generation) {
                return Ok(());
            }
            match kind {
                proto::SPAWN => self.spawn(&mut st, id, proto::parse(&payload)?),
                proto::INPUT => {
                    if let Some(t) = st.terms.get(&id).filter(|t| t.input_ready && !t.root_exited) {
                        let _ = t.input.queue.send(payload);
                    }
                }
                proto::RESIZE => {
                    let size: proto::Size = proto::parse(&payload)?;
                    if let Some(t) = st.terms.get_mut(&id) {
                        t.cols = size.cols;
                        t.rows = size.rows;
                        let pty = t.pty.clone();
                        drop(st);
                        pty.resize(size.cols, size.rows);
                    }
                }
                proto::SIGNAL => {
                    let sig: proto::Signal = proto::parse(&payload)?;
                    if let Some(t) = st.terms.get_mut(&id) {
                        t.fallback.stop();
                        if !t.root_exited {
                            let (pty, pid) = (t.pty.clone(), t.pid);
                            // A Windows interrupt can block on the PTY input pipe. On Unix the
                            // lock keeps the PID from being reaped and reused before the signal.
                            if cfg!(windows) {
                                drop(st);
                            }
                            pty.signal(pid, sig.signal);
                        }
                    }
                }
                proto::FALLBACK_CONTROL => {
                    self.fallback_control(&mut st, id, proto::parse(&payload)?);
                }
                proto::FOREGROUND => {
                    let pgid = st.terms.get(&id).filter(|t| !t.root_exited).map_or(-1, |t| t.pty.foreground());
                    self.respond(&mut st, id, proto::json_frame(proto::FOREGROUND_IS, id, &proto::Foreground { pgid }));
                }
                proto::PROCESS => {
                    let req: proto::ProcessRequest = proto::parse(&payload)?;
                    let mut reply = proto::ProcessReply { request: req.request, token: None, in_front: None };
                    if let Some(t) = st.terms.get_mut(&id).filter(|t| !t.root_exited) {
                        t.processes.retain(|_, (_, identity)| identity.is_alive());
                        if let Some(token) = req.token {
                            if let Some((_, identity)) = t.processes.get(&req.pid).filter(|(known, _)| *known == token)
                            {
                                reply.in_front = t.pty.process_in_front(req.pid, identity);
                            }
                        } else if req.pid > 0 {
                            if let Some((known, _)) = t.processes.get(&req.pid) {
                                reply.token = Some(known.clone());
                            } else if t.processes.len() < 64
                                && let Some(identity) = platform::ProcessIdentity::open(req.pid)
                            {
                                let token = platform::random_hex();
                                t.processes.insert(req.pid, (token.clone(), identity));
                                reply.token = Some(token);
                            }
                        }
                    }
                    self.respond(&mut st, id, proto::json_frame(proto::PROCESS_IS, id, &reply));
                }
                proto::RELEASE => {
                    st.core.as_ref().expect("current core").output.retire(id);
                    if let Some(t) = st.terms.remove(&id) {
                        // Leftover jobs may still hold the PTY (or, on macOS,
                        // survive after XNU revokes the PTY on leader exit).
                        t.pty.hang_up(t.pid, !t.reader_done);
                        self.changed.notify_all();
                    }
                    self.exit_if_drained(&st);
                }
                proto::DRAIN => {
                    self.draining.store(true, std::sync::atomic::Ordering::SeqCst);
                    self.exit_if_drained(&st);
                }
                proto::GOODBYE => {
                    let mode: Goodbye = proto::parse(&payload)?;
                    let output = st.core.as_ref().expect("current core").output.clone();
                    if mode == Goodbye::Shutdown {
                        st.stopping = true;
                        // A spawn may have completed after the core gave up waiting.
                        // End its program and foreground job, not detached descendants.
                        for t in st.terms.values_mut() {
                            t.signal(platform::signal::KILL);
                        }
                    } else {
                        // The old core saves screens up to here. Keep the covered bytes
                        // too, in case the next core needs the full tail after a crash.
                        st.terms.values_mut().for_each(|t| t.saved_offset = t.raw_offset + t.tail.len() as u64);
                        st.handover = st.core.take();
                    }
                    output.seal();
                    drop(st);
                    let delivered = output.wait_for_bye(BYE_DEADLINE);
                    let mut st = self.lock();
                    if mode == Goodbye::Shutdown {
                        if !delivered {
                            self.core_gone(&mut st);
                        }
                        self.exit();
                    }
                    if st.handover.as_ref().is_some_and(|core| core.generation == generation) {
                        drop(self.finish_handover(st, !delivered));
                    }
                    return Ok(());
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn spawn(self: &Arc<Self>, st: &mut State, id: u32, spec: proto::Spawn) {
        if let Some(t) = st.terms.get(&id) {
            return self.respond(st, id, proto::json_frame(proto::SPAWNED, id, &proto::Spawned { pid: t.pid }));
        }
        if self.draining.load(std::sync::atomic::Ordering::SeqCst) {
            return self.respond(
                st,
                id,
                proto::json_frame(
                    proto::SPAWN_FAILED,
                    id,
                    &proto::SpawnFailed {
                        error: "holder is draining; start a terminal through the current core".into(),
                    },
                ),
            );
        }
        let started =
            platform::spawn_pty(&spec.argv, &spec.env, &spec.cwd, spec.cols, spec.rows, spec.exit_fallback.is_some())
                .and_then(|(pty, mut child, lease)| {
                    let io = pty.reader().and_then(|reader| Ok((reader, Input::new(&pty)?)));
                    match io {
                        Ok((reader, input)) => Ok((reader, input, pty, child, lease)),
                        Err(error) => {
                            // Even an EMFILE after spawn must not strand an untracked root.
                            pty.signal(child.id(), platform::signal::KILL);
                            std::thread::spawn(move || {
                                let _ = platform::wait(&mut child, || {});
                            });
                            Err(error)
                        }
                    }
                });
        let frame = match started {
            Err(e) => {
                let error = format!("cannot start {:?}: {e}", spec.argv.first().map_or("", |s| s.as_str()));
                let _ = writeln!(io::stderr(), "holder: {}: {error}", crate::terminals::address(id));
                proto::json_frame(proto::SPAWN_FAILED, id, &proto::SpawnFailed { error })
            }
            Ok((reader, input, pty, child, lease)) => {
                let pid = child.id();
                let pty = Arc::new(pty);
                st.next_term += 1;
                let serial = st.next_term;
                st.terms.insert(
                    id,
                    Term {
                        serial,
                        pid,
                        input,
                        input_ready: true,
                        pty,
                        cwd: spec.cwd,
                        fallback: exit_fallback::Fallback::new(spec.exit_fallback, lease, pid, spec.inherited_fence),
                        root_exited: false,
                        cols: spec.cols,
                        rows: spec.rows,
                        tail: VecDeque::new(),
                        raw_offset: 0,
                        saved_offset: 0,
                        exit: None,
                        reader_done: false,
                        drains_since: Some(Instant::now()),
                        processes: HashMap::new(),
                    },
                );
                let (holder, waiter) = (self.clone(), self.clone());
                std::thread::spawn(move || holder.pump(id, serial, reader));
                std::thread::spawn(move || waiter.reap(id, serial, child));
                proto::json_frame(proto::SPAWNED, id, &proto::Spawned { pid })
            }
        };
        self.respond(st, id, frame);
    }

    /// Reads into the recovery tail even while between cores.
    fn pump(&self, id: u32, serial: u64, mut reader: impl Read) {
        let mut buf = [0; TURN];
        loop {
            let n = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break, // EIO: every slave side closed
            };
            let mut st = self.lock();
            let Some(t) = st.terms.get_mut(&id).filter(|t| t.serial == serial) else { return };
            t.keep(&buf[..n]);
            if t.exit.is_some() {
                continue;
            }
            let Some(core) = &st.core else { continue };
            let Some(ticket) = core.output.push_output(id, &buf[..n]) else { continue };
            let output = core.output.clone();
            st.terms.get_mut(&id).expect("just found").drains_since = None;
            drop(st);
            output.wait_to_resume(ticket);
            let mut st = self.lock();
            let Some(t) = st.terms.get_mut(&id).filter(|t| t.serial == serial) else { return };
            // The next read uses the then-current connection, even if this wait
            // ended because the previous one was sealed or replaced.
            t.drains_since = Some(Instant::now());
            self.changed.notify_all();
        }
        if let Some(t) = self.lock().terms.get_mut(&id).filter(|t| t.serial == serial) {
            t.reader_done = true;
        }
        self.changed.notify_all();
    }

    /// Waits for the output of a dead root, held back at most by a core that reads slowly.
    fn drain_output(&self, id: u32, serial: u64, exited: Instant) -> MutexGuard<'_, State> {
        let mut st = self.lock();
        while let Some(t) = st.terms.get(&id).filter(|t| t.serial == serial && !t.reader_done) {
            // Its output goes first: time a slow core holds the reader back doesn't count.
            let Some(since) = t.drains_since else {
                st = self.changed.wait(st).unwrap_or_else(|p| p.into_inner());
                continue;
            };
            let deadline = since.max(exited) + EXIT_DRAIN;
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            st = self.changed.wait_timeout(st, left).unwrap_or_else(|p| p.into_inner()).0;
        }
        st
    }

    /// A dead root either yields its PTY to a replacement or ends the pane.
    fn reap(&self, id: u32, serial: u64, mut child: Process) {
        let address = crate::terminals::address(id);
        loop {
            let mut exited = Instant::now();
            let ended = platform::wait(&mut child, || {
                exited = Instant::now();
                if let Some(t) = self.lock().terms.get_mut(&id).filter(|t| t.serial == serial) {
                    t.root_exited(exited);
                }
            });
            let (code, signal) = match ended {
                Ok(status) => status,
                Err(e) => {
                    let _ = writeln!(io::stderr(), "holder: wait {address}: {e}");
                    return;
                }
            };
            let exit = Exit { code, signal };
            let mut st = self.drain_output(id, serial, exited);
            if !st.terms.get(&id).is_some_and(|t| t.serial == serial) {
                return;
            }
            match self.start_fallback(&mut st, id, exit) {
                Ok(Some(replacement)) => {
                    child = replacement;
                    continue;
                }
                Ok(None) => {}
                Err(e) => {
                    let _ = writeln!(io::stderr(), "holder: {address}: cannot start exit fallback: {e}");
                }
            }
            let t = st.terms.get_mut(&id).expect("exited terminal is still held");
            // A descendant can still hold the PTY after the drain deadline.
            // Setting exit seals this terminal against any further output.
            t.exit = Some(exit);
            t.processes.clear();
            if let Some(core) = &st.core {
                core.output.exited(id, proto::json_frame(proto::EXITED, id, &exit));
            }
            return;
        }
    }

    /// Starts a core when the last one crashed and none came back in time.
    fn supervise(&self) {
        let mut process_sweep = Instant::now();
        let mut cwd_sweep = Instant::now();
        loop {
            std::thread::sleep(self.grace.min(CWD_SAMPLE));
            let mut st = self.lock();
            if process_sweep.elapsed() >= Duration::from_secs(1) {
                for term in st.terms.values_mut() {
                    term.processes.retain(|_, (_, identity)| identity.is_alive());
                }
                process_sweep = Instant::now();
            }
            if cwd_sweep.elapsed() >= CWD_SAMPLE {
                for term in st.terms.values_mut().filter(|t| !t.root_exited) {
                    term.fallback.sample();
                }
                cwd_sweep = Instant::now();
            }
            if st.stopping || st.core.is_some() || st.handover.is_some() || st.core_left.elapsed() < self.grace {
                continue;
            }
            if st.terms.is_empty() {
                self.exit();
            }
            let now = Instant::now();
            st.restarts.retain(|t| now.duration_since(*t) < Duration::from_secs(300));
            let backoff = self.grace * 2u32.pow(st.restarts.len().min(6) as u32);
            if st.restarts.last().is_some_and(|t| now.duration_since(*t) < backoff.min(Duration::from_secs(60))) {
                continue;
            }
            st.restarts.push(now);
            st.core_left = now;
            drop(st);
            if !platform::holder_can_start_core(self.login_session) {
                let _ = writeln!(io::stderr(), "holder: original GUI login unavailable; waiting for a fresh launcher");
                continue;
            }
            if let Err(e) = crate::client::spawn_core(&self.paths, false) {
                let _ = writeln!(io::stderr(), "holder: cannot start core: {e:?}");
            }
        }
    }
}
