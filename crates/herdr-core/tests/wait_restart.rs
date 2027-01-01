//! Commands that wait go on after the core restarted.
#![cfg(unix)]
mod common;

use common::*;
use std::process::{Child, Output, Stdio};

/// `circus` in the background, with its output kept.
fn begin(s: &Session, args: &[&str]) -> Child {
    s.cmd().args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
}

fn all(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

/// A program that notes each of its starts, prints `begun`, and ends with 7 once `go` exists.
fn program(s: &Session) -> String {
    let root = s.root.display();
    format!(
        "echo start >> '{root}/starts'; echo begun; until [ -e '{root}/go' ]; do sleep 0.05; done; echo over; exit 7"
    )
}

fn starts(s: &Session) -> usize {
    std::fs::read_to_string(s.root.join("starts")).unwrap_or_default().lines().count()
}

#[test]
fn a_run_gives_the_result_of_its_program_after_a_restart_and_starts_nothing_twice() {
    let s = Session::new();
    let run = begin(&s, &["run", "sh", "-c", &program(&s)]);
    wait_until("the program", || starts(&s) == 1);
    s.json(&["server", "restart"]);
    s.json(&["server", "restart"]);
    touch(&s, "go");
    let out = run.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(7), "{}", all(&out));
    let text = String::from_utf8_lossy(&out.stdout);
    let has = |wanted| text.lines().filter(|line| *line == wanted).count();
    assert_eq!((has("begun"), has("over")), (1, 1), "{text}");
    assert_eq!(starts(&s), 1);
}

#[test]
fn a_run_with_rm_gives_its_result_when_the_program_ends_during_the_restart() {
    let s = Session::new();
    let run = begin(&s, &["run", "--rm", "sh", "-c", &program(&s)]);
    wait_until("the program", || starts(&s) == 1);
    // The caller stands still until the new core has seen the end.
    let pid = run.id() as libc::pid_t;
    unsafe { libc::kill(pid, libc::SIGSTOP) };
    s.json(&["server", "restart"]);
    touch(&s, "go");
    let count = |key: &str| s.json(&["ls", "--all"])[key].as_u64();
    wait_until("the end of the program", || count("live") == Some(0));
    unsafe { libc::kill(pid, libc::SIGCONT) };
    let out = run.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(7), "{}", all(&out));
    assert!(String::from_utf8_lossy(&out.stdout).contains("over"), "{}", all(&out));
    wait_until("the terminal is removed", || count("finished") == Some(0));
}

#[test]
fn a_run_with_a_timeout_ends_at_its_time_also_after_a_restart() {
    let s = Session::new();
    let run = begin(&s, &["run", "--timeout", "4", "sh", "-c", &program(&s)]);
    wait_until("the program", || starts(&s) == 1);
    s.json(&["server", "restart"]);
    let out = run.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(124), "{}", all(&out));
}

#[test]
fn a_wait_goes_on_after_a_restart() {
    let s = Session::new();
    let t = run(&s, &["sh", "-c", &program(&s)]);
    let wait = begin(&s, &["wait", &t, "--timeout", "60", "--json"]);
    std::thread::sleep(std::time::Duration::from_millis(500));
    s.json(&["server", "restart"]);
    touch(&s, "go");
    let out = wait.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", all(&out));
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((&result["reason"], &result["exit_code"]), (&"exit".into(), &7.into()), "{result}");
}

#[test]
fn a_wait_for_output_sees_what_was_printed_before_it_came_back() {
    let s = Session::new();
    let root = s.root.display();
    let body = format!("until [ -e '{root}/go' ]; do sleep 0.05; done; echo READY; touch '{root}/said'; sleep 100");
    let t = run(&s, &["sh", "-c", &body]);
    let wait = begin(&s, &["wait", &t, "--output", "READY", "--timeout", "20", "--json"]);
    std::thread::sleep(std::time::Duration::from_millis(500));
    let pid = wait.id() as libc::pid_t;
    unsafe { libc::kill(pid, libc::SIGSTOP) };
    s.json(&["server", "restart"]);
    touch(&s, "go");
    wait_until("the text", || text(&s, &t).contains("READY"));
    unsafe { libc::kill(pid, libc::SIGCONT) };
    let out = wait.wait_with_output().unwrap();
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["reason"], "output", "{result}");
}
