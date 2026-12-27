//! Agents that work for another agent: what their owner hears, and when.
#![cfg(unix)] // The rules are the same on every OS, and the notes themselves are in tests/windows.rs.

mod common;

use common::*;
use serde_json::{Value, json};
use std::time::Duration;

/// An idle agent that shows what it gets.
const OWNER: &str = "stty -echo; r state=idle; while read -r l; do echo \"got:$l\"; done";

fn session(remind_ms: u32) -> Session {
    let mut s = Session::new();
    s.env.push(("HC_QUIET_MS".into(), "100".into()));
    s.env.push(("HC_REMIND_MS".into(), remind_ms.to_string()));
    s
}

fn run(s: &Session, name: &str, body: &str) -> String {
    let script = script(s, body);
    s.json(&["run", "--bg", "--name", name, "sh", "-c", &script])["address"].as_str().unwrap().to_string()
}

fn call(s: &Session, method: &str, params: Value) -> Value {
    s.connect().call(1, method, params)
}

fn follow(s: &Session, child: &str, owner: Option<&str>) -> Value {
    call(s, "terminal.follow", json!({"terminal": child, "owner": owner}))
}

fn stopped(s: &Session, child: &str, answer: &str, waits_for: &str) {
    let stop = json!({"answer": answer, "waits_for": waits_for});
    let reply = call(s, "terminal.stopped", json!({"terminal": child, "stop": stop}));
    assert!(reply["error"].is_null(), "{reply}");
}

fn wait_state(s: &Session, t: &str, state: &str) {
    wait_until(state, || get(s, t)["status"]["state"] == state);
}

#[test]
fn an_owner_gets_the_answer_when_it_is_needed_and_the_rest_with_it() {
    let s = session(60_000);
    let owner = run(&s, "boss", OWNER);
    let builder = run(&s, "builder", "r state=working; w a; r state=idle; sleep 100");
    let asker = run(&s, "asker", "r state=working; w b; r state=idle; sleep 100");
    for child in [&builder, &asker] {
        let reply = follow(&s, child, Some(&owner));
        assert_eq!(reply["result"]["parent"], owner.as_str(), "{reply}");
    }

    stopped(&s, &builder, "The build runs.", "own_work");
    touch(&s, "a");
    wait_state(&s, &builder, "idle");
    std::thread::sleep(Duration::from_millis(800));
    assert!(!text(&s, &owner).contains("<hc>"), "it needs nothing");

    stopped(&s, &asker, "Which branch?", "nothing");
    touch(&s, "b");
    wait_until("both notes", || {
        let got = text(&s, &owner);
        got.contains(&format!("<hc>{asker} asker asks you. Its answer:"))
            && got.contains("got:Which branch?")
            && got.contains(&format!("<hc>{builder} builder waits for its own work. Its answer:"))
    });
}

#[test]
fn a_child_that_waits_for_its_own_helper_does_not_call() {
    let s = session(60_000);
    let owner = run(&s, "boss", OWNER);
    let child = run(&s, "lead", "r state=working; w a; r state=idle; sleep 100");
    let helper = run(&s, "helper", "r state=working; sleep 100");
    follow(&s, &child, Some(&owner));
    follow(&s, &helper, Some(&child));
    wait_state(&s, &helper, "working");

    stopped(&s, &child, "My helper builds it.", "unknown");
    touch(&s, "a");
    wait_state(&s, &child, "idle");
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(get(&s, &child)["following"]["stop"]["waits_for"], "own_work");
    assert!(!text(&s, &owner).contains("<hc>"), "the helper wakes the child");
}

#[test]
fn an_owner_that_does_nothing_gets_one_reminder() {
    let s = session(1500);
    let owner = run(&s, "boss", OWNER);
    let child = run(&s, "asker", "r state=working; w a; r state=idle; sleep 100");
    follow(&s, &child, Some(&owner));
    stopped(&s, &child, "Which branch?", "nothing");
    touch(&s, "a");
    let reminder = format!("<hc>{child} asker still waits for you: it asks you.");
    wait_until("the reminder", || text(&s, &owner).contains(&reminder));
    std::thread::sleep(Duration::from_millis(2500));
    let got = text(&s, &owner);
    assert_eq!(got.matches(&reminder).count(), 1, "{got}");
    assert_eq!(got.matches("Which branch?").count(), 1, "the answer came with the first note: {got}");
}

#[test]
fn a_talk_with_a_person_is_quiet_until_they_give_the_child_back() {
    let s = session(60_000);
    let owner = run(&s, "boss", OWNER);
    let child = run(&s, "helper", "r state=working; w a; r state=idle; sleep 100");
    follow(&s, &child, Some(&owner));
    call(&s, "terminal.stopped", json!({"terminal": child, "with_user": true}));
    stopped(&s, &child, "Blue or red?", "nothing");
    touch(&s, "a");
    wait_state(&s, &child, "idle");
    std::thread::sleep(Duration::from_millis(800));
    assert!(!text(&s, &owner).contains("<hc>"), "the question is for the person");

    call(&s, "terminal.stopped", json!({"terminal": child, "with_user": false}));
    wait_until("the note", || text(&s, &owner).contains(&format!("<hc>{child} helper asks you.")));
}

#[test]
fn a_child_has_one_owner_that_can_release_it() {
    let s = session(60_000);
    let (first, second) = (run(&s, "first", OWNER), run(&s, "second", OWNER));
    let child = run(&s, "helper", "r state=idle; sleep 100");
    follow(&s, &child, Some(&first));
    let kind = |reply: Value| reply["error"]["data"]["kind"].as_str().map(String::from);
    assert_eq!(kind(follow(&s, &child, Some(&second))).as_deref(), Some("conflict"));
    assert_eq!(kind(follow(&s, &first, Some(&child))).as_deref(), Some("invalid_params"), "a circle");

    let free = follow(&s, &child, None);
    assert!(free["result"]["parent"].is_null() && free["result"]["following"].is_null(), "{free}");
    assert_eq!(follow(&s, &child, Some(&second))["result"]["parent"], second.as_str());
}
