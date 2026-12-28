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
fn a_child_does_not_call_while_its_helper_waits_too() {
    let s = session(60_000);
    let owner = run(&s, "boss", OWNER);
    let child = run(&s, "lead", "r state=working; w a; r state=idle; sleep 100");
    let helper = run(&s, "helper", "r state=working; w b; r state=idle; sleep 100");
    follow(&s, &child, Some(&owner));
    follow(&s, &helper, Some(&child));
    stopped(&s, &helper, "The build runs.", "own_work");
    touch(&s, "b");
    wait_state(&s, &helper, "idle");

    stopped(&s, &child, "My helper builds it.", "unknown");
    touch(&s, "a");
    wait_state(&s, &child, "idle");
    std::thread::sleep(Duration::from_millis(800));
    assert!(!text(&s, &owner).contains("<hc>"), "the helper wakes the child later");
}

#[test]
fn a_child_does_not_call_before_it_gets_the_news_of_its_helper() {
    let s = session(60_000);
    let owner = run(&s, "boss", OWNER);
    // A dialog holds the note back until the child stops.
    let body = format!("r state=blocked:kind=question; w a; {OWNER}");
    let child = run(&s, "lead", &body);
    let helper = run(&s, "helper", "r state=working; w b; r state=idle; sleep 100");
    wait_state(&s, &child, "blocked");
    follow(&s, &child, Some(&owner));
    follow(&s, &helper, Some(&child));
    stopped(&s, &helper, "All tests pass.", "nothing");
    touch(&s, "b");
    wait_state(&s, &helper, "idle");

    stopped(&s, &child, "I wait for my helper.", "unknown");
    touch(&s, "a");
    wait_until("the news", || text(&s, &child).contains("got:All tests pass."));
    std::thread::sleep(Duration::from_millis(800));
    assert!(!text(&s, &owner).contains("<hc>"), "the news starts the next turn of the child");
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
fn a_reminder_that_comes_too_late_is_dropped() {
    let s = session(3000);
    let body = format!("r state=idle; w dialog; r state=blocked:kind=permission; w answered; {OWNER}");
    let owner = run(&s, "boss", &body);
    let child = run(&s, "asker", "r state=working; w a; r state=idle; w b; r state=working; sleep 100");
    follow(&s, &child, Some(&owner));
    stopped(&s, &child, "Which branch?", "nothing");
    touch(&s, "a");
    wait_until("the note", || get(&s, &child)["following"]["told_ms"].is_u64());
    touch(&s, "dialog");
    wait_until("the reminder", || get(&s, &child)["following"]["reminder"] == "due");

    touch(&s, "b");
    wait_state(&s, &child, "working");
    touch(&s, "answered");
    wait_until("the first note", || text(&s, &owner).contains("got:Which branch?"));
    std::thread::sleep(Duration::from_millis(800));
    assert!(!text(&s, &owner).contains("still waits for you"), "{}", text(&s, &owner));
}

#[test]
fn an_owner_that_reads_the_answer_in_a_terminal_below_its_own_gets_no_reminder() {
    let s = session(1500);
    let owner = run(&s, "boss", OWNER);
    let tool = s.json(&["run", "--bg", "--parent", &owner, "sleep", "100"])["address"].as_str().unwrap().to_string();
    let child = run(&s, "writer", "r state=working; w a; r state=idle; sleep 100");
    follow(&s, &child, Some(&owner));
    let answer = "x".repeat(5000);
    stopped(&s, &child, &answer, "nothing");
    touch(&s, "a");
    wait_until("the note", || text(&s, &owner).contains(&format!("<hc>{child} writer finished its turn")));

    assert_eq!(as_parent(&s, &tool, &["agents", "last", &child])["answer"], answer.as_str());
    let shown = get(&s, &child)["following"]["stop"]["answer"].as_str().unwrap().chars().count();
    assert_eq!(shown, 201, "a record has only the beginning");
    std::thread::sleep(Duration::from_millis(2500));
    assert!(!text(&s, &owner).contains("still waits for you"), "it read the answer");
}

#[test]
fn a_quiet_stop_goes_along_with_the_next_message() {
    let s = session(60_000);
    let owner = run(&s, "boss", OWNER);
    let child = run(&s, "builder", "r state=working; w a; r state=idle; sleep 100");
    follow(&s, &child, Some(&owner));
    stopped(&s, &child, "The build runs.", "own_work");
    touch(&s, "a");
    wait_state(&s, &child, "idle");
    s.json(&["send", &owner, "--from", "nightly", "Look at the report."]);
    wait_until("both", || {
        let got = text(&s, &owner);
        got.contains("Look at the report.</hc>")
            && got.contains(&format!("<hc>{child} builder waits for its own work."))
    });
}

#[test]
fn a_message_before_the_end_of_the_turn_does_not_hide_the_stop() {
    let s = session(60_000);
    let owner = run(&s, "boss", OWNER);
    let child = run(&s, "helper", "r state=working; w a; r state=idle; sleep 100");
    follow(&s, &child, Some(&owner));
    as_parent(&s, &child, &["send", &owner, "I started."]);
    stopped(&s, &child, "All tests pass.", "nothing");
    touch(&s, "a");
    wait_until("the answer", || text(&s, &owner).contains("got:All tests pass."));
}

#[test]
fn an_owner_hears_of_a_child_that_is_closed_or_does_not_wake_up() {
    let s = session(60_000);
    let owner = run(&s, "boss", OWNER);
    let body = script(&s, "r state=idle; sleep 100");
    let closed = s.json(&["run", "--bg", "--rm", "--name", "chat", "sh", "-c", &body]);
    let closed = closed["address"].as_str().unwrap();
    wait_state(&s, closed, "idle");
    follow(&s, closed, Some(&owner));
    s.json(&["kill", closed]);
    wait_until("the end", || text(&s, &owner).contains(&format!("<hc>{closed} chat exited")));
    wait_until("removed", || {
        s.json(&["ls", "--all"])["terminals"].as_array().unwrap().iter().all(|t| t["address"] != closed)
    });

    let parked = run(&s, "parked", "r state=idle; sleep 100");
    wait_state(&s, &parked, "idle");
    follow(&s, &parked, Some(&owner));
    s.json(&["keep", &parked, "--", "/no/such/program"]);
    s.json(&["sleep", &parked]);
    s.err(&["wake", &parked]);
    wait_until("the failure", || text(&s, &owner).contains(&format!("<hc>{parked} parked did not wake up")));
}

#[test]
fn only_a_child_that_the_owner_started_ends_with_it() {
    let s = session(60_000);
    let owner = run(&s, "boss", OWNER);
    let started = run(&s, "started", "r state=idle; sleep 100");
    let claimed = run(&s, "claimed", "r state=idle; sleep 100");
    call(&s, "terminal.follow", json!({"terminal": started, "owner": owner, "ends_with_owner": true}));
    follow(&s, &claimed, Some(&owner));
    s.json(&["kill", &owner]);
    wait_until("ended with its owner", || get(&s, &started)["state"] == "finished");
    assert_eq!(get(&s, &claimed)["state"], "live");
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
