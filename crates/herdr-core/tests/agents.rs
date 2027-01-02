//! The agent host as a child of the core. A window reaches it through `circus agents connect`, as Circus does.
#![cfg(unix)]

mod common;
#[path = "common/window.rs"]
mod window;

use common::*;
use h2::RecvStream;
use http::Request;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;
use tokio::time::{sleep, timeout};
use window::{Body, PATIENCE, Window, next};

async fn open_window(s: &Session) -> Window {
    open_window_with(s, &[]).await
}

async fn open_window_with(s: &Session, on: &[&str]) -> Window {
    let mut connect = s.cmd();
    connect.args(["agents", "connect"]).args(on);
    Window::open(connect).await
}

/// The kinds of the frames, see the API of the core.
const DATA: u8 = 0;
const CLOSE: u8 = 2;
const RESIZE: u8 = 3;
const SIZE_CONTROL: u8 = 7;

/// A window that shows the terminal of a command.
struct Screen {
    keys: h2::SendStream<Body>,
    body: RecvStream,
    rest: Vec<u8>,
}

impl Screen {
    async fn open(window: &Window, id: &str, (cols, rows): (u16, u16)) -> Screen {
        let uri = format!("http://agents/terminals/{id}/attach?cols={cols}&rows={rows}");
        let request = Request::builder().method("POST").uri(uri).body(()).unwrap();
        let mut ready = window.http.clone().ready().await.unwrap();
        let (answer, keys) = ready.send_request(request, false).unwrap();
        let answer = timeout(PATIENCE, answer).await.expect("the terminal").unwrap();
        let status = answer.status();
        let mut body = answer.into_body();
        if !status.is_success() {
            let reason = next(&mut body).await.unwrap_or_default();
            panic!("{status}: {}", String::from_utf8_lossy(&reason));
        }
        Screen { keys, body, rest: Vec::new() }
    }

    fn send(&mut self, kind: u8, payload: &[u8]) {
        let frame = [&[kind][..], &(payload.len() as u32).to_le_bytes(), payload].concat();
        self.keys.send_data(Body::new(frame), false).unwrap();
    }

    async fn frame(&mut self) -> (u8, Vec<u8>) {
        loop {
            if let Some((head, rest)) = self.rest.split_first_chunk::<5>() {
                let length = u32::from_le_bytes(head[1..].try_into().unwrap()) as usize;
                if rest.len() >= length {
                    let frame = (head[0], rest[..length].to_vec());
                    self.rest.drain(..5 + length);
                    return frame;
                }
            }
            self.rest.extend(next(&mut self.body).await.expect("the terminal goes on"));
        }
    }

    async fn size(&mut self) -> (u16, u16) {
        loop {
            if let (SIZE_CONTROL, size) = self.frame().await {
                return (u16::from_le_bytes([size[0], size[1]]), u16::from_le_bytes([size[2], size[3]]));
            }
        }
    }

