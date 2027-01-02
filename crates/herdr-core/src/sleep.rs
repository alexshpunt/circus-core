//! Deliberate sleep, wake and restart of recoverable kept terminals.
use crate::holder_proto as proto;
use crate::rpc::{LiveChildBlocker, LiveChildRefusal, RpcError};
use crate::runtime::{Core, State, WakeReceiver, now_ms};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A background process can run for days, and a look for it reads the environment of every process.
const LOOK_AGAIN: Duration = Duration::from_secs(10);

// Reserve under the state lock, even before a restart has finished sleeping.
fn reserve_wake(st: &mut State, id: u32) -> WakeReceiver {
    st.wake_ops.entry(id).or_insert_with(|| tokio::sync::watch::channel(None).0).subscribe()
}

fn eligible(st: &State, id: u32) -> Result<(), RpcError> {
    let t = st.reg.terminals.get(&id).ok_or_else(|| RpcError::new("not_found", "terminal removed", ""))?;
    let why = if !t.is_live() || t.pid.is_none() || t.sleeping {
        Some("its program is not running")
    } else if !t.has_kept_recovery() {
        Some("it has no kept recovery command")
    } else if t.hold {
        Some("it is held awake")
    } else if st.gates.get(&id).is_some_and(|gate| gate.busy()) {
        Some("input is being delivered")
    } else if t.status.as_ref().is_some_and(|s| !matches!(s.state.as_str(), "idle" | "done")) {
        Some("its status is not idle or done")
    } else {
        None
    };
    let refusal = |reason| {
        RpcError::new("not_eligible", format!("{} cannot sleep: {reason}", t.address), "try again when it is idle")
    };
    if let Some(reason) = why {
        return Err(refusal(reason));
    }
    if let Some(details) = live_children(st, &t.address) {
        let mut err = refusal("it has a live child");
        err.live_child = Some(Box::new(details));
        return Err(err);
    }
    Ok(())
}

fn live_children(st: &State, parent: &str) -> Option<LiveChildRefusal> {
    // The local registry is keyed by numeric terminal ID. Mirrors are grouped
    // by machine ID, so compare their caller-visible addresses explicitly.
    let mut local =
        st.reg.terminals.values().filter(|child| {
            child.parent.as_deref() == Some(parent) && matches!(child.state.as_str(), "live" | "waking")
        });
    let first_local = local.next();
    let mut blocker_count = usize::from(first_local.is_some()) + local.count();
    let first_mirrored = st
        .mirrors
        .values()
        .flat_map(|records| records.iter())
        .filter(|(_, child)| child["parent"] == parent && matches!(child["state"].as_str(), Some("live" | "waking")))
        .inspect(|_| blocker_count += 1)
        .min_by_key(|(address, _)| *address);
    let blocker = if let Some(child) = first_local {
        LiveChildBlocker {
            terminal: child.address.clone(),
            name: child.name.clone(),
            program: blocker_program(
                child.foreground.as_ref().map(|f| f.name.as_str()),
                child.argv.first().map(String::as_str),
            ),
        }
    } else {
        let (address, child) = first_mirrored?;
        LiveChildBlocker {
            terminal: address.clone(),
            name: child["name"].as_str().map(String::from),
            program: blocker_program(child["foreground"]["name"].as_str(), child["argv"][0].as_str()),
        }
    };
    Some(LiveChildRefusal { blocker, blocker_count })
}

/// The terminals whose rest has not begun: they are held awake, never sleep, or have a live child.
fn busy(st: &State) -> HashSet<u32> {
    let local = st.reg.terminals.values().filter(|t| matches!(t.state.as_str(), "live" | "waking"));
    let mirrored = st
        .mirrors
        .values()
        .flat_map(|records| records.values())
        .filter(|child| matches!(child["state"].as_str(), Some("live" | "waking")));
    let parents: HashSet<&str> = local
        .filter_map(|t| t.parent.as_deref())
        .chain(mirrored.filter_map(|child| child["parent"].as_str()))
        .collect();
    st.reg
        .terminals
        .values()
        .filter(|t| t.effective_sleep_after == 0 || t.hold || parents.contains(t.address.as_str()))
        .map(|t| t.id())
        .collect()
}

