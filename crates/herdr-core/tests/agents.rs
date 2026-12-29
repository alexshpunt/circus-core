//! The agent host as a child of the core. A window reaches it through `hc agents connect`, as Circus does.
#![cfg(unix)]

mod common;

use common::*;
use h2::{RecvStream, client::SendRequest};
use http::{HeaderMap, Request};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;
use tokio::process::Child;
use tokio::time::timeout;

const PATIENCE: Duration = Duration::from_secs(20);
const JOURNAL: &str = "circus-journal";

/// A window that shows chats.
struct Window {
    _connect: Child,
    http: SendRequest<Body>,
    last_id: u32,
}

type Body = std::io::Cursor<Vec<u8>>;

impl Window {
    async fn open(s: &Session) -> Window {
        Window::open_with(s, &[]).await
    }

    async fn open_with(s: &Session, on: &[&str]) -> Window {
        let mut connect = tokio::process::Command::from(s.cmd());
        connect.args(["agents", "connect"]).args(on).stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true);
        let mut connect = connect.spawn().unwrap();
        let pipes = tokio::io::join(connect.stdout.take().unwrap(), connect.stdin.take().unwrap());
        let (http, connection) = h2::client::Builder::new().handshake(pipes).await.unwrap();
        // It ends with the window, or with the host.
        tokio::spawn(connection);
        Window { _connect: connect, http, last_id: 0 }
    }

    async fn ask(&mut self, method: &str, path: &str, body: Option<Value>) -> (HeaderMap, RecvStream) {
        let request = Request::builder().method(method).uri(format!("http://agents{path}"));
        let request = request.header("content-type", "application/json").body(()).unwrap();
        let answer = async {
            let mut ready = self.http.clone().ready().await.unwrap();
            let (answer, mut send) = ready.send_request(request, body.is_none()).unwrap();
            if let Some(body) = body {
                send.send_data(Body::new(body.to_string().into_bytes()), true).unwrap();
            }
            answer.await.unwrap()
        };
        let (head, body) = timeout(PATIENCE, answer).await.expect("an answer of the host").into_parts();
        assert!(head.status.is_success(), "{path}: {}", head.status);
        (head.headers, body)
    }

    async fn get(&mut self, path: &str) -> Value {
        let (_, mut body) = self.ask("GET", path, None).await;
        let mut whole = Vec::new();
        while let Some(piece) = next(&mut body).await {
            whole.extend(piece);
        }
        serde_json::from_slice(&whole).unwrap()
    }

    /// Which run of the host this window has.
    async fn journal_name(&mut self) -> String {
        let headers = self.ask("GET", "/journal", None).await.0;
        assert_eq!(headers["circus-journal-first"], "1", "the file is far from its limit");
        headers[JOURNAL].to_str().unwrap().to_owned()
    }

    async fn journal(&mut self) -> Journal {
        Journal { body: self.ask("GET", "/journal", None).await.1, rest: Vec::new() }
    }

    async fn send(&mut self, mut message: Value) {
        message["jsonrpc"] = "2.0".into();
        // The answer comes in the journal.
        let _ = self.ask("POST", "/agents/pi/messages", Some(message)).await;
    }

    async fn request(&mut self, journal: &mut Journal, method: &str, params: Value) -> Value {
        self.last_id += 1;
        let id = format!("window-{}", self.last_id);
        self.send(json!({"id": id, "method": method, "params": params})).await;
        let answer = journal.until(|message| message["id"] == *id && message["method"].is_null()).await;
        assert!(answer["error"].is_null(), "{answer}");
        answer["result"].clone()
    }
}

