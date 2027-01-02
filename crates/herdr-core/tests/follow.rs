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
    assert!(!text(&s, &owner).contains("<circus>"), "it needs nothing");

    stopped(&s, &asker, "Which branch?", "nothing");
    touch(&s, "b");
    wait_until("both notes", || {
        let got = text(&s, &owner);
        got.contains(&format!("<circus>{asker} asker asks you. Its answer:"))
            && got.contains("got:Which branch?")
            && got.contains(&format!("<circus>{builder} builder waits for its own work. Its answer:"))
    });
}

#[test]
fn a_report_wakes_an_owner_that_sleeps_and_a_quiet_stop_does_not() {
    // The builder waited for its own work before, so its report comes only after a tenth of this time.
    let s = session(6_000);
    let kept = |name: &str, body: &str, recovery: &str| {
        let address = s.json(&["run", "--bg", "--keep", "--name", name, "sh", "-c", &script(&s, body)])["address"]
            .as_str()
            .unwrap()
            .to_string();
        s.json(&["keep", &address, "--", "sh", "-c", &script(&s, recovery)]);
        wait_state(&s, &address, "idle");
        address
    };
    let owner = kept("boss", OWNER, OWNER);
    let builder = kept(
        "builder",
        "r state=idle; sleep 100",
        "r state=working; w a; r state=idle; w b; r state=working; w c; r state=idle; sleep 100",
    );
    follow(&s, &builder, Some(&owner));
    for t in [&builder, &owner] {
        assert_eq!(s.json(&["sleep", t])["state"], "asleep");
    }

    s.json(&["wake", &builder]);
    wait_state(&s, &builder, "working");
    stopped(&s, &builder, "The build runs.", "own_work");
    touch(&s, "a");
    wait_state(&s, &builder, "idle");
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(get(&s, &owner)["state"], "asleep", "it needs nothing");

    touch(&s, "b");
    wait_state(&s, &builder, "working");
    stopped(&s, &builder, "The build is ready.", "nothing");
    touch(&s, "c");
    wait_until("the owner wakes and gets the answer", || text(&s, &owner).contains("got:The build is ready."));
    assert_eq!(get(&s, &owner)["state"], "live");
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
    assert!(!text(&s, &owner).contains("<circus>"), "the helper wakes the child");
}

/// An idle agent that shows what it gets, after the turn in which it started `program`.
fn start_with_program(s: &Session, owner: &str, args: &[&str]) -> (String, String) {
    let child = run(s, "lead", &format!("r state=working; w a; {OWNER}"));
    follow(s, &child, Some(owner));
    wait_state(s, &child, "working");
    let program = as_parent(s, &child, args)["address"].as_str().unwrap().to_owned();
    stopped(s, &child, "The build runs.", "unknown");
    touch(s, "a");
    wait_state(s, &child, "idle");
    (child, program)
}

#[test]
fn a_child_that_waits_for_its_own_program_does_not_call_until_it_stops_without_one() {
    let s = session(60_000);
    let owner = run(&s, "boss", OWNER);
    let build = script(&s, "w b; echo built");
    // As an agent, it starts to work a moment after the whole message.
    let hears = "while read -r l; do case $l in Read:*) break;; esac; done; sleep 0.5";
    let body = format!(
        "stty -echo; r state=working; w a; r state=idle; {hears}; r state=working; w c; r state=idle; sleep 100"
    );
    let child = run(&s, "lead", &body);
    follow(&s, &child, Some(&owner));
    wait_state(&s, &child, "working");
    let program = as_parent(&s, &child, &["run", "--bg", "sh", "-c", &build]);
    assert_eq!(program["parent"], child.as_str());
    stopped(&s, &child, "The build runs.", "unknown");
    touch(&s, "a");
    wait_state(&s, &child, "idle");
    std::thread::sleep(Duration::from_millis(800));
    assert!(!text(&s, &owner).contains("<circus>"), "the program wakes the child");

    touch(&s, "b");
    wait_state(&s, &child, "working");
    stopped(&s, &child, "The build works.", "unknown");
    touch(&s, "c");
    wait_until("the result", || text(&s, &owner).contains("got:The build works."));
    assert!(!text(&s, &owner).contains("The build runs."));
}

#[test]
fn an_owner_hears_of_a_child_whose_program_ended_without_waking_it() {
    // An owner hears of lost work after a tenth of the limit.
    let s = session(6_000);
    let owner = run(&s, "boss", OWNER);
    let build = script(&s, "w b");
    let (child, _) = start_with_program(&s, &owner, &["run", "--bg", "sh", "-c", &build]);
    std::thread::sleep(Duration::from_millis(1200));
    assert!(!text(&s, &owner).contains("<circus>"), "the program still runs");

    touch(&s, "b");
    wait_until("the news", || text(&s, &child).contains("exited (exit 0)"));
    wait_until("the stop", || text(&s, &owner).contains("lead finished its turn. Its answer:"));
    assert_eq!(get(&s, &child)["following"]["stop"]["waits_for"], "nothing");
}

#[test]
fn a_program_whose_end_does_not_reach_the_child_is_nothing_to_wait_for() {
    for args in [["run", "--bg", "--no-notify", "sleep", "100"], ["run", "--bg", "--rm", "sleep", "100"]] {
        let s = session(60_000);
        let owner = run(&s, "boss", OWNER);
        start_with_program(&s, &owner, &args);
        wait_until("the stop", || text(&s, &owner).contains("lead finished its turn"));
    }
}