fn blocker_program(foreground: Option<&str>, argv0: Option<&str>) -> Option<String> {
    fn basename(path: &str) -> Option<&str> {
        // A mirrored process can use a different path syntax from this core.
        let path = match path.as_bytes() {
            [drive, b':', ..] if drive.is_ascii_alphabetic() => &path[2..],
            _ => path,
        };
        path.rsplit(['/', '\\']).next().filter(|name| !matches!(*name, "" | "." | ".."))
    }
    foreground.and_then(basename).or_else(|| argv0.and_then(basename)).map(String::from)
}

impl Core {
    pub(crate) async fn sleep_terminal(self: &Arc<Self>, id: u32) -> Result<crate::terminals::Terminal, RpcError> {
        self.refuse_for_background(id).await?;
        self.begin_sleep(id, false)?;
        let core = self.clone();
        tokio::spawn(async move { core.finish_sleep_task(id).await })
            .await
            .map_err(|e| RpcError::internal(e.to_string()))?
    }

    /// Refuses the sleep while a process runs that left the program, such as one behind `nohup`: the sleep would end it,
    /// and nobody would tell the agent that started it.
    async fn refuse_for_background(&self, id: u32) -> Result<(), RpcError> {
        let (address, program, scope) = {
            let st = self.lock();
            eligible(&st, id)?;
            let t = &st.reg.terminals[&id];
            (t.address.clone(), t.pid.expect("an eligible terminal has a program"), t.scope.clone().unwrap_or_default())
        };
        let socket = self.paths.socket.display().to_string();
        tokio::task::spawn_blocking(move || {
            let Some(pid) = crate::sweep::detached(program as i32, &scope, &address, &socket).into_iter().min() else {
                return Ok(());
            };
            let name = crate::foreground::process_name(pid).unwrap_or_else(|| "a process".into());
            Err(RpcError::new(
                "not_eligible",
                format!("{address} cannot sleep: {name} (pid {pid}) runs in the background"),
                "wait for its end, or end it",
            ))
        })
        .await
        .map_err(|e| RpcError::internal(e.to_string()))?
    }

    fn begin_sleep(&self, id: u32, automatic: bool) -> Result<(), RpcError> {
        let mut st = self.lock();
        eligible(&st, id)?;
        let t = &st.reg.terminals[&id];
        if automatic
            && (t.effective_sleep_after == 0
                || now_ms().saturating_sub(t.activity_ms) < t.effective_sleep_after.saturating_mul(1000))
        {
            return Err(RpcError::new("not_eligible", "the terminal was active", "wait for it to become idle"));
        }
        self.mark_sleeping(&mut st, id)
    }

    fn mark_sleeping(&self, st: &mut State, id: u32) -> Result<(), RpcError> {
        let snapshot = st
            .screens
            .get(&id)
            .and_then(|s| s.snapshot())
            .ok_or_else(|| RpcError::new("unavailable", "cannot snapshot the terminal screen", "retry sleep"))?;
        crate::paths::write_atomic(&self.snapshot_path(id), &snapshot)
            .map_err(|e| RpcError::internal(e.to_string()))?;
        st.reg.terminals.get_mut(&id).expect("eligible terminal").sleeping = true;
        st.sleep_ops.insert(id);
        self.save(st);
        Ok(())
    }

