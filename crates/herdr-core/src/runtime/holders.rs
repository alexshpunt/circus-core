use super::*;
use std::io::{BufRead, BufReader};

impl Core {
    /// A holder of our build for new terminals, started if there is none.
    pub async fn ensure_holder(self: &Arc<Self>) -> io::Result<()> {
        let core = self.clone();
        tokio::task::spawn_blocking(move || core.start_holder()).await.map_err(io::Error::other)?
    }

    fn start_holder(self: &Arc<Self>) -> io::Result<()> {
        let _starting = self.holder_start.lock().unwrap_or_else(|p| p.into_inner());
        if self.lock().stopping || self.restart.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(io::Error::other("the core is stopping or restarting"));
        }
        if self.lock().current().is_some() {
            return Ok(());
        }
        // 8 hex: unique enough among one session's holders, and socket paths are short (macOS: 104 bytes).
        let socket =
            format!("{}{}.sock", self.holder_prefix(), &crate::platform::random_hex()[..crate::paths::HOLDER_ID]);
        crate::client::spawn_detached(&self.paths, &["hold", "--socket", &socket], "holder.log")?;
        let stream = crate::client::wait_for_socket(socket.as_ref(), "holder").map_err(io::Error::other)?;
        self.take_over(stream, true, socket.as_ref(), None)?
            .ok_or_else(|| io::Error::other("holder socket is a core endpoint"))
            .map(drop)
    }

    /// Holder sockets are `<session>.holder.<id>.sock`, next to `<session>.holder.sock`
    /// (older holders: a 32-hex id).
    pub(super) fn holder_prefix(&self) -> String {
        let base = self.paths.holder_socket.display().to_string();
        format!("{}.", base.strip_suffix(".sock").unwrap_or(&base))
    }

    /// At startup: adopt from every holder still running. Live records no holder
    /// runs any more ended with it (a reboot, a killed holder).
    pub(super) fn attach_all(self: &Arc<Self>) -> io::Result<()> {
        self.expect_callers();
        let prefix = self.holder_prefix();
        let sockets = platform::holder_endpoints(&self.paths.holder_socket, &prefix)?;
        let mut adopted = HashSet::new();
        for socket in sockets {
            let connected = match platform::connect(&socket) {
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::UnexpectedEof
                    ) =>
                {
                    std::thread::sleep(Duration::from_millis(50));
                    platform::connect(&socket)
                }
                other => other,
            };
            match connected {
                Ok(stream) => match self.take_over(stream, false, &socket, None) {
                    Ok(taken) => adopted.extend(taken.unwrap_or_default()),
                    Err(_) if holder_is_gone(&socket) => platform::remove_endpoint(&socket), // it died meanwhile
                    Err(err) => return Err(err),
                },
                Err(err) if means_gone(&err) => {
                    platform::remove_endpoint(&socket); // holder is gone or stale port reused
                }
                Err(err) => {
                    eprintln!("core: kept holder endpoint {} after transient error: {err}", socket.display());
                }
            }
        }
        let mut st = self.lock();
        // Kept records already waiting for a shell retain why they stopped.
        // A normal stop must not turn into crash cleanup on the next start.
        // A replacement still claimed by a holder (holder set, no pid yet) is
        // not waiting: if that holder is gone, it was lost like any other.
        let lost: Vec<u32> = st
            .reg
            .terminals
            .values()
            .filter(|t| t.is_live() && !(t.program_lost() && t.holder.is_none()) && !adopted.contains(&t.id()))
            .map(|t| t.id())
            .collect();
        holder_log::startup(&st.reg, &lost);
        let State { reg, holders, disconnected, .. } = &mut *st;
        reg.holder_pids
            .retain(|id, _| disconnected.contains_key(id) || holders.iter().any(|link| &link.instance == id));
        for id in lost {
            self.record_finish(&mut st, id, Exit { code: None, signal: None }, "stopped_by_restart");
        }
        // Whatever lost holders left running, even if a crash cut an earlier
        // cleanup short: sweeping again is harmless.
        let leftovers = st
            .reg
            .terminals
            .values()
            .filter(|t| matches!(t.reason.as_deref(), Some("holder_lost" | "stopped_by_restart")));
        self.sweep_in_background(leftovers.filter_map(|t| t.scope.clone()).collect());
        crate::exec::sweep_leftovers(&self.paths.state);
        crate::put::sweep(&self.paths.state);
        // Only the caller of a run that was live can still come back for its result.
        let removed: Vec<_> = st
            .reg
            .terminals
            .values()
            .filter(|t| t.rm && !t.is_live() && !st.unclaimed_runs.contains(&t.id()))
            .map(|t| t.id())
            .collect();
        for id in removed {
            self.remove(&mut st, id);
        }
        self.prune(&mut st);
        self.save(&st);
        Ok(())
    }

    /// Keeps for `CALLERS_RETURN` what a caller needs whose wait the restart cut off: the
    /// `--rm` terminals of its runs, and the output that it missed.
    fn expect_callers(&self) {
        let mut st = self.lock();
        let runs = st.reg.terminals.values().filter(|t| t.rm && t.is_live());
        let runs: HashSet<u32> = runs.filter(|t| t.labels.contains_key(crate::api::RUN_MARK)).map(|t| t.id()).collect();
        st.waited_removals.extend(&runs);
        st.unclaimed_runs = runs;
        st.since_restart = Some(HashMap::new());
    }

    /// Ends `expect_callers` after its time.
    pub(crate) async fn forget_callers(self: Arc<Self>) {
        tokio::time::sleep(CALLERS_RETURN).await;
        let mut st = self.lock();
        st.since_restart = None;
        for id in std::mem::take(&mut st.unclaimed_runs) {
            st.waited_removals.remove(&id);
            self.remove_if_done(&mut st, id);
        }
        self.save(&st);
    }

    /// Takes over one holder and adopts what it runs; a core endpoint is skipped.
    /// `answered` is dropped once the holder's welcome and tails are in.
    pub(super) fn take_over(
        self: &Arc<Self>,
        mut stream: UnixStream,
        require_current: bool,
        path: &std::path::Path,
        answered: Option<mpsc::Sender<()>>,
    ) -> io::Result<Option<Vec<u32>>> {
        let mut hello = serde_json::to_vec(&proto::Hello {
            version: proto::VERSION,
            tail_offsets: true,
            exit_fallback: platform::EXIT_FALLBACK_SUPPORTED,
        })?;
        // Trailing JSON whitespace lets an aliased line-based core reply without changing holder compatibility.
        if platform::HOLDER_CAN_ALIAS_CORE {
            hello.push(b'\n');
        }
        std::io::Write::write_all(&mut stream, &proto::frame(proto::HELLO, 0, &hello))?;
        let mut reader = BufReader::with_capacity(64 << 10, stream);
        if platform::HOLDER_CAN_ALIAS_CORE && reader.fill_buf()?.starts_with(b"{") {
            return Ok(None);
        }
        let welcome: proto::Welcome = match proto::read(&mut reader)? {
            Some((proto::WELCOME, _, payload)) => proto::parse(&payload)?,
            _ => return Err(io::Error::other("holder sent no welcome")),
        };
        let mut tails = HashMap::new();
        for _ in &welcome.terminals {
            match proto::read(&mut reader)? {
                Some((proto::TAIL, id, bytes)) => tails.insert(id, bytes),
                _ => return Err(io::Error::other("holder sent no tail")),
            };
        }
        drop(answered);
        let (bye, bye_rx) = mpsc::channel();
        let build = crate::client::build_id();
        let current = platform::holder_current(
            &welcome.build,
            &build,
            welcome.draining,
            self.login_session,
            welcome.login_session,
        );
        if welcome.build == build && self.login_session.is_some() && welcome.login_session.is_none() {
            let _ = writeln!(
                io::stderr(),
                "core: holder {} login identity unavailable; retaining build eligibility",
                welcome.pid
            );
        }
        if require_current && !current {
            io::Write::write_all(reader.get_mut(), &proto::frame(proto::DRAIN, 0, &[]))?;
            return Err(io::Error::other(format!(
                "holder build {} / login {:?} is not current for core build {build} / login {:?} (draining={})",
                welcome.build, welcome.login_session, self.login_session, welcome.draining
            )));
        }
        let (writer, frames) = mpsc::channel::<Vec<u8>>();
        let mut socket = reader.get_ref().try_clone()?;
        std::thread::spawn(move || {
            for frame in frames {
                if io::Write::write_all(&mut socket, &frame).is_err() {
                    break;
                }
            }
        });
        let link = Link {
            writer,
            pid: welcome.pid,
            instance: welcome.instance.clone(),
            current,
            exit_fallback: welcome.exit_fallback,
            exit_fallback_ready: welcome.exit_fallback_ready,
            bye,
            bye_rx: Some(bye_rx),
        };
        if !current {
            // Another build/login or already draining: retain its programs, take no new work.
            link.send(&proto::frame(proto::DRAIN, 0, &[]));
        }
        let (adopted, nudge) = {
            let mut st = self.lock();
            st.disconnected.remove(&welcome.instance);
            st.reg.holder_pids.insert(welcome.instance.clone(), welcome.pid);
            st.holders.push(link);
            let adopted = self.adopt(&mut st, &welcome, tails);
            self.save(&st);
            adopted
        };
        for &id in &adopted {
            self.reconcile_resume(id);
        }
        let core = self.clone();
        let (instance, path) = (welcome.instance, path.to_path_buf());
        std::thread::spawn(move || core.read_holder(reader, instance, path));
        if !nudge.is_empty() {
            let core = self.clone();
            std::thread::spawn(move || core.nudge(nudge));
        }
        Ok(Some(adopted))
    }

    /// Resize down and back so full-screen programs repaint.
    fn nudge(&self, terminals: Vec<(u32, u16, u16)>) {
        let send = |id, cols, rows| {
            if let Some(link) = self.lock().link(id) {
                link.send(&proto::json_frame(proto::RESIZE, id, &proto::Size { cols, rows }));
            }
        };
        for &(id, cols, rows) in &terminals {
            send(id, cols, rows.saturating_sub(1).max(1));
        }
        std::thread::sleep(Duration::from_millis(50));
        for &(id, cols, rows) in &terminals {
            send(id, cols, rows);
        }
    }

    fn read_holder(self: Arc<Self>, mut reader: BufReader<UnixStream>, instance: String, socket: PathBuf) {
        let ended =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.holder_frames(&mut reader, &instance)));
        if matches!(ended, Ok(Ok(true))) {
            return;
        }
        // Never leave the link open with nobody reading: the holder would wait on us.
        let _ = reader.get_ref().shutdown(std::net::Shutdown::Both);
        // Only our reading failed (a panic, a bad frame): a holder still there takes us
        // back. Not while stopping: the goodbye holds `holder_start` until this link ends.
        let stopping = || self.lock().stopping || self.restart.load(std::sync::atomic::Ordering::SeqCst);
        let mut relink = !matches!(ended, Ok(Ok(false))) && !stopping();
        let _starting = relink.then(|| self.holder_start.lock().unwrap_or_else(|p| p.into_inner()));
        relink &= !stopping(); // a stop that began meanwhile
        let mut st = self.lock();
        let Some(at) = st.holders.iter().position(|l| l.instance == instance) else { return };
        // Kept to the end: dropping it wakes a goodbye, which must find the sweep below counted.
        let link = st.holders.remove(at);
        st.drop_fallback_requests(&instance);
        let current = link.current;
        let pid = link.pid;
        let cause = match &ended {
            Ok(Ok(_)) => std::borrow::Cow::Borrowed("EOF"),
            Ok(Err(error)) => format!("read error: {error}").into(),
            Err(_) => "reader panic".into(),
        };
        if relink {
            drop(st);
            // Fully closed first (its writer holds a copy): an older holder stuck
            // writing to us only lets go when our end is gone, not just shut down.
            drop(link);
            drop(reader);
            if let Ok(stream) = platform::connect(&socket)
                && !self.relink(stream, &instance, &socket, pid, &cause)
            {
                return;
            }
            st = self.lock();
        }
        // The holder is gone (drained, or died), and with it every program it ran.
        let theirs: Vec<u32> = st
            .reg
            .terminals
            .values()
            .filter(|t| (t.is_live() || t.state == "waking") && t.holder.as_deref() == Some(instance.as_str()))
            .map(|t| t.id())
            .collect();
        // A holder that ends with a request of ours unread resets the link instead of closing it.
        let closed = match &ended {
            Ok(Ok(_)) => true,
            Ok(Err(error)) => error.kind() == io::ErrorKind::ConnectionReset,
            Err(_) => false,
        };
        let expectation = if !current && theirs.is_empty() && closed { "expected drain" } else { "unexpected" };
        holder_log::ended(Some(pid), Some(&instance), cause, theirs.len(), expectation);
        st.reg.holder_pids.remove(&instance);
        // Its programs may have outlived it (closing the PTY is only a hangup).
        self.sweep_in_background(theirs.iter().filter_map(|id| st.reg.terminals[id].scope.clone()).collect());
        for id in theirs {
            if st.reg.terminals[&id].state == "waking" {
                self.spawn_result(&mut st, &instance, id, Err("holder lost during wake".into()));
            } else {
                self.record_finish(&mut st, id, Exit { code: None, signal: None }, "holder_lost");
            }
        }
        if current {
            for (_, tx) in st.pending.drain() {
                let _ = tx.send(Err("the holder exited".into()));
            }
        }
        self.save(&st);
        self.changed.notify_waiters();
    }

    /// Takes over a holder that still answers after our reading of it failed. If
    /// that fails too (a panic replaying its tails), or keeps happening, it is left
    /// alone: its programs run on, for the next core start to adopt. Returns whether
    /// the holder turned out to be gone, so that its terminals are lost.
    fn relink(
        self: &Arc<Self>,
        stream: UnixStream,
        instance: &str,
        socket: &std::path::Path,
        pid: u32,
        cause: &str,
    ) -> bool {
        let last = self.lock().relinked.insert(instance.into(), Instant::now());
        let ours = stream.try_clone();
        // A holder that doesn't answer must not keep `holder_start` (runs, stops) waiting:
        // past the deadline its link is cut, which ends the wait (no read timeouts on Windows).
        // Only the handshake is timed: what follows it is ours, however slow.
        let (answered, waiting) = mpsc::channel::<()>();
        if let Ok(watch) = stream.try_clone() {
            std::thread::spawn(move || {
                if waiting.recv_timeout(RELINK_WAIT) == Err(mpsc::RecvTimeoutError::Timeout) {
                    let _ = watch.shutdown(std::net::Shutdown::Both);
                }
            });
        }
        let taken = last.is_none_or(|at| at.elapsed() >= RELINK_GAP)
            && matches!(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.take_over(
                    stream,
                    false,
                    socket,
                    Some(answered)
                ))),
                Ok(Ok(Some(_)))
            );
        if taken {
            holder_log::ended(Some(pid), Some(instance), format_args!("{cause}; reconnected"), 0, "unexpected");
            return false;
        }
        // A killed holder closes its links before its listener. In between, our connect
        // still succeeds, but nobody will ever answer it.
        if holder_is_gone(socket) {
            self.lock().holders.retain(|l| l.instance != instance);
            return true;
        }
        holder_log::ended(
            Some(pid),
            Some(instance),
            format_args!("{cause}; relink failed; terminals wait for next core start"),
            0,
            "unexpected",
        );
        // Closed, so the holder sees us leave instead of waiting on a link nobody reads.
        if let Ok(ours) = ours {
            let _ = ours.shutdown(std::net::Shutdown::Both);
        }
        let mut st = self.lock();
        st.holders.retain(|l| l.instance != instance);
        st.disconnected.insert(instance.into(), socket.to_path_buf());
        false
    }

    /// Handles the holder's frames until it says goodbye (true) or the link ends (false).
    fn holder_frames(self: &Arc<Self>, reader: &mut BufReader<UnixStream>, instance: &str) -> io::Result<bool> {
        while let Some((kind, id, payload)) = proto::read(reader)? {
            let mut st = self.lock();
            match kind {
                proto::OUTPUT => self.output(&mut st, id, &payload),
                proto::SPAWNED | proto::SPAWN_FAILED => {
                    let result = if kind == proto::SPAWNED {
                        proto::parse::<proto::Spawned>(&payload).map(|s| s.pid).map_err(|e| e.to_string())
                    } else {
                        Err(proto::parse::<proto::SpawnFailed>(&payload).map_or_else(|e| e.to_string(), |f| f.error))
                    };
                    self.spawn_result(&mut st, instance, id, result);
                }
                proto::EXITED => {
                    if let Ok(exit) = proto::parse::<Exit>(&payload) {
                        self.finish(&mut st, id, exit);
                    }
                }
                proto::FOREGROUND_IS => {
                    let pgid = proto::parse::<proto::Foreground>(&payload).map_or(-1, |f| f.pgid);
                    for tx in st.foreground.remove(&id).unwrap_or_default() {
                        let _ = tx.send(pgid);
                    }
                }
                proto::PROCESS_IS => {
                    if let Ok(reply) = proto::parse::<proto::ProcessReply>(&payload)
                        && let Some(tx) = st.process_requests.remove(&reply.request)
                    {
                        let _ = tx.send(reply);
                    }
                }
                proto::FALLBACK_CONTROL_IS => self.fallback_reply(&mut st, id, instance, proto::parse(&payload)?),
                proto::FALLBACK_STARTED => {
                    self.fallback_started(&mut st, id, instance, &proto::parse(&payload)?);
                }
                proto::BYE => {
                    // It said goodbye: it takes no more work from us.
                    if let Some(at) = st.holders.iter().position(|l| l.instance == instance) {
                        let _ = st.holders.remove(at).bye.send(());
                    }
                    st.drop_fallback_requests(instance);
                    return Ok(true);
                }
                _ => {}
            }
        }
        Ok(false)
    }

    pub(super) fn spawn_result(&self, st: &mut State, instance: &str, id: u32, result: Result<u32, String>) {
        if st.reg.terminals.get(&id).is_some_and(|t| t.state == "waking") {
            let t = st.reg.terminals.get_mut(&id).expect("waking terminal");
            let outcome = match result {
                Ok(pid) => {
                    t.state = "live".into();
                    t.pid = Some(pid);
                    if let Some(resume) = &mut t.resume {
                        resume.set_root(pid);
                    }
                    t.program_started_ms = Some(now_ms());
                    t.activity_ms = now_ms();
                    t.reason = None;
                    t.recovery_woke();
                    t.exit_fallback_started = None;
                    let wake_attempt_id = t.wake_attempt_id.take();
                    let started = t.clone();
                    self.emit(st, "woke", id, serde_json::json!({"pid": pid, "wake_attempt_id": wake_attempt_id}));
                    let _ = self.jobs.send(crate::notes::Job::Notes(id));
                    st.last_output.remove(&id);
                    for v in st.viewers.remove(&id).unwrap_or_default() {
                        v.conn.with(|out| out.finish(v.channel, br#"{"reason":"woke"}"#));
                    }
                    Ok(started)
                }
                Err(reason) => {
                    t.state = "asleep".into();
                    t.pid = None;
                    t.holder = None;
                    t.wake_error = Some(reason.clone());
                    t.resume = None;
                    let data = serde_json::json!({"reason": reason, "wake_attempt_id": t.wake_attempt_id});
                    self.emit(st, "wake_failed", id, data);
                    self.wake_failed_news(st, id);
                    Err(crate::rpc::RpcError::new("spawn_failed", reason, "check the recovery command"))
                }
            };
            if let Some(tx) = st.wake_ops.remove(&id) {
                tx.send_replace(Some(outcome));
            }
            self.save(st);
            self.changed.notify_waiters();
            return;
        }
        // Recorded here, on the thread that also handles exits, so `created`
        // always comes before `finished`.
        let waiting = st.pending.get(&id).is_some_and(|tx| !tx.is_closed());
        let result = match (result, st.reg.terminals.get_mut(&id)) {
            (Ok(pid), Some(t)) if t.is_live() => {
                let restarted = t.reason.is_some();
                t.pid = Some(pid);
                if let Some(resume) = &mut t.resume {
                    resume.set_root(pid);
                }
                t.program_started_ms = Some(now_ms());
                t.reason = None;
                t.exit_code = None;
                t.signal = None;
                // Only a confirmed recovery launch supersedes the fallback shell's history.
                if t.recovering {
                    t.exit_fallback_started = None;
                }
                let created = t.clone();
                let public = serde_json::to_value(crate::terminals::Public(created.clone())).unwrap_or_default();
                self.emit(st, if restarted { "restarted" } else { "created" }, id, public);
                self.recovery_spawned(st, id, !restarted);
                self.save(st);
                Ok(created)
            }
            (Ok(_), _) => {
                // Its run gave up waiting: nobody can address it, so it must not live.
                if let Some(link) = st.holders.iter().find(|l| l.instance == instance) {
                    link.send(&proto::json_frame(proto::SIGNAL, id, &proto::Signal { signal: signal::KILL }));
                    link.send(&proto::frame(proto::RELEASE, id, &[]));
                }
                Err("removed while starting".into())
            }
            (Err(e), Some(t)) if t.is_live() && (t.reason.is_some() || !waiting) => {
                self.spawn_failed(st, id, &e);
                Err(e)
            }
            (Err(e), _) => Err(e),
        };
        if let Some(tx) = st.pending.remove(&id) {
            let _ = tx.send(result);
        }
    }
}

/// Nobody listens at a holder's socket any more, so the holder has ended.
fn holder_is_gone(socket: &std::path::Path) -> bool {
    platform::connect(socket).is_err_and(|err| means_gone(&err))
}

/// Why a connect failed: the holder is gone, or another program has its old port.
fn means_gone(err: &io::Error) -> bool {
    matches!(err.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound | io::ErrorKind::InvalidData)
}