    /// Everything that it prints until this text.
    async fn until(&mut self, end: &str) -> String {
        let mut printed = String::new();
        while !printed.contains(end) {
            if let (DATA, bytes) = self.frame().await {
                printed.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
        printed
    }
}

/// Runs a command as Pi does it.
fn run_as_agent(s: &Session, id: &str, script: &str) -> String {
    let label = json!({
        "session": id, "agent": "chat", "background": true, "started": "2026-01-01T00:00:00Z", "command": script,
    });
    let label = format!("pi.shell={label}");
    s.json(&["run", "--bg", "--label", &label, "sh", "-c", script])["address"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_window_works_in_the_terminal_of_an_agent_and_loses_nothing_with_its_connection() {
    let s = Session::new();
    let terminal = run_as_agent(&s, "server", "echo ready; while read line; do echo \"got <$line>\"; done; exit 3");
    let window = open_window(&s).await;

    let mut screen = Screen::open(&window, "server", (100, 30)).await;
    assert_eq!(screen.size().await, (100, 30));
    screen.until("ready").await;
    screen.send(DATA, b"first\r");
    screen.until("got <first>").await;
    screen.send(RESIZE, &[90, 0, 20, 0]);
    assert_eq!(screen.size().await, (90, 20));

    drop(screen);
    drop(window);
    s.json(&["send", &terminal, "second"]);
    wait_until("the answer without a window", || text(&s, &terminal).contains("got <second>"));

    let window = open_window(&s).await;
    let mut screen = Screen::open(&window, "server", (90, 20)).await;
    let mut painted = screen.until("got <second>").await;
    screen.send(DATA, b"third\r");
    painted.push_str(&screen.until("got <third>").await);
    for answer in ["ready", "got <first>", "got <second>", "got <third>"] {
        assert_eq!(painted.matches(answer).count(), 1, "{answer} in {painted:?}");
    }

    screen.send(DATA, b"\x04");
    let end = loop {
        if let (CLOSE, reason) = screen.frame().await {
            break serde_json::from_slice::<Value>(&reason).unwrap();
        }
    };
    assert_eq!((&end["reason"], &end["exit_code"]), (&json!("exited"), &json!(3)));

    // The terminal of a command that ended still has its text, in lines of their own.
    let mut screen = Screen::open(&window, "server", (90, 20)).await;
    let text = screen.until("got <third>").await;
    assert!(text.contains("got <first>\r\n"), "{text:?}");
    assert_eq!(screen.frame().await.0, CLOSE);
}

/// The processes of the hosts of this session.
fn hosts(s: &Session) -> Vec<i64> {
    let command = format!("agent-host host {}", s.socket().with_extension("agents.sock").display());
    let all = Command::new("ps").args(["-axww", "-o", "pid=,command="]).output().unwrap().stdout;
    let all = String::from_utf8_lossy(&all).into_owned();
    let hosts = all.lines().filter(|line| line.contains(&command));
    hosts.map(|line| line.split_whitespace().next().unwrap().parse().unwrap()).collect()
}

fn core_pid(s: &Session) -> i64 {
    s.json(&["server", "status"])["pid"].as_i64().unwrap()
}

/// The login shell finds a fake Pi first.
fn install_fake_pi(s: &Session) {
    let bin = s.root.join("agents-bin");
    std::fs::create_dir(&bin).unwrap();
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../agent-host/tests/fake-pi.mjs");
    let pi = bin.join("pi");
    std::fs::write(&pi, format!("#!/bin/sh\nexec node '{}' \"$@\"\n", script.display())).unwrap();
    std::fs::set_permissions(&pi, PermissionsExt::from_mode(0o755)).unwrap();
    std::fs::write(s.root.join(".profile"), format!("PATH='{}':\"$PATH\"\n", bin.display())).unwrap();
}

#[tokio::test]
async fn the_host_starts_for_the_first_window_and_ends_with_the_core() {
    let s = Session::new();
    s.json(&["server", "start"]);
    assert!(hosts(&s).is_empty(), "nobody asked for it");

    let mut first = open_window(&s).await;
    let agents = first.get("/agents").await;
    let ids: Vec<_> = agents.as_array().unwrap().iter().map(|agent| agent["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["codex", "claude", "pi", "opencode"]);
    let mut second = open_window(&s).await;
    assert_eq!(first.journal_name().await, second.journal_name().await, "one host for all windows");
    assert_eq!(hosts(&s).len(), 1);

    s.json(&["server", "stop"]);
    wait_until("the end of the host", || hosts(&s).is_empty());
}

#[tokio::test]
async fn a_killed_core_takes_its_host_along() {
    let s = Session::new();
    open_window(&s).await.journal_name().await;
    let host = hosts(&s)[0];
    // SAFETY: a signal to a process of this test.
    unsafe { libc::kill(core_pid(&s) as i32, libc::SIGKILL) };
    wait_until("the end of the host", || !pid_alive(host));
}

#[tokio::test]
async fn a_crash_of_the_host_reaches_neither_the_core_nor_a_terminal() {
    let s = Session::new();
    let terminal = run(&s, &["sh", "-c", "echo before; read line; echo got $line; exec sleep 300"]);
    let mut window = open_window(&s).await;
    let (core, former) = (core_pid(&s), window.journal_name().await);

    let host = hosts(&s)[0];
    // SAFETY: a signal to a process of this test.
    unsafe { libc::kill(host as i32, libc::SIGKILL) };
    let gone = window.http.clone().ready().await;
    if let Ok(mut http) = gone {
        let request = Request::builder().uri("http://agents/agents").body(()).unwrap();
        let answer = http.send_request(request, true).unwrap().0;
        assert!(timeout(PATIENCE, answer).await.expect("the window learns it").is_err());
    }

    // macOS closes the newest files of a process first, so its socket still takes a window after it lost the others.
    wait_until("the end of the host", || !pid_alive(host));
    let next = open_window(&s).await.journal_name().await;
    assert_ne!(next, former, "another run of the host");
    assert_eq!(core_pid(&s), core);
    s.json(&["send", &terminal, "hello"]);
    wait_until("the answer of the terminal", || text(&s, &terminal).contains("got hello"));
}

#[tokio::test]
async fn an_agent_works_on_while_the_core_restarts() {
    let s = Session::new();
    install_fake_pi(&s);
    let mut window = open_window(&s).await;
    let mut journal = window.journal().await;
    let session = window.request(&mut journal, "session/new", json!({"cwd": "/tmp"})).await["sessionId"].clone();
    let prompt = json!([{"type": "text", "text": "Go"}]);
    window.request(&mut journal, "session/prompt", json!({"sessionId": session, "prompt": prompt})).await;
    let asks = |message: &Value| message["method"] == "elicitation/create";
    let asked = journal.until(asks).await["id"].clone();

    let (former, core) = (window.journal_name().await, core_pid(&s));
    s.json(&["server", "restart"]);
    assert_ne!(core_pid(&s), core);
    // Somebody used the host before, so it comes with the core.
    wait_until("the next host", || hosts(&s).len() == 1);

    let mut window = open_window(&s).await;
    assert_ne!(window.journal_name().await, former);
    let mut journal = window.journal().await;
    let resume = json!({"sessionId": session, "cwd": "/tmp", "replayFrom": {"type": "start"}});
    window.request(&mut journal, "session/resume", resume).await;
    let mut journal = window.journal().await;
    assert_eq!(journal.until(asks).await["id"], asked, "the same question again");
    let answer = json!({"action": "accept", "content": {"answer": true}});
    window.send(json!({"id": asked, "result": answer})).await;
    journal.until(|message| message["params"]["update"]["stopReason"] == "end_turn").await;

    window.request(&mut journal, "session/close", json!({"sessionId": session})).await;
}

#[tokio::test]
async fn a_window_reaches_the_host_of_another_machine() {
    let rohan = Session::new();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);

    let mut far = open_window_with(&s, &["--on", "rohan"]).await;
    let mut near = open_window(&rohan).await;
    assert_eq!(far.journal_name().await, near.journal_name().await);
    assert!(hosts(&s).is_empty(), "this machine needs no host for it");

    // More than the core and the machine pass without a new credit, both ways.
    let mut settings = far.get("/settings").await["settings"].clone();
    let prompt = "0123456789abcdef".repeat(100_000);
    settings["summaries"]["prompt"] = prompt.as_str().into();
    let (_, mut done) = far.ask("PUT", "/settings", Some(settings)).await;
    assert!(next(&mut done).await.is_none());
    assert_eq!(far.get("/settings").await["settings"]["summaries"]["prompt"], prompt);

    std::fs::write(rohan.root.join("notes.md"), "There").unwrap();
    let notes = far.get("/files?path=~/notes.md").await;
    assert_eq!((&notes["path"], &notes["size"]), (&json!(rohan.root.join("notes.md")), &json!(5)));
}

/// The computer of the user and a machine on which the chats of its projects Shop and Secret work.
struct Away {
    home: Session,
    rohan: Session,
}

impl Away {
    fn new() -> Away {
        let rohan = Session::new();
        install_fake_pi(&rohan);
        extend_with_work(&rohan);
        // Its core finds Node.js, which can be outside of the short PATH of the fake ssh.
        rohan.json(&["server", "start"]);
        let mut home = Session::new();
        install_fake_pi(&home);
        extend_with_work(&home);
        home.env.push(fake_ssh(&home, &[("rohan", &rohan)]));
        home.json(&["machine", "add", "rohan"]);
        Away { home, rohan }
    }

    /// Starts a chat on the machine, which is ready for the next message. Its terminal there and its session.
    fn start(&self) -> (String, String) {
        start_chat(&self.rohan, "just Go")
    }

    /// Puts the chat into a project of the list at home, as the window does.
    async fn list(&self, session: &str, project: &str, is_private: bool) {
        let fields = json!({ "name": project, "private": is_private });
        self.change(json!({ "op": "add", "id": project, "kind": "project", "fields": fields })).await;
        self.add_to("rohan", session, project).await;
    }

    async fn add_to(&self, machine: &str, session: &str, project: &str) {
        let identity = json!([machine, "pi", session]).to_string();
        let row = json!({ "op": "add", "id": session, "kind": "chat", "parent": project, "identity": identity });
        self.change(row).await;
    }

    async fn change(&self, change: Value) {
        let id = format!("{} {}", change["op"], change["id"]);
        let operation = json!({ "id": id, "window": "w", "name": "test", "changes": [change] });
        read(&mut open_window(&self.home).await, "POST", "/list/changes", operation).await;
    }

    /// The window brings the list of the chats to the machine, together with the instructions.
    async fn bring(&self) {
        let wanted = json!({ "machine": "rohan" });
        let share = read(&mut open_window(&self.home).await, "POST", "/instructions/share", wanted).await;
        let (_, mut done) = open_window(&self.rohan).await.ask("PUT", "/instructions/brought", Some(share)).await;
        while next(&mut done).await.is_some() {}
    }
}

/// The terminal of the new chat and its session.
fn start_chat(s: &Session, message: &str) -> (String, String) {
    let chat = s.json(&["agents", "start", "--agent", "pi", message])["terminal"].as_str().unwrap().to_owned();
    let session = as_parent(s, &chat, &["finished"])["session"].as_str().unwrap().to_owned();
    (chat, session)
}

async fn read(window: &mut Window, method: &str, path: &str, body: Value) -> Value {
    let (_, mut answer) = window.ask(method, path, Some(body)).await;
    let mut whole = Vec::new();
    while let Some(piece) = next(&mut answer).await {
        whole.extend(piece);
    }
    serde_json::from_slice(&whole).unwrap()
}

fn refusal_as(s: &Session, agent: &str, args: &[&str]) -> Value {
    let out = s.cmd().env("HC_TERMINAL_ID", agent).args(args).output().unwrap();
    assert!(!out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stdout));
    serde_json::from_slice::<Value>(&out.stderr).unwrap()["error"].take()
}

#[tokio::test]
async fn an_agent_on_another_machine_works_with_the_tasks_memory_and_history_of_its_home() {
    let away = Away::new();
    let (chat, session) = away.start();
    away.list(&session, "Shop", false).await;
    let far = |args: &[&str]| as_parent(&away.rohan, &chat, args);

    let number = far(&["tasks", "new", "Fix the cart"])["number"].as_str().unwrap().to_owned();
    far(&["take", &number]);
    far(&["todo", "add", "Look"]);
    let mut home = open_window(&away.home).await;
    let seen = home.get(&format!("/todo?agent=pi&session={session}")).await;
    assert_eq!((&seen["task"]["number"], &seen["task"]["todo"][0]["text"]), (&json!(number), &json!("Look")), "{seen}");
    assert_eq!(home.get("/tasks").await["tasks"][0]["project"], "Shop");
    assert_eq!(open_window(&away.rohan).await.get("/tasks").await["tasks"], json!([]));

    let record = ["memory", "add", "The cart", "--catalog", "Shop", "--about", "All", "--summary", "It is slow"];
    assert_eq!(far(&record)["project"], "Shop");
    assert_eq!(home.get("/memory").await["records"][0]["name"], "The cart");

    // The first message of the chat is only on the machine there, and the other chat only at home.
    let (_, at_home) = start_chat(&away.home, "Go home");
    away.add_to("", &at_home, "Shop").await;
    let found = || far(&["history", "search", "Go"]);
    wait_until("the history of both", || found()["chats"] == 2);

    // The list tells the host there that the chat has its home on another computer.
    away.bring().await;
    let of_chat = json!({ "agent": "pi", "session": session });
    let mut there = open_window(&away.rohan).await;
    // This stands for the hook of the agent. The core knows by the first request that it has one.
    assert_eq!(read(&mut there, "POST", "/memory/later", of_chat.clone()).await["text"], Value::Null);
    // The agent waits for an answer to its question then, so its turn does not end.
    away.rohan.json(&["send", &chat, "Why is the cart slow? Then compact"]);
    let has_task =
        |message: &Value| message["method"] == "session/prompt" && message.to_string().contains("Fix the cart");
    let mut journal = there.journal().await;
    timeout(Duration::from_secs(20), journal.until(has_task)).await.expect("the task comes after the compaction");
    let told = timeout(Duration::from_secs(20), async {
        loop {
            match read(&mut there, "POST", "/memory/later", of_chat.clone()).await["text"].take() {
                Value::String(told) => break told,
                _ => sleep(Duration::from_millis(50)).await,
            }
        }
    });
    assert!(told.await.expect("the records come with the message").contains("It is slow"));

    let helper = far(&["agents", "start", "--agent", "pi", "just help"])["terminal"].as_str().unwrap().to_owned();
    assert_eq!(as_parent(&away.rohan, &helper, &["tasks", "show"])["task"]["number"], number);
}

#[tokio::test]
async fn a_machine_gets_answers_only_for_the_chats_in_the_list() {
    let away = Away::new();
    let ((shop, shop_session), (secret, secret_session), (stranger, _)) = (away.start(), away.start(), away.start());
    away.list(&shop_session, "Shop", false).await;
    away.list(&secret_session, "Secret", true).await;

    let hidden = as_parent(&away.rohan, &secret, &["tasks", "new", "Hide"])["number"].as_str().unwrap().to_owned();
    assert_eq!(refusal_as(&away.rohan, &shop, &["tasks", "show", &hidden])["kind"], "not_found");
    // Somebody started it there, so it keeps the store of the machine.
    as_parent(&away.rohan, &stranger, &["tasks", "new", "Own work"]);
    assert_eq!(open_window(&away.rohan).await.get("/tasks").await["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(open_window(&away.home).await.get("/tasks").await["tasks"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn without_its_home_an_agent_gets_the_reason_and_no_other_store() {
    let away = Away::new();
    let (chat, session) = away.start();
    away.list(&session, "Shop", false).await;
    away.bring().await;
    let number =
        as_parent(&away.rohan, &chat, &["tasks", "new", "Fix the cart"])["number"].as_str().unwrap().to_owned();

    std::fs::write(away.home.root.join("down"), "").unwrap();
    away.rohan.json(&["server", "restart"]);
    wait_until("rohan unreachable", || away.home.json(&["machine", "ls"])["machines"][0]["state"] == "unreachable");
    let failed = refusal_as(&away.rohan, &chat, &["tasks", "show", &number]);
    assert_eq!(failed["kind"], "unavailable");
    assert!(failed["message"].as_str().unwrap().contains("is not connected"), "{failed}");

    std::fs::remove_file(away.home.root.join("down")).unwrap();
    wait_until("rohan is back", || away.home.json(&["machine", "ls"])["machines"][0]["state"] == "connected");
    assert_eq!(as_parent(&away.rohan, &chat, &["tasks", "show", &number])["title"], "Fix the cart");

    away.change(json!({ "op": "remove", "id": session })).await;
    let failed = refusal_as(&away.rohan, &chat, &["tasks", "show", &number]);
    assert!(failed["message"].as_str().unwrap().contains("in its list any more"), "{failed}");
}

#[tokio::test]
async fn an_agent_starts_a_helper_with_a_chat_on_another_machine() {
    let away = Away::new();
    let (chat, session) = start_chat(&away.home, "just Go");
    away.list(&session, "Shop", false).await;
    away.add_to("", &session, "Shop").await;
    let own = |args: &[&str]| as_parent(&away.home, &chat, args);
    let number = own(&["tasks", "new", "Fix the cart"])["number"].as_str().unwrap().to_owned();
    own(&["take", &number]);

    let turns = || away.home.json(&["get", &chat])["turn"].as_u64().unwrap();
    let before = turns();
    let started = own(&["agents", "start", "--on", "rohan", "--title", "Tests", "say<<It works>>"]);
    let helper = started["terminal"].as_str().unwrap().to_owned();
    assert!(helper.starts_with("rohan/t") && started["followed"] == true, "{started}");
    wait_until("the owner hears of the stop", || turns() > before);
    assert_eq!(own(&["agents", "last", &helper])["answer"], "It works");

    let mut there = open_window(&away.rohan).await;
    let listed = there.get("/helpers").await;
    assert_eq!((&listed[0]["title"], &listed[0]["owner"]["session"]), (&json!("Tests"), &json!(session)), "{listed}");
    assert_eq!(listed[0]["folder"].as_str().unwrap(), away.rohan.root.to_str().unwrap());
    assert_eq!(open_window(&away.home).await.get("/helpers/machines").await, json!(["rohan"]));

    // The second question comes after the home knows the helper.
    let there_as = |args: &[&str]| as_parent(&away.rohan, helper.split_once('/').unwrap().1, args);
    for _ in 0..2 {
        assert_eq!(there_as(&["tasks", "show"])["task"]["number"], number);
    }
    assert_eq!(
        there_as(&["memory", "add", "The cart", "--catalog", "Shop", "--about", "All", "--summary", "Slow"])["project"],
        "Shop"
    );

    let (other, next) = start_chat(&away.home, "just Go");
    assert_eq!(refusal_as(&away.home, &other, &["agents", "claim", &helper])["kind"], "conflict");
    assert_eq!(refusal_as(&away.home, &other, &["agents", "close", &helper])["kind"], "invalid_params");
    own(&["agents", "release", &helper]);
    as_parent(&away.home, &other, &["agents", "claim", &helper]);
    own(&["send", &helper, "just more"]);
    as_parent(&away.home, &other, &["agents", "release", &helper]);
    own(&["agents", "claim", &helper]);

    // As when the user begins a new conversation in the chat of the owner.
    let to = json!({ "terminal": chat, "to": other, "chat": { "agent": "pi", "session": next } });
    let handed_over = away.home.connect().call(1, "terminal.hand_over", to);
    assert!(handed_over["error"].is_null(), "{handed_over}");
    let owner_is_next = async {
        while open_window(&away.rohan).await.get("/helpers").await[0]["owner"]["session"] != *next {
            sleep(Duration::from_millis(50)).await;
        }
    };
    timeout(Duration::from_secs(20), owner_is_next).await.expect("the machine hears of the next owner");
    assert_eq!(refusal_as(&away.home, &chat, &["agents", "close", &helper])["kind"], "invalid_params");
    let closed = as_parent(&away.home, &other, &["agents", "close", &helper]);
    assert_eq!(closed["closed"][0]["terminal"], helper, "{closed}");
    wait_until("no helper there", || away.rohan.json(&["ls", "--all"])["terminals"].as_array().unwrap().is_empty());

    // Nobody can name another chat as the owner than the one in the terminal.
    let wanted = json!({ "terminal": other, "owner": chat, "owner_chat": { "agent": "pi", "session": "another" } });
    let followed = away.home.connect().call(1, "terminal.follow", wanted);
    assert!(followed["error"].is_null(), "{followed}");
    let record = away.home.json(&["get", &other]);
    assert!(record["following"].is_object() && record["following"]["owner_chat"].is_null(), "{record}");
}

#[tokio::test]
async fn a_helper_on_another_machine_takes_the_profiles_of_its_owner() {
    let away = Away::new();
    let (chat, _) = start_chat(&away.home, "just Go");
    let scout = json!({
        "name": "Scout", "description": "", "agent": "missing",
        "fallback": { "agent": "pi", "model": "fake/small" },
    });
    let lost = json!({ "name": "Lost", "description": "", "agent": "missing" });
    let settings = json!({ "profiles": [scout, lost] });
    let _ = open_window(&away.home).await.ask("PUT", "/settings", Some(settings)).await;

    let start = ["agents", "start", "--on", "rohan", "--profile"];
    let started = as_parent(&away.home, &chat, &[&start[..], &["Scout", "just help"]].concat());
    assert!(started["fallback_because"].as_str().unwrap().contains("There is no agent missing there. It has "));
    let refused = refusal_as(&away.home, &chat, &[&start[..], &["Lost", "just help"]].concat());
    let message = refused["message"].as_str().unwrap();
    assert!(
        message.starts_with("rohan: There is no agent missing there. It has ") && message.contains("pi"),
        "{message}"
    );

    let fork = refusal_as(&away.home, &chat, &["agents", "start", "--on", "rohan", "--fork", "just help"]);
    assert_eq!(fork["kind"], "usage");
    let unknown = refusal_as(&away.home, &chat, &["agents", "start", "--on", "moria", "just help"]);
    assert_eq!(unknown["kind"], "machine_unknown");
    assert_eq!(open_window(&away.home).await.get("/helpers/machines").await, json!(["rohan"]));
}

#[tokio::test]
async fn a_helper_on_another_machine_ends_with_its_owner_also_after_a_lost_connection() {
    let away = Away::new();
    let (chat, _) = start_chat(&away.home, "just Go");
    let started = as_parent(&away.home, &chat, &["agents", "start", "--on", "rohan", "just help"]);
    let helper = started["terminal"].as_str().unwrap().split_once('/').unwrap().1.to_owned();

    std::fs::write(away.home.root.join("down"), "").unwrap();
    away.rohan.json(&["server", "restart"]);
    let state = || away.home.json(&["machine", "ls"])["machines"][0]["state"].take();
    wait_until("rohan unreachable", || state() == "unreachable");
    let failed = refusal_as(&away.rohan, &helper, &["tasks", "show"]);
    assert_eq!(failed["kind"], "unavailable", "the store of the machine is wrong for it: {failed}");

    // The news of the next owner comes back together with the end of the first one.
    let (other, next) = start_chat(&away.home, "just Go");
    let to = json!({ "terminal": chat, "to": other, "chat": { "agent": "pi", "session": next } });
    let handed_over = away.home.connect().call(1, "terminal.hand_over", to);
    assert!(handed_over["error"].is_null(), "{handed_over}");
    away.home.json(&["kill", &chat]);
    std::fs::remove_file(away.home.root.join("down")).unwrap();
    wait_until("rohan is back", || state() == "connected");
    as_parent(&away.home, &other, &["send", &format!("rohan/{helper}"), "just more"]);
    let listed = open_window(&away.rohan).await.get("/helpers").await;
    assert_eq!(listed[0]["owner"]["session"], *next, "{listed}");

    std::fs::write(away.home.root.join("down"), "").unwrap();
    away.rohan.json(&["server", "restart"]);
    wait_until("rohan unreachable again", || state() == "unreachable");
    away.home.json(&["kill", &other]);
    assert_eq!(away.rohan.json(&["ls"])["terminals"].as_array().unwrap().len(), 1);

    std::fs::remove_file(away.home.root.join("down")).unwrap();
    wait_until("the helper ended", || away.rohan.json(&["ls"])["terminals"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn a_window_learns_the_projects_of_the_machine() {
    let s = Session::new();
    for folder in ["dev/shop", "dev/api", "dev/.cache"] {
        std::fs::create_dir_all(s.root.join(folder)).unwrap();
    }
    std::fs::write(s.root.join("dev/notes.md"), "").unwrap();
    std::os::unix::fs::symlink(s.root.join("dev/api"), s.root.join("dev/linked")).unwrap();

    let mut window = open_window(&s).await;
    let projects = json!({ "home": s.root, "folders": ["api", "linked", "shop"] });
    assert_eq!(window.get("/folders?within=dev").await, projects);
    assert_eq!(window.get("/folders?within=none").await["folders"], json!([]));
}

#[tokio::test]
async fn an_unknown_machine_is_an_error_of_the_command() {
    let s = Session::new();
    let (_, error) = s.err(&["agents", "connect", "--on", "nowhere"]);
    assert_eq!(error["error"]["kind"], "machine_unknown", "{error}");
}

fn extend(s: &Session, name: &str, code: &str) {
    let folder = s.root.join(".circus/extensions").join(name);
    std::fs::create_dir_all(&folder).unwrap();
    let command = format!("{{ description: 'Is {name}', run: async (args: object) => {{ {code} }} }}");
    let script = format!("export default (core: any) => core.addCommand('{name} [word]', {command});");
    std::fs::write(folder.join("core.ts"), script).unwrap();
}

/// The app brings `circus work`, which asks the host in this way.
fn extend_with_work(s: &Session) {
    let folder = s.root.join(".circus/extensions/asks");
    std::fs::create_dir_all(&folder).unwrap();
    let script = "export default (core: any) => {
        const add = (usage: string, path: string, more = {}) => core.addCommand(usage, {
            description: 'Asks the host',
            async run(args: object, context: object) {
                const terminal = (await core.ownAgent(context)) ?? '';
                return { text: 'Asked', json: await core.host('POST', path, { ...args, ...more, terminal }) };
            },
        });
        add('take <number>', '/tasks/take');
        add('finished', '/chats/done');
        add('finish [verification]', '/tasks/end', { as: 'done' });
    };";
    std::fs::write(folder.join("core.ts"), script).unwrap();
}

/// The error of a command, as an agent reads it.
fn refusal(s: &Session, args: &[&str]) -> Value {
    let output = s.cmd().args(args).output().unwrap();
    let error = serde_json::from_slice::<Value>(&output.stderr).unwrap()["error"].take();
    let expected = match error["kind"].as_str().unwrap() {
        "usage" => 2,
        "invalid_params" => 6,
        _ => 1,
    };
    assert_eq!(output.status.code(), Some(expected), "{error}");
    error
}

fn shown(s: &Session, option: &str) -> String {
    String::from_utf8(s.cmd().arg(option).output().unwrap().stdout).unwrap()
}

#[test]
fn an_extension_adds_a_command_to_hc_and_to_its_manual() {
    let s = Session::new();
    extend(&s, "greet", "return { text: 'Hi', json: args };");
    extend(&s, "ls", "return 'mine';");
    assert!(!shown(&s, "--skill").contains("circus greet"), "the manual starts no core");

    assert_eq!(s.json(&["greet", "you"]), json!({ "word": "you" }));
    assert!(s.json(&["ls"])["terminals"].is_array(), "a command of circus itself wins");
    assert!(shown(&s, "--skill").contains("- `greet`: `circus greet [word]`\n"));
    assert!(shown(&s, "--help").contains("circus greet [word]"));

    extend(&s, "greet", "throw new Error('no voice');");
    assert_eq!(refusal(&s, &["greet"])["kind"], "extension_failed");
    assert_eq!(refusal(&s, &["gret"])["kind"], "usage");
    for args in [["help", "agents", "start"], ["agents", "start", "--help"]] {
        let help = String::from_utf8(s.cmd().args(args).output().unwrap().stdout).unwrap();
        assert!(help.contains("\nUsage: circus agents start [OPTIONS] <message>\n"), "a text also in a pipe: {help}");
    }
}

/// The program gets the input, the words and the terminal of the caller, and the caller gets its output and exit code.
#[test]
fn hc_starts_the_program_of_an_extension_in_its_own_place() {
    let s = Session::new();
    let folder = s.root.join(".circus/extensions/tool");
    std::fs::create_dir_all(&folder).unwrap();
    let script =
        r#"printf 'first\n'; read line; printf '%s|%s|%s|%s\n' "$line" "$*" "$MINE" "$GIVEN"; echo bad >&2; exit 7"#;
    let start = json!({ "file": "/bin/sh", "args": ["-c", script, "tool"], "env": { "MINE": "a", "GIVEN": "b" } });
    let code = format!(
        "export default (core: any) => core.addProgram('tool', {{ description: 'A tool', start: () => ({start}) }});"
    );
    std::fs::write(folder.join("core.ts"), code).unwrap();

    let mut tool = s
        .cmd()
        .args(["tool", "--json", "--help", "a b", "--", "-x"])
        .env("GIVEN", "caller")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(tool.stdout.take().unwrap()).lines();
    assert_eq!(lines.next().unwrap().unwrap(), "first", "the output comes while the program runs");
    writeln!(tool.stdin.take().unwrap(), "typed").unwrap();
    assert_eq!(lines.next().unwrap().unwrap(), "typed|--json --help a b -- -x|a|caller");
    let output = tool.wait_with_output().unwrap();
    assert_eq!((output.status.code(), output.stderr.as_slice()), (Some(7), b"bad\n".as_slice()));
}

#[tokio::test]
async fn hc_runs_the_commands_that_the_interface_brings_also_without_a_window() {
    let s = Session::new();
    assert_eq!(refusal(&s, &["wave"])["kind"], "usage");
    assert!(hosts(&s).is_empty(), "a wrong word starts no host");

    let mut window = open_window(&s).await;
    let command = "{ description: 'Waves', run: async () => ({ text: 'Hi', json: { waved: true } }) }";
    let code = format!("export default (core: any) => core.addCommand('wave', {command});");
    let list = json!([{ "name": "wave", "title": "Wave", "files": { "core.ts": code } }]);
    let (_, mut done) = window.ask("PUT", "/extensions", Some(list)).await;
    assert!(next(&mut done).await.is_none());
    drop(window);

    assert_eq!(s.json(&["wave"]), json!({ "waved": true }));
    assert!(shown(&s, "--skill").contains("- `wave`: Wave\n"));
    assert!(shown(&s, "--help").contains("circus wave"));
    assert_eq!(refusal(&s, &["wavy"])["kind"], "usage");
}

#[tokio::test]
async fn helpers_and_terminals_work_on_while_an_extension_ends_node() {
    let mut s = Session::new();
    s.env.push(("HC_QUIET_MS".into(), "100".into()));
    install_fake_pi(&s);
    extend(&s, "bad", "process.kill(process.pid, 'SIGKILL');");
    let show = script(&s, "stty -echo; r state=idle; while read -r l; do echo \"got:$l\"; done");
    let owner = s.json(&["run", "--bg", "sh", "-c", &show])["address"].as_str().unwrap().to_owned();
    wait_until("the owner reports", || get(&s, &owner)["status"]["state"] == "idle");

    let helper = as_parent(&s, &owner, &["agents", "start", "--agent", "pi", "Go"]);
    assert_eq!((&helper["agent"], &helper["followed"]), (&json!("pi"), &json!(true)), "{helper}");
    let host = hosts(&s);
    let mut window = open_window(&s).await;
    let asks = |message: &Value| message["method"] == "elicitation/create";
    let asked = window.journal().await.until(asks).await["id"].clone();
    assert_eq!(refusal(&s, &["bad"])["kind"], "extension_failed");

    let answer = json!({"action": "accept", "content": {"answer": true}});
    window.send(json!({"id": asked, "result": answer})).await;
    wait_until("the owner hears about its helper", || text(&s, &owner).contains("<circus>"));
    assert_eq!(hosts(&s), host);
    assert_eq!(get(&s, helper["terminal"].as_str().unwrap())["state"], "live");
    let next = as_parent(&s, &owner, &["agents", "start", "--agent", "pi", "Go"]);
    assert_ne!(next["terminal"], helper["terminal"]);
}

#[test]
fn an_agent_finishes_its_task_from_a_terminal_below_its_own() {
    let s = Session::new();
    install_fake_pi(&s);
    let chat = s.json(&["agents", "start", "--agent", "pi", "Go"])["terminal"].as_str().unwrap().to_owned();
    let below = as_parent(&s, &chat, &["run", "--bg", "sh", "-c", "sleep 100"])["address"].as_str().unwrap().to_owned();
    extend_with_work(&s);
    let done = as_parent(&s, &chat, &["finished"]);
    assert_eq!(done["agent"], "pi", "{done}");
    assert_eq!(as_parent(&s, &below, &["finished"]), done);
    assert_eq!(refusal(&s, &["finished"])["kind"], "invalid_params");
}

#[tokio::test]
async fn agents_keep_their_tasks_and_steps_and_a_helper_hears_of_the_task() {
    let s = Session::new();
    install_fake_pi(&s);
    extend_with_work(&s);
    let start = || s.json(&["agents", "start", "--agent", "pi", "Go"])["terminal"].as_str().unwrap().to_owned();
    let (first, second) = (start(), start());
    let refused = |agent: &str, args: &[&str]| {
        let out = s.cmd().env("HC_TERMINAL_ID", agent).args(args).output().unwrap();
        assert!(!out.status.success(), "{args:?}");
        serde_json::from_slice::<Value>(&out.stderr).unwrap()["error"].take()
    };

    as_parent(&s, &first, &["todo", "add", "Look", "Fix it"]);
    let made = as_parent(&s, &first, &["tasks", "new", "Fix the login", "--priority", "high"]);
    let number = made["number"].as_str().unwrap();
    let taken = as_parent(&s, &first, &["take", number]);
    assert_eq!((taken["is_yours"].clone(), taken["todo"].as_array().unwrap().len()), (json!(true), 2));
    refused(&second, &["take", number]);
    let half = refused(&first, &["tasks", "new", "Receipts", "--take"])["message"].to_string();
    assert!(half.contains("Made ") && half.contains(number), "it names both tasks: {half}");
    assert_eq!(refused(&second, &["tasks", "show", "NO-1"])["kind"], "not_found");
    assert_eq!(refused(&first, &["tasks", "edit", number, "--priority", "huge"])["kind"], "invalid_params");

    let version = as_parent(&s, &first, &["tasks", "edit", number, "--state", "Begun"])["version"].to_string();
    as_parent(&s, &first, &["tasks", "edit", number, "--state", "Half", "--version", &version]);
    refused(&second, &["tasks", "edit", number, "--state", "Mine", "--version", &version]);
    let steps = as_parent(&s, &first, &["todo", "done", "1"]);
    assert_eq!((&steps["steps"][0]["state"], &steps["steps"][1]["state"]), (&json!("done"), &json!("next")));
    let own = as_parent(&s, &first, &["tasks", "show"])["task"].take();
    assert_eq!(
        (&own["title"], &own["state"], &own["steps"]),
        (&json!("Fix the login"), &json!("Half"), &json!([1, 2]))
    );

    let helper = as_parent(&s, &first, &["agents", "start", "--agent", "pi", "just help"]);
    let helper = helper["terminal"].as_str().unwrap();
    wait_until("the helper hears of the task", || text(&s, helper).contains(number));

    refused(&first, &["finish"]);
    let done = as_parent(&s, &first, &["finish", "The tests pass"]);
    assert_eq!(done["status"], "done");
    assert_eq!(as_parent(&s, &second, &["tasks", "ls"])["count"], 1);
    assert_eq!(as_parent(&s, &second, &["tasks", "search", "login"])["count"], 1);
}

#[test]
fn a_helper_with_a_wrong_option_does_not_start() {
    let s = Session::new();
    install_fake_pi(&s);
    assert_eq!(refusal(&s, &["agents", "start"])["kind"], "usage");
    assert_eq!(refusal(&s, &["agents", "start", "--set", "effort", "Go"])["kind"], "usage");
    assert_eq!(refusal(&s, &["agents", "start", "Go"])["kind"], "invalid_params");
}

#[tokio::test]
async fn a_helper_starts_by_a_profile_of_the_user() {
    let s = Session::new();
    install_fake_pi(&s);
    let start = |args: &[&str]| s.json(&[&["agents", "start", "Go", "--profile"], args].concat());
    let refused = |args: &[&str]| {
        let error = refusal(&s, &[&["agents", "start", "Go", "--profile"], args].concat());
        assert_eq!(error["kind"], "invalid_params");
        error["message"].as_str().unwrap().to_owned()
    };
    assert_eq!(refused(&["Coder"]), "There is no profile Coder. Your user has none");

    let coder = json!({
        "name": "Coder", "description": "Writes code", "agent": "pi", "model": "fake/large", "effort": "low",
        // The fake Pi repeats a message that begins with "just".
        "instructions": "just write tests first.",
    });
    let scout = json!({
        "name": "Scout", "description": "", "agent": "missing", "model": "tiny",
        "fallback": { "agent": "pi", "model": "fake/small" },
    });
    let lost = json!({ "name": "Lost", "description": "", "agent": "missing", "fallback": { "agent": "gone" } });
    let mut settings = json!({ "profiles": [coder, scout, lost] });
    let mut window = open_window(&s).await;
    let _ = window.ask("PUT", "/settings", Some(settings.clone())).await;
    assert_eq!(s.json(&["agents", "profiles"])["profiles"], settings["profiles"]);

    let mut journal = window.journal().await;
    let mut chosen = async || {
        let sets = |message: &Value| message["method"] == "session/set_config_option";
        journal.until(sets).await["params"]["value"].as_str().unwrap().to_owned()
    };
    start(&["coder"]);
    assert_eq!([chosen().await, chosen().await], ["fake/large", "low"]);
    let is_task = |message: &Value| message["params"]["update"]["sessionUpdate"] == "user_message";
    let task = window.journal().await.until(is_task).await["params"]["update"].to_string();
    assert!(task.contains(r"just write tests first.\n\nGo"), "{task}");
    start(&["Coder", "--model", "small", "--effort", "off"]);
    assert_eq!([chosen().await, chosen().await], ["fake/small", "off"], "what the agent names wins");

    assert_eq!(start(&["Scout"])["fallback_because"], "There is no agent missing");
    assert_eq!(chosen().await, "fake/small");
    let refusal = refused(&["Scout", "--model", "large"]);
    assert_eq!(refusal, "There is no agent missing", "the fallback is not what the agent named");
    let both = "There is no agent missing\nThe fallback did not start either: There is no agent gone";
    assert_eq!(refused(&["Lost"]), both);
    assert_eq!(refused(&["Tester"]), "There is no profile Tester. Choose one of: Coder, Scout, Lost");

    settings["extensions_off"] = json!(["workflow"]);
    let _ = window.ask("PUT", "/settings", Some(settings)).await;
    assert_eq!(s.json(&["agents", "profiles"]), json!({ "profiles": [] }));
    let kept = window.get("/settings").await;
    assert_eq!(kept["settings"]["profiles"][0]["name"], "Coder", "the user keeps the profiles");
}
