use super::*;
use crate::recovery::{RecoveryErrorKind, RecoveryState};
use crate::runtime::recovery::Ended;

fn kept(core: &Core, state: RecoveryState, started: Option<u64>) -> u32 {
    let mut st = core.lock();
    let id = st
        .reg
        .create(
            crate::terminals::NewTerminal { argv: vec!["shell".into()], keep: true, ..Default::default() },
            now_ms(),
        )
        .unwrap();
    let t = st.reg.terminals.get_mut(&id).unwrap();
    t.arm_recovery(vec!["pi".into()], None, Default::default());
    t.recovery.as_mut().unwrap().state = state;
    t.pid = Some(7);
    t.holder = Some("holder".into());
    t.program_started_ms = started;
    id
}

fn end(core: &Core, id: u32, reason: &str, exit: Exit) -> Ended {
    core.recovery_exit(&mut core.lock(), id, exit, reason)
}

fn record(core: &Core, id: u32) -> Option<crate::recovery::Recovery> {
    core.lock().reg.terminals[&id].recovery.clone()
}

#[test]
fn an_exit_before_the_program_was_stable_is_a_failed_attempt_and_after_it_a_deliberate_end() {
    let (core, root) = test_core();
    let exit = Exit { code: Some(1), signal: None };
    let early = kept(&core, RecoveryState::Running, Some(now_ms()));
    let ended = end(&core, early, "exited", exit);
    assert_eq!((ended.reason.as_str(), ended.failed), ("exited_early", true));
    let r = record(&core, early).unwrap();
    assert_eq!((r.state, r.attempts), (RecoveryState::Backoff, 1));
    let error = r.error.unwrap();
    assert_eq!((error.kind, error.exit_code), (RecoveryErrorKind::ExitedEarly, Some(1)));

    let stable = kept(&core, RecoveryState::Running, Some(now_ms() - 3_600_000));
    let ended = end(&core, stable, "exited", exit);
    assert_eq!((ended.reason.as_str(), ended.failed), ("exited", false));
    assert!(record(&core, stable).is_none(), "a deliberate exit forgets the record");

    let first = kept(&core, RecoveryState::Armed, Some(now_ms()));
    assert!(!end(&core, first, "exited", exit).failed, "a first run is not an attempt");
    assert!(record(&core, first).is_none());
    remove_root(root);
}

#[test]
fn a_new_command_during_an_unproven_attempt_outlives_the_end_of_the_old_program() {
    let (core, root) = test_core();
    let exit = Exit { code: Some(7), signal: None };
    let change = |id: u32| {
        assert!(core.lock().reg.terminals.get_mut(&id).unwrap().arm_recovery_command(vec!["fixed".into()]));
    };
    for state in [RecoveryState::Launching, RecoveryState::Running] {
        let id = kept(&core, state, Some(now_ms()));
        change(id);
        let ended = end(&core, id, "exited", exit);
        assert_eq!((ended.reason.as_str(), ended.failed), ("exited_early", true), "{state:?}");
        let r = record(&core, id).expect("the new record stays");
        assert_eq!((r.command[0].as_str(), r.state, r.revision), ("fixed", RecoveryState::Backoff, 2));
    }
    let stable = kept(&core, RecoveryState::Running, Some(now_ms() - 3_600_000));
    core.lock().reg.terminals.get_mut(&stable).unwrap().recovery.as_mut().unwrap().stable(now_ms());
    change(stable);
    assert!(!end(&core, stable, "exited", exit).failed, "a stable program ends deliberately");
    assert!(record(&core, stable).is_none());
    remove_root(root);
}

#[test]
fn a_loss_is_a_failure_only_before_the_program_was_stable_and_a_kill_forgets_the_record() {
    let (core, root) = test_core();
    let none = Exit { code: None, signal: None };
    let launching = kept(&core, RecoveryState::Launching, None);
    let ended = end(&core, launching, "stopped_by_restart", none);
    assert_eq!((ended.reason.as_str(), ended.failed), ("stopped_by_restart", true));
    assert_eq!(record(&core, launching).unwrap().error.unwrap().kind, RecoveryErrorKind::HolderLost);

    let stable = kept(&core, RecoveryState::Running, Some(now_ms() - 3_600_000));
    assert!(!end(&core, stable, "holder_lost", none).failed);
    let r = record(&core, stable).unwrap();
    assert_eq!((r.state, r.attempts), (RecoveryState::Armed, 0));

    let killed = kept(&core, RecoveryState::Running, Some(now_ms()));
    end(&core, killed, "killed", none);
    assert!(record(&core, killed).is_none());
    remove_root(root);
}

#[test]
fn a_program_that_ended_already_does_not_count_twice() {
    let (core, root) = test_core();
    let id = kept(&core, RecoveryState::Backoff, None);
    {
        let mut st = core.lock();
        let t = st.reg.terminals.get_mut(&id).unwrap();
        (t.pid, t.holder) = (None, None);
        t.recovery.as_mut().unwrap().attempts = 3;
    }
    let ended = end(&core, id, "server_stop", Exit { code: None, signal: None });
    assert!(!ended.failed);
    let r = record(&core, id).unwrap();
    assert_eq!((r.state, r.attempts), (RecoveryState::Backoff, 3), "a stop does not touch a waiting record");
    remove_root(root);
}