    async fn finish_sleep_task(self: Arc<Self>, id: u32) -> Result<crate::terminals::Terminal, RpcError> {
        let result = self.end_sleeping_program(id).await;
        let asleep = {
            let mut st = self.lock();
            st.sleep_ops.remove(&id);
            if let Err(error) = result {
                if let Some(tx) = st.wake_ops.remove(&id) {
                    tx.send_replace(Some(Err(error.clone())));
                }
                return Err(error);
            }
            self.complete_sleep(&mut st, id);
            // It was idle when the sleep began. An agent that its user stopped since then is idle again.
            let is_cut = st.reg.terminals[&id].status.as_ref().is_some_and(|s| s.state == "working");
            if is_cut && !st.wake_ops.contains_key(&id) {
                st.cut_turns.insert(id);
                let _ = self.jobs.send(crate::notes::Job::Notes(id));
            }
            let asleep = st.reg.terminals[&id].clone();
            if let Some(operation) = st.wake_ops.get(&id).map(|tx| tx.subscribe()) {
                self.clear_sleep_hold(&mut st, id);
                self.begin_wake(&mut st, id, operation);
            }
            asleep
        };
        self.flush_saved().await?;
        Ok(asleep)
    }

    async fn end_sleeping_program(&self, id: u32) -> Result<(), RpcError> {
        self.flush_saved().await?;
        let holder = self.lock().reg.terminals.get(&id).is_some_and(|t| t.holder.is_some());
        if holder {
            self.kill(&[id]).await;
        }
        let (ended, scope) = {
            let st = self.lock();
            let t = st.reg.terminals.get(&id).ok_or_else(|| RpcError::new("not_found", "terminal removed", ""))?;
            (t.sleeping && t.holder.is_none(), t.scope.clone())
        };
        if !ended {
            return Err(RpcError::new("unavailable", "the program did not end", "retry sleep"));
        }
        if let Some(scope) = scope {
            tokio::task::spawn_blocking(move || crate::sweep::sweep(&[scope]))
                .await
                .map_err(|e| RpcError::internal(e.to_string()))?;
        }
        Ok(())
    }

    /// The holder has drained the final output before reporting the exit.
    pub(crate) fn finish_sleep(&self, st: &mut State, id: u32) {
        if let (Some(relay), Some(screen)) = (st.relays.get_mut(&id), st.screens.get_mut(&id)) {
            relay.flush(screen);
        }
        self.queue_resize_paints(st, id, None);
        if let Some(snapshot) = st.screens.get(&id).and_then(|s| s.snapshot())
            && let Err(e) = crate::paths::write_atomic(&self.snapshot_path(id), &snapshot)
        {
            eprintln!("core: cannot save sleeping terminal screen: {e}");
        }
        let at = now_ms();
        let t = st.reg.terminals.get_mut(&id).expect("sleeping terminal");
        if let Some(resume) = t.resume.take() {
            crate::resume::remove_launch(&self.paths.state, resume.launch.as_deref());
        }
        if let Some(f) = &t.foreground {
            t.last_cwd = Some(f.cwd.clone());
        }
        t.foreground = None;
        t.pid = None;
        t.holder = None;
        t.reason = None;
        for v in st.viewers.remove(&id).unwrap_or_default() {
            v.conn.with(|out| out.finish(v.channel, json!({"reason": "slept", "at": at}).to_string().as_bytes()));
        }
        st.relays.remove(&id);
        self.save(st);
        self.changed.notify_waiters();
    }

    fn complete_sleep(&self, st: &mut State, id: u32) {
        let t = st.reg.terminals.get_mut(&id).expect("sleeping terminal");
        if !t.sleeping {
            return;
        }
        let at = now_ms();
        t.state = "asleep".into();
        t.sleeping = false;
        t.slept_at = Some(at);
        t.wake_attempt_id = None;
        t.scope = None;
        self.emit(st, "slept", id, json!({"at": at}));
        self.save(st);
        self.changed.notify_waiters();
    }

    fn wake_failed(&self, id: u32, operation: &WakeReceiver, error: RpcError) {
        let mut st = self.lock();
        if !st.wake_ops.get(&id).is_some_and(|tx| tx.subscribe().same_channel(operation)) {
            return;
        }
        if let Some(t) = st.reg.terminals.get_mut(&id).filter(|t| t.state == "waking") {
            t.state = "asleep".into();
            t.holder = None;
            t.pid = None;
            t.wake_error = Some(error.message.clone());
            t.resume = None;
            let data = json!({"reason": error.message, "wake_attempt_id": t.wake_attempt_id});
            self.emit(&mut st, "wake_failed", id, data);
            self.wake_failed_news(&mut st, id);
            self.save(&st);
            self.changed.notify_waiters();
        }
        if let Some(tx) = st.wake_ops.remove(&id) {
            tx.send_replace(Some(Err(error)));
        }
    }