async fn next(body: &mut RecvStream) -> Option<Vec<u8>> {
    let piece = timeout(PATIENCE, body.data()).await.expect("more of the answer")?.unwrap();
    body.flow_control().release_capacity(piece.len()).unwrap();
    Some(piece.to_vec())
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
    let window = Window::open(&s).await;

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

    let window = Window::open(&s).await;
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

/// The live journal, as server-sent events.
struct Journal {
    body: RecvStream,
    rest: Vec<u8>,
}

impl Journal {
    /// The next message that fits.
    async fn until(&mut self, fits: impl Fn(&Value) -> bool) -> Value {
        loop {
            while let Some(end) = self.rest.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = self.rest.drain(..=end).collect();
                let Some(data) = line.strip_prefix(b"data:") else { continue };
                let record: Value = serde_json::from_slice(data).unwrap();
                if fits(&record["message"]) {
                    return record["message"].clone();
                }
            }
            self.rest.extend(next(&mut self.body).await.expect("the journal goes on"));
        }
    }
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

    let mut first = Window::open(&s).await;
    let agents = first.get("/agents").await;
    let ids: Vec<_> = agents.as_array().unwrap().iter().map(|agent| agent["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["codex", "claude", "pi", "opencode"]);
    let mut second = Window::open(&s).await;
    assert_eq!(first.journal_name().await, second.journal_name().await, "one host for all windows");
    assert_eq!(hosts(&s).len(), 1);

    s.json(&["server", "stop"]);
    wait_until("the end of the host", || hosts(&s).is_empty());
}

#[tokio::test]
async fn a_killed_core_takes_its_host_along() {
    let s = Session::new();
    Window::open(&s).await.journal_name().await;
    let host = hosts(&s)[0];
    // SAFETY: a signal to a process of this test.
    unsafe { libc::kill(core_pid(&s) as i32, libc::SIGKILL) };
    wait_until("the end of the host", || !pid_alive(host));
}

#[tokio::test]
async fn a_crash_of_the_host_reaches_neither_the_core_nor_a_terminal() {
    let s = Session::new();
    let terminal = run(&s, &["sh", "-c", "echo before; read line; echo got $line; exec sleep 300"]);
    let mut window = Window::open(&s).await;
    let (core, former) = (core_pid(&s), window.journal_name().await);

    // SAFETY: a signal to a process of this test.
    unsafe { libc::kill(hosts(&s)[0] as i32, libc::SIGKILL) };
    let gone = window.http.clone().ready().await;
    if let Ok(mut http) = gone {
        let request = Request::builder().uri("http://agents/agents").body(()).unwrap();
        let answer = http.send_request(request, true).unwrap().0;
        assert!(timeout(PATIENCE, answer).await.expect("the window learns it").is_err());
    }

    let next = Window::open(&s).await.journal_name().await;
    assert_ne!(next, former, "another run of the host");
    assert_eq!(core_pid(&s), core);
    s.json(&["send", &terminal, "hello"]);
    wait_until("the answer of the terminal", || text(&s, &terminal).contains("got hello"));
}

#[tokio::test]
async fn an_agent_works_on_while_the_core_restarts() {
    let s = Session::new();
    install_fake_pi(&s);
    let mut window = Window::open(&s).await;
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

    let mut window = Window::open(&s).await;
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

    let mut far = Window::open_with(&s, &["--on", "rohan"]).await;
    let mut near = Window::open(&rohan).await;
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

#[tokio::test]
async fn a_window_learns_the_projects_of_the_machine() {
    let s = Session::new();
    for folder in ["dev/shop", "dev/api", "dev/.cache"] {
        std::fs::create_dir_all(s.root.join(folder)).unwrap();
    }
    std::fs::write(s.root.join("dev/notes.md"), "").unwrap();
    std::os::unix::fs::symlink(s.root.join("dev/api"), s.root.join("dev/linked")).unwrap();

    let mut window = Window::open(&s).await;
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
    assert!(!shown(&s, "--skill").contains("hc greet"), "the manual starts no core");

    assert_eq!(s.json(&["greet", "you"]), json!({ "word": "you" }));
    assert!(s.json(&["ls"])["terminals"].is_array(), "a command of hc itself wins");
    assert!(shown(&s, "--skill").contains("`hc greet [word]`"));
    assert!(shown(&s, "--help").contains("hc greet [word]"));

    extend(&s, "greet", "throw new Error('no voice');");
    assert_eq!(refusal(&s, &["greet"])["kind"], "extension_failed");
    assert_eq!(refusal(&s, &["gret"])["kind"], "usage");
    for args in [["help", "agents", "start"], ["agents", "start", "--help"]] {
        let help = String::from_utf8(s.cmd().args(args).output().unwrap().stdout).unwrap();
        assert!(help.contains("\nUsage: hc agents start [OPTIONS] <message>\n"), "a text also in a pipe: {help}");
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

    let mut window = Window::open(&s).await;
    let command = "{ description: 'Waves', run: async () => ({ text: 'Hi', json: { waved: true } }) }";
    let code = format!("export default (core: any) => core.addCommand('wave', {command});");
    let list = json!([{ "name": "wave", "title": "Wave", "files": { "core.ts": code } }]);
    let (_, mut done) = window.ask("PUT", "/extensions", Some(list)).await;
    assert!(next(&mut done).await.is_none());
    drop(window);

    assert_eq!(s.json(&["wave"]), json!({ "waved": true }));
    assert!(shown(&s, "--skill").contains("| `hc wave` | Waves |"));
    assert!(shown(&s, "--help").contains("hc wave"));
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
    let mut window = Window::open(&s).await;
    let asks = |message: &Value| message["method"] == "elicitation/create";
    let asked = window.journal().await.until(asks).await["id"].clone();
    assert_eq!(refusal(&s, &["bad"])["kind"], "extension_failed");

    let answer = json!({"action": "accept", "content": {"answer": true}});
    window.send(json!({"id": asked, "result": answer})).await;
    wait_until("the owner hears about its helper", || text(&s, &owner).contains("<hc>"));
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
    let done = as_parent(&s, &chat, &["agents", "done"]);
    assert_eq!(done["agent"], "pi", "{done}");
    assert_eq!(as_parent(&s, &below, &["agents", "done"]), done);
    assert_eq!(refusal(&s, &["agents", "done"])["kind"], "invalid_params");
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
    let mut window = Window::open(&s).await;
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
