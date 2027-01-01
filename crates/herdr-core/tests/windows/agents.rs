//! Agents on Windows: they start, and they work on while the core restarts, crashes or gets an update.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::process::Stdio;

use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};

use super::window::Window;
use super::*;

/// Starts a core that finds a fake Pi first. It is a script for cmd in a folder of a user with a Russian name.
fn start_with_pi(exe: &Path, s: &Session) {
    let bin = s.root.join("Мои программы");
    std::fs::create_dir(&bin).unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\agent-host\tests\fake-pi.mjs");
    std::fs::write(bin.join("pi.cmd"), format!("@node \"{}\" %*\r\n", script.display())).unwrap();
    let former = std::env::var_os("PATH").unwrap();
    let path = std::env::join_paths([bin].into_iter().chain(std::env::split_paths(&former))).unwrap();
    let start = at(exe, s).args(["server", "start"]).env("PATH", path).output().unwrap();
    assert!(start.status.success(), "{start:?}");
}

/// Without the settings of the user who runs the tests.
fn at(exe: &Path, s: &Session) -> Command {
    let mut command = cmd_at(exe, &s.name, &s.root);
    command.env("HC_NO_REGISTRY_ENV", "1").env("HC_NO_PROGRAMS", "1");
    command
}

fn hc(exe: &Path, s: &Session, args: &[&str]) -> Value {
    let out = at(exe, s).args(args).output().unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}\n{}", log(s));
    serde_json::from_slice(&out.stdout).unwrap()
}

fn log(s: &Session) -> String {
    let log = s.root.join("state/circus-core").join(&s.name).join("agents.log");
    std::fs::read_to_string(log).unwrap_or_default()
}

async fn open(exe: &Path, s: &Session) -> Window {
    let mut connect = at(exe, s);
    connect.args(["agents", "connect"]);
    Window::open(connect).await
}

fn asks(message: &Value) -> bool {
    message["method"] == "elicitation/create"
}

/// Waits for the question of the agent in a new host. Gives its ID and the name of the journal of this host.
async fn asked_again(exe: &Path, s: &Session, session: &Value) -> (Value, String) {
    let mut window = open(exe, s).await;
    let host = window.journal_name().await;
    let mut journal = window.journal().await;
    let resume = json!({"sessionId": session, "cwd": s.root, "replayFrom": {"type": "start"}});
    window.request(&mut journal, "session/resume", resume).await;
    (window.journal().await.until(asks).await["id"].clone(), host)
}

#[tokio::test]
async fn an_agent_works_on_through_a_restart_a_crash_and_an_update_of_the_core() {
    let s = Session::new();
    let exe = installed(&s);
    start_with_pi(&exe, &s);
    let project = s.root.join("Мой проект");
    std::fs::create_dir(&project).unwrap();
    let start = at(&exe, &s).args(["agents", "start", "--agent", "pi", "Go"]).current_dir(&project).output().unwrap();
    assert!(start.status.success(), "{start:?}\n{}", log(&s));
    let started: Value = serde_json::from_slice(&start.stdout).unwrap();
    let terminal = started["terminal"].as_str().unwrap();
    let shown = hc(&exe, &s, &["get", terminal]);
    assert!(shown["cwd"].as_str().unwrap().ends_with("Мой проект"), "{shown}");
    let keeper = shown["pid"].as_u64().unwrap();

    let mut window = open(&exe, &s).await;
    let mut hosts = vec![window.journal_name().await];
    assert_eq!(window.get("/agents").await[2]["id"], "pi");
    let question = window.journal().await.until(asks).await;
    let (asked, session) = (question["id"].clone(), question["params"]["sessionId"].clone());

    hc(&exe, &s, &["server", "restart"]);
    let (again, host) = asked_again(&exe, &s, &session).await;
    assert_eq!(again, asked, "after a restart");
    hosts.push(host);

    let core = hc(&exe, &s, &["server", "status"])["pid"].as_u64().unwrap();
    let killed = Command::new("taskkill").args(["/F", "/PID", &core.to_string()]).output().unwrap();
    assert!(killed.status.success(), "{killed:?}");
    wait_until("the end of the core", || !alive(core));
    wait_until("the next core", || at(&exe, &s).args(["server", "status"]).output().unwrap().status.success());
    let (again, host) = asked_again(&exe, &s, &session).await;
    assert_eq!(again, asked, "after a crash");
    hosts.push(host);

    let new = release(&s.root.join("new"), "new-build");
    let update = at(&exe, &s).args(["update", "--from", new.to_str().unwrap()]).output().unwrap();
    assert!(update.status.success(), "{update:?}");
    assert!(marked(&exe, "new-build"));
    let (again, host) = asked_again(&exe, &s, &session).await;
    assert_eq!(again, asked, "after an update");
    hosts.push(host);

    hosts.dedup();
    assert_eq!(hosts.len(), 4, "a new host after each step");
    assert_eq!(hc(&exe, &s, &["get", terminal])["pid"], keeper, "the same keeper all the time");
    let mut window = open(&exe, &s).await;
    let mut journal = window.journal().await;
    window.send(json!({"id": asked, "result": {"action": "accept", "content": {"answer": true}}})).await;
    journal.until(|message| message["params"]["update"]["stopReason"] == "end_turn").await;
    window.request(&mut journal, "session/close", json!({"sessionId": session})).await;
    wait_until("the end of the keeper", || !alive(keeper));
}