    /// A lost terminal that waits for its next recovery attempt: the next one is now.
    fn retry_now(&self, id: u32) -> bool {
        let mut st = self.lock();
        let Some(t) = st.reg.terminals.get_mut(&id) else { return false };
        let lost = t.keep && t.is_live() && !t.sleeping && t.pid.is_none() && t.holder.is_none();
        match t.recovery.as_mut().filter(|_| lost) {
            Some(recovery) => {
                recovery.next_attempt_ms = Some(now_ms());
                true
            }
            None => false,
        }
    }

    pub(crate) async fn restart_terminal(self: &Arc<Self>, id: u32) -> Result<crate::terminals::Terminal, RpcError> {
        if self.retry_now(id) {
            // Nothing runs: there is no program to end first, so the attempt starts at once.
            self.relaunch_all(vec![id], false, false).await;
            self.wait_for(Duration::from_secs(10), |st| {
                st.reg.terminals.get(&id).is_none_or(|t| t.pid.is_some() || t.holder.is_none())
            })
            .await;
            return self
                .lock()
                .reg
                .terminals
                .get(&id)
                .cloned()
                .ok_or_else(|| RpcError::new("not_found", "terminal removed", ""));
        }
        let result = {
            let mut st = self.lock();
            let t = st.reg.terminals.get(&id).ok_or_else(|| RpcError::new("not_found", "terminal removed", ""))?;
            if !t.has_kept_recovery() || !matches!(t.state.as_str(), "live" | "asleep" | "waking") {
                return Err(RpcError::new(
                    "not_eligible",
                    "only an unfinished kept terminal with a recovery command can restart",
                    "set a recovery command on a kept terminal",
                ));
            }
            if t.sleeping {
                let operation = reserve_wake(&mut st, id);
                if st.sleep_ops.insert(id) {
                    tokio::spawn(self.clone().finish_sleep_task(id));
                }
                operation
            } else if t.state == "waking" {
                if t.hold {
                    self.clear_sleep_hold(&mut st, id);
                }
                st.wake_ops[&id].subscribe()
            } else if t.state == "asleep" {
                self.clear_sleep_hold(&mut st, id);
                let operation = reserve_wake(&mut st, id);
                self.begin_wake(&mut st, id, operation.clone());
                operation
            } else {
                if st.killing.contains(&id) || (t.pid.is_none() && t.holder.is_some()) {
                    return Err(RpcError::new("unavailable", "terminal is changing process", "retry restart"));
                }
                self.mark_sleeping(&mut st, id)?;
                // Dropping the gate cancels its delivery; its remaining keys
                // must never go to the recovery process.
                st.gates.remove(&id);
                st.stitching.remove(&id);
                st.stitched.remove(&id);
                let operation = reserve_wake(&mut st, id);
                tokio::spawn(self.clone().finish_sleep_task(id));
                operation
            }
        };
        self.wait_wake(result).await
    }

    pub(crate) async fn wake_terminal(self: &Arc<Self>, id: u32) -> Result<crate::terminals::Terminal, RpcError> {
        let result = {
            let mut st = self.lock();
            if let Some(result) = self.wake_if_needed(&mut st, id) {
                result
            } else {
                let t = st.reg.terminals.get(&id).ok_or_else(|| RpcError::new("not_found", "terminal removed", ""))?;
                if t.is_live() && !t.sleeping {
                    return Ok(t.clone());
                }
                return Err(RpcError::new("not_eligible", "terminal is not asleep", "wake an asleep terminal"));
            }
        };
        self.wait_wake(result).await
    }

    pub(crate) async fn wake_for_send(self: &Arc<Self>, id: u32) -> Result<(), RpcError> {
        let result = self.wake_if_needed(&mut self.lock(), id);
        if let Some(result) = result {
            self.wait_wake(result).await?;
        }
        Ok(())
    }