#[test]
fn a_background_command_of_pi_keeps_its_agent_quiet_and_a_foreground_one_does_not() {
    for (background, is_quiet) in [(true, true), (false, false)] {
        let s = session(60_000);
        let owner = run(&s, "boss", OWNER);
        let label = format!("pi.shell={}", json!({"version": 1, "background": background}));
        start_with_program(&s, &owner, &["run", "--bg", "--no-notify", "--label", &label, "sleep", "100"]);
        std::thread::sleep(Duration::from_millis(800));
        assert_eq!(!text(&s, &owner).contains("<circus>"), is_quiet, "background: {background}");
    }
}

#[test]
fn an_owner_hears_once_of_a_child_whose_program_does_not_end() {
    // An owner hears of a long wait after six times the limit, and gets no reminder of it.
    let s = session(400);
    let owner = run(&s, "boss", OWNER);
    start_with_program(&s, &owner, &["run", "--bg", "sleep", "100"]);
    std::thread::sleep(Duration::from_millis(1200));
    assert!(!text(&s, &owner).contains("<circus>"));
    wait_until("the notice", || text(&s, &owner).contains("has waited for its own work for a long time"));
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(text(&s, &owner).matches("<circus>").count(), 1);
}

#[test]
fn an_agent_whose_last_work_ended_gets_time_to_start_again() {
    let s = session(20_000);
    let owner = run(&s, "boss", OWNER);
    let child = run(&s, "lead", "r state=working; w a; r state=idle; sleep 100");
    follow(&s, &child, Some(&owner));
    stopped(&s, &child, "The build runs.", "own_work");
    touch(&s, "a");
    wait_state(&s, &child, "idle");
    stopped(&s, &child, "The build runs.", "unknown");
    std::thread::sleep(Duration::from_millis(1000));
    assert!(!text(&s, &owner).contains("<circus>"), "it can start by itself");
    wait_until("the stop", || text(&s, &owner).contains("lead finished its turn"));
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
    assert!(!text(&s, &owner).contains("<circus>"), "the helper wakes the child later");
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
    assert!(!text(&s, &owner).contains("<circus>"), "the news starts the next turn of the child");
}

#[test]
fn an_owner_that_does_nothing_gets_one_reminder() {
    let s = session(1500);
    let owner = run(&s, "boss", OWNER);
    let child = run(&s, "asker", "r state=working; w a; r state=idle; sleep 100");
    follow(&s, &child, Some(&owner));
    stopped(&s, &child, "Which branch?", "nothing");
    touch(&s, "a");
    let reminder = format!("<circus>{child} asker still waits for you: it asks you.");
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
    wait_until("the note", || text(&s, &owner).contains(&format!("<circus>{child} writer finished its turn")));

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
        got.contains("Look at the report.</circus>")
            && got.contains(&format!("<circus>{child} builder waits for its own work."))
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
    wait_until("the end", || text(&s, &owner).contains(&format!("<circus>{closed} chat exited")));
    wait_until("removed", || {
        s.json(&["ls", "--all"])["terminals"].as_array().unwrap().iter().all(|t| t["address"] != closed)
    });

    let parked = run(&s, "parked", "r state=idle; sleep 100");
    wait_state(&s, &parked, "idle");
    follow(&s, &parked, Some(&owner));
    s.json(&["keep", &parked, "--", "/no/such/program"]);
    s.json(&["sleep", &parked]);
    s.err(&["wake", &parked]);
    wait_until("the failure", || text(&s, &owner).contains(&format!("<circus>{parked} parked did not wake up")));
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
    assert!(!text(&s, &owner).contains("<circus>"), "the question is for the person");

    call(&s, "terminal.stopped", json!({"terminal": child, "with_user": false}));
    wait_until("the note", || text(&s, &owner).contains(&format!("<circus>{child} helper asks you.")));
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

#[test]
fn the_next_agent_gets_the_helpers_the_programs_and_the_owner_of_the_first() {
    let s = session(60_000);
    let (owner, next) = (run(&s, "boss", OWNER), run(&s, "next", OWNER));
    let first = run(&s, "first", OWNER);
    follow(&s, &first, Some(&owner));
    let helper = run(&s, "helper", "r state=working; w a; r state=idle; sleep 100");
    call(&s, "terminal.follow", json!({"terminal": helper, "owner": first, "ends_with_owner": true}));
    let program = |name: &str, label: &[&str]| {
        let body = script(&s, &format!("w {name}; echo {name} ended"));
        let args = [&["run", "--bg", "--name", name][..], label, &["sh", "-c", &body]].concat();
        as_parent(&s, &first, &args)["address"].as_str().unwrap().to_owned()
    };
    let build = program("build", &[]);
    let of_pi = json!({"version": 1, "background": true});
    program("watch", &["--no-notify", "--label", &format!("pi.shell={of_pi}")]);

    let hand_over = |from: &str, to: &str| call(&s, "terminal.hand_over", json!({"terminal": from, "to": to}));
    for to in [&helper, &owner] {
        let circle = hand_over(&first, to);
        assert_eq!(circle["error"]["data"]["kind"], "invalid_params", "{circle}");
    }
    let reply = hand_over(&first, &next);
    assert_eq!(reply["result"]["parent"], owner.as_str(), "{reply}");
    assert!(get(&s, &first)["parent"].is_null());

    s.json(&["kill", &first]);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!((&get(&s, &helper)["state"], &get(&s, &build)["state"]), (&json!("live"), &json!("live")));
    assert!(!text(&s, &owner).contains("<circus>"), "the work goes on");
    stopped(&s, &helper, "It is done.", "nothing");
    for file in ["a", "build", "watch"] {
        touch(&s, file);
    }
    wait_until("the news of all three", || {
        let got = text(&s, &next);
        ["It is done.", "build ended", "watch ended"].iter().all(|news| got.contains(news))
    });
}