/// The console tells the program first. A program that does not listen ends anyway.
#[test]
fn a_program_can_save_its_work_when_its_terminal_ends() {
    let s = Session::new();
    let saved = s.root.join("saved");
    let script = s.file(
        "save.mjs",
        &format!(
            "import {{ writeFileSync }} from 'node:fs';\n\
             process.on('SIGHUP', () => {{ writeFileSync({}, 'work'); process.exit(); }});\n\
             console.log('ready');\nsetInterval(() => {{}}, 1000);\n",
            json!(saved)
        ),
    );
    let t = s.bg(&["node", &script]);
    s.shows(&t, "ready");
    s.json(&["kill", &t]);
    assert_eq!(std::fs::read_to_string(saved).unwrap(), "work");

    let deaf =
        s.file("deaf.mjs", "process.on('SIGHUP', () => {});\nconsole.log('ready');\nsetInterval(() => {}, 1000);\n");
    let t = s.bg(&["node", &deaf]);
    s.shows(&t, "ready");
    let pid = s.json(&["get", &t])["pid"].as_u64().unwrap();
    s.json(&["kill", &t]);
    wait_until("the end of a deaf program", || !alive(pid));
}

/// On Unix `circus` becomes the program. Here it must look the same: the caller gets the output while the program runs, and
/// its exit code. What the program leaves in the background does not keep the caller.
#[test]
fn hc_starts_the_program_of_an_extension_in_its_own_place() {
    let s = Session::new();
    let folder = s.root.join(".circus/extensions/tool");
    std::fs::create_dir_all(&folder).unwrap();
    let script = r#"
        import { spawn } from "node:child_process";
        import { createInterface } from "node:readline";
        const wait = "setTimeout(() => {}, 60_000)";
        const left = spawn(process.execPath, ["-e", wait], { detached: true, stdio: ["ignore", "inherit", "inherit"] });
        left.unref();
        console.log(left.pid);
        for await (const line of createInterface({ input: process.stdin })) {
            console.log(JSON.stringify([line, ...process.argv.slice(2)]));
            break;
        }
        console.log("x".repeat(300_000));
        console.error("bad");
        process.exitCode = 7;
    "#;
    let start = format!("{{ file: process.execPath, args: [{}] }}", json!(s.file("tool.mjs", script)));
    let code = format!(
        "export default (core: any) => core.addProgram('tool', {{ description: 'A tool', start: () => ({start}) }});"
    );
    std::fs::write(folder.join("core.ts"), code).unwrap();

    let words = ["--json", "two\nlines", "Привет \"q\" %PATH%"];
    // As the output of a program that started the caller of circus: each program gets it, and nobody tells it to circus.
    let (mut outer, outer_end) = std::io::pipe().unwrap();
    // SAFETY: the handle is open.
    unsafe { SetHandleInformation(outer_end.as_raw_handle(), HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
    let mut tool = at(Path::new(BIN), &s)
        .arg("tool")
        .args(words)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(outer_end);
    let mut lines = BufReader::new(tool.stdout.take().unwrap()).lines().map(Result::unwrap);
    let left: u64 = lines.next().unwrap().parse().unwrap();
    writeln!(tool.stdin.take().unwrap(), "typed").unwrap();
    let got: Value = serde_json::from_str(&lines.next().unwrap()).unwrap();
    assert_eq!(got, json!(["typed", words[0], words[1], words[2]]));
    assert_eq!(lines.next().unwrap().len(), 300_000);
    assert_eq!(lines.next(), None, "the end of the output");
    let output = tool.wait_with_output().unwrap();
    assert_eq!((output.status.code(), output.stderr.as_slice()), (Some(7), b"bad\n".as_slice()));
    assert_eq!(outer.read(&mut [0]).unwrap(), 0, "the end of the outer output");
    assert!(alive(left), "the process in the background works on");
    Command::new("taskkill").args(["/F", "/PID", &left.to_string()]).output().unwrap();
}