    fn wake_if_needed(self: &Arc<Self>, st: &mut State, id: u32) -> Option<WakeReceiver> {
        if let Some(tx) = st.wake_ops.get(&id) {
            return Some(tx.subscribe());
        }
        if st.reg.terminals.get(&id)?.state != "asleep" {
            return None;
        }
        let operation = reserve_wake(st, id);
        self.begin_wake(st, id, operation.clone());
        Some(operation)
    }

    fn clear_sleep_hold(&self, st: &mut State, id: u32) {
        let t = st.reg.terminals.get_mut(&id).expect("resolved terminal");
        t.hold = false;
        let data = crate::api::sleep_options_data(t);
        self.emit(st, "sleep_options", id, data);
        self.save(st);
    }

    fn begin_wake(self: &Arc<Self>, st: &mut State, id: u32, operation: WakeReceiver) {
        let t = st.reg.terminals.get_mut(&id).expect("resolved terminal");
        let wake_attempt_id = crate::platform::random_hex();
        t.state = "waking".into();
        t.wake_error = None;
        t.wake_attempt_id = Some(wake_attempt_id.clone());
        t.recovering = false;
        self.emit(st, "waking", id, json!({"wake_attempt_id": wake_attempt_id}));
        self.save(st);
        self.changed.notify_waiters();

        let core = self.clone();
        tokio::spawn(async move {
            if let Err(error) = core.launch_wake(id, &operation).await {
                core.wake_failed(id, &operation, error);
            }
        });
    }

