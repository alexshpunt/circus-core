// Circus Core and Herdr Core on one machine, and the move of an older Circus Core to its own names.
#![cfg(target_os = "linux")]

mod common;
use common::*;
use std::fs;
use std::path::Path;
use std::process::Stdio;

fn copy(program: &Path) {
    fs::create_dir_all(program.parent().unwrap()).unwrap();
    fs::copy(BIN, program).unwrap();
}

#[test]
fn an_older_core_moves_when_nothing_runs() {
    let mut s = Session::new();
    let (former, own) = (s.root.join(".local/bin/herdr-core"), s.root.join(".local/bin/circus-core"));
    copy(&former);
    std::os::unix::fs::symlink("herdr-core", former.with_file_name("circus")).unwrap();
    s.bin = former.clone();
    let state = s.root.join("state/herdr-core/test");
    fs::create_dir_all(state.join("agents")).unwrap();
    fs::write(state.join("agents/note"), "a chat").unwrap();
    fs::create_dir_all(s.root.join("config/herdr-core")).unwrap();
    fs::write(s.root.join("config/herdr-core/config.toml"), "").unwrap();

    // As after an update by an older core, which starts the new one at the former place.
    let mut core = s.cmd().arg("serve").stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    wait_until("the core", || s.root.join("run/herdr-core/test.sock").exists());
    let terminal = s.json(&["run", "--bg", "--", "sleep", "60"])["address"].as_str().unwrap().to_owned();
    assert!(s.root.join("run/herdr-core/test.sock").exists());
    s.json(&["server", "restart"]);
    core.wait().unwrap();
    assert_eq!(s.json(&["get", &terminal])["state"], "live");
    assert!(former.exists() && state.is_dir(), "nothing moves while a terminal runs");

    // The core can need a moment to end after its answer, and then the next command starts it at the former place again.
    s.bin = own.with_file_name("circus");
    wait_until("the move", || {
        s.json(&["server", "stop"]);
        s.json(&["ls"]);
        own.exists() && !former.exists()
    });
    assert_eq!(fs::canonicalize(own.with_file_name("circus")).unwrap(), fs::canonicalize(&own).unwrap());
    let moved = s.root.join("state/circus-core/test");
    assert_eq!(fs::read_to_string(moved.join("agents/note")).unwrap(), "a chat");
    assert_eq!(fs::read_to_string(state.join("agents/note")).unwrap(), "a chat", "the former path works");
    assert!(s.root.join("run/circus-core/test.sock").exists());
    assert!(s.root.join("config/circus-core/config.toml").exists());
    s.bin = own;
    assert!(s.json(&["ls"])["terminals"].is_array());
}

#[test]
fn a_move_of_the_program_that_was_cut_short_goes_on() {
    let mut s = Session::new();
    let (former, own) = (s.root.join(".local/bin/herdr-core"), s.root.join(".local/bin/circus-core"));
    copy(&former);
    fs::hard_link(&former, &own).unwrap();
    s.bin = own.with_file_name("circus");
    std::os::unix::fs::symlink("herdr-core", &s.bin).unwrap();

    s.json(&["ls"]);
    assert!(own.exists() && !former.exists());
    assert_eq!(fs::canonicalize(&s.bin).unwrap(), fs::canonicalize(&own).unwrap());
}

#[test]
fn the_state_and_the_program_of_herdr_core_stay() {
    let mut s = Session::new();
    s.bin = s.root.join(".local/bin/circus-core");
    copy(&s.bin);
    let theirs = s.root.join(".local/bin/herdr-core");
    fs::write(&theirs, "#!/bin/sh\necho 'hc 99.0.0'\n").unwrap(); // fork-rename: keep
    fs::set_permissions(&theirs, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let state = s.root.join("state/herdr-core/test");
    fs::create_dir_all(&state).unwrap();
    fs::write(state.join("terminals.json"), "theirs").unwrap();
    s.json(&["server", "start"]);
    assert!(s.root.join("state/circus-core/test/core.json").exists());
    assert_eq!(fs::read_to_string(state.join("terminals.json")).unwrap(), "theirs");

    let (_, error) = s.err(&["update", "--from", theirs.to_str().unwrap()]);
    assert_eq!(error["error"]["kind"], "refused", "{error}");
    assert!(error["error"]["message"].as_str().unwrap().contains("is not Circus Core"), "{error}");
}