    async fn wait_wake(&self, mut result: WakeReceiver) -> Result<crate::terminals::Terminal, RpcError> {
        let outcome = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(outcome) = result.borrow_and_update().clone() {
                    return outcome;
                }
                if result.changed().await.is_err() {
                    return Err(RpcError::new(
                        "unavailable",
                        "wake operation ended without a result",
                        "check the terminal",
                    ));
                }
            }
        })
        .await
        .unwrap_or_else(|_| {
            Err(RpcError::new(
                "unavailable",
                "holder did not report wake completion",
                "check the terminal before retrying",
            ))
        });
        self.flush_saved().await?;
        outcome
    }

    async fn launch_wake(self: &Arc<Self>, id: u32, operation: &WakeReceiver) -> Result<(), RpcError> {
        self.flush_saved().await?;
        self.ensure_holder().await.map_err(|e| RpcError::new("unavailable", e.to_string(), "retry wake"))?;
        let base = crate::platform::program_env().await;
        let spawn = {
            let mut st = self.lock();
            if !st.wake_ops.get(&id).is_some_and(|tx| tx.subscribe().same_channel(operation)) {
                return Ok(());
            }
            let holder =
                st.current().ok_or_else(|| RpcError::new("unavailable", "no holder", "retry wake"))?.instance.clone();
            let t = st
                .reg
                .terminals
                .get(&id)
                .filter(|t| t.state == "waking")
                .ok_or_else(|| RpcError::new("not_found", "terminal removed or no longer waking", ""))?;
            let recovery = t
                .recovery
                .clone()
                .filter(|r| !r.command.is_empty())
                .ok_or_else(|| RpcError::new("not_eligible", "no recovery command", "set a recovery command"))?;
            if let Some((_, message)) = recovery.precheck() {
                return Err(RpcError::new("spawn_failed", message, "check the recovery command and folder"));
            }
            let cwd = recovery.folder.clone().unwrap_or_else(|| {
                t.last_cwd
                    .as_ref()
                    .filter(|p| std::path::Path::new(p).is_dir())
                    .cloned()
                    .unwrap_or_else(|| t.cwd.clone())
            });
            // The record's own overrides win over what the launcher sent.
            let mut overrides = t.restart_env.clone();
            overrides.extend(recovery.env.clone());
            let env = crate::api::child_env(base, overrides, t.restart_env_replace);
            let resume = crate::resume::Resume::new(&self.paths.state);
            let (env, scope) = crate::api::terminal_env(self, id, &cwd, env, resume.as_ref());
            let argv = recovery.command;
            let (cols, rows) = (t.cols, t.rows);
            if let std::collections::hash_map::Entry::Vacant(entry) = st.screens.entry(id) {
                let screen = std::fs::read(self.snapshot_path(id))
                    .ok()
                    .and_then(|b| ghostty_vt::Terminal::restore(&b, self.history_bytes()))
                    .ok_or_else(|| {
                        RpcError::new("unavailable", "the frozen screen is missing", "inspect the terminal state")
                    })?;
                entry.insert(screen);
            }
            let t = st.reg.terminals.get_mut(&id).expect("waking terminal");
            t.holder = Some(holder);
            t.scope = Some(scope);
            t.resume = resume;
            self.save(&st);
            proto::Spawn { argv, env, cwd, cols, rows }
        };
        self.flush_saved().await?;
        let st = self.lock();
        if !st.wake_ops.get(&id).is_some_and(|tx| tx.subscribe().same_channel(operation)) {
            return Ok(());
        }
        let link = st.link(id).ok_or_else(|| RpcError::new("unavailable", "holder disconnected", "retry wake"))?;
        link.send(&proto::json_frame(proto::SPAWN, id, &spawn));
        Ok(())
    }

    pub(crate) async fn auto_sleep(self: Arc<Self>) {
        let mut kept_awake: HashMap<u32, Instant> = HashMap::new();
        // The end of a child or of other work often starts the next turn of an agent. So the rest begins there, and not
        // at the last activity, which can be long ago. What ended while no core ran is not known, so the start counts too.
        let began = now_ms();
        let mut last_busy: HashMap<u32, u64> = HashMap::new();
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            kept_awake.retain(|_, looked| looked.elapsed() < LOOK_AGAIN);
            let ids = {
                let st = self.lock();
                let now = now_ms();
                last_busy.retain(|id, _| st.reg.terminals.contains_key(id));
                last_busy.extend(busy(&st).into_iter().map(|id| (id, now)));
                let rests_since = |t: &crate::terminals::Terminal| {
                    t.activity_ms.max(last_busy.get(&t.id()).copied().unwrap_or(began))
                };
                st.reg
                    .terminals
                    .values()
                    .filter(|t| {
                        t.effective_sleep_after > 0
                            && now.saturating_sub(rests_since(t)) >= t.effective_sleep_after.saturating_mul(1000)
                            && !kept_awake.contains_key(&t.id())
                            && eligible(&st, t.id()).is_ok()
                    })
                    .map(|t| t.id())
                    .collect::<Vec<_>>()
            };
            for id in ids {
                if self.refuse_for_background(id).await.is_err() {
                    kept_awake.insert(id, Instant::now());
                    continue;
                }
                if self.begin_sleep(id, true).is_ok() {
                    tokio::spawn(self.clone().finish_sleep_task(id));
                }
            }
            let pending = {
                let mut st = self.lock();
                let ids = st
                    .reg
                    .terminals
                    .values()
                    .filter(|t| t.sleeping && !st.sleep_ops.contains(&t.id()))
                    .map(|t| t.id())
                    .collect::<Vec<_>>();
                st.sleep_ops.extend(ids.iter().copied());
                ids
            };
            for id in pending {
                tokio::spawn(self.clone().finish_sleep_task(id));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::blocker_program;

    #[test]
    fn child_program_is_only_a_basename_even_for_nonlocal_paths() {
        assert_eq!(
            blocker_program(Some(r"C:\path/private\watcher.exe"), Some("/bin/launcher")).as_deref(),
            Some("watcher.exe")
        );
        assert_eq!(blocker_program(None, Some(r"C:\path\my app.exe")).as_deref(), Some("my app.exe"));
        assert_eq!(blocker_program(None, Some("C:watcher.exe")).as_deref(), Some("watcher.exe"));
        assert_eq!(blocker_program(None, None), None);
    }
}
