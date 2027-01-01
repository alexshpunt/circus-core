#![allow(dead_code)]
//! An isolated core on Windows, for each test binary.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use herdr_core::platform::{self, ProcessIdentity};
use herdr_core::rpc::RpcError;
use serde_json::Value;

pub const BIN: &str = env!("CARGO_BIN_EXE_herdr-core");

static LIVE: Mutex<Vec<(String, PathBuf)>> = Mutex::new(Vec::new());

pub struct Session {
    pub name: String,
    pub root: PathBuf,
    /// Every process that `json` named: see `hold_pids`.
    seen: Mutex<Vec<ProcessIdentity>>,
}

impl Session {
    pub fn new() -> Session {
        static N: AtomicU32 = AtomicU32::new(0);
        static WATCHDOG: std::sync::Once = std::sync::Once::new();
        // Abort a hung test binary after the watchdog deadline.
        WATCHDOG.call_once(|| {
            std::thread::spawn(|| {
                let limit = std::env::var("HC_TEST_WATCHDOG_S").ok().and_then(|s| s.parse().ok()).unwrap_or(90);
                std::thread::sleep(Duration::from_secs(limit));
                eprintln!("test binary still running after {limit} s: stopping its cores and aborting");
                // Each stop gets 10 s: the hang may be in stop itself.
                let live = LIVE.lock().unwrap_or_else(|p| p.into_inner()).clone();
                for (name, root) in live {
                    let Ok(mut stop) = cmd(&name, &root).args(["server", "stop"]).spawn() else { continue };
                    let start = std::time::Instant::now();
                    while stop.try_wait().ok().flatten().is_none() && start.elapsed() < Duration::from_secs(10) {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    let _ = stop.kill();
                }
                std::process::abort();
            });
        });
        let name = format!("test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().join(format!("hc-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        LIVE.lock().unwrap().push((name.clone(), root.clone()));
        Session { name, root, seen: Mutex::new(Vec::new()) }
    }

    /// The exit code and stdout. `output()` waits for stdout to close: a core
    /// the CLI started that kept the pipe would hang here.
    pub fn out(&self, args: &[&str]) -> (i32, String) {
        let out = cmd(&self.name, &self.root).args(args).output().unwrap();
        if !out.stderr.is_empty() {
            eprintln!("{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        }
        (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned())
    }

    pub fn json(&self, args: &[&str]) -> Value {
        let (_, text) = self.out(&[&["--json"], args].concat());
        let value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{args:?}: {e}: {text}"));
        hold_pids(&value, &mut self.seen.lock().unwrap());
        value
    }

    pub fn cmd(&self) -> Command {
        cmd(&self.name, &self.root)
    }

    pub fn hc(&self, args: &[&str]) -> Output {
        self.cmd().args(args).stdin(Stdio::null()).output().unwrap()
    }

    /// Runs `circus` with `input` piped into it.
    pub fn hc_input(&self, args: &[&str], input: &[u8]) -> Output {
        let mut command = self.cmd();
        command.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let input = input.to_vec();
        // The program can end before it read everything.
        let feed = std::thread::spawn(move || drop(stdin.write_all(&input)));
        let out = child.wait_with_output().unwrap();
        feed.join().unwrap();
        out
    }

    /// Runs a command that must fail; its exit code and its error.
    pub fn err(&self, args: &[&str]) -> (i32, Value) {
        let out = self.hc(args);
        assert!(!out.status.success(), "{args:?} succeeded");
        let text = String::from_utf8_lossy(&out.stderr);
        let error = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{args:?}: {e}: {text}"));
        (out.status.code().unwrap_or(-1), error)
    }

    pub fn state(&self) -> PathBuf {
        self.root.join("state/circus-core").join(&self.name)
    }

    /// Calls a method of a running core that has no command.
    pub fn ask(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let (run, prefix) = platform::endpoints(&self.state(), herdr_core::place::OWN);
        let stream = platform::connect(&run.join(format!("{prefix}{}.sock", self.name))).unwrap();
        herdr_core::client::call(&stream, method, params)
    }

    /// Starts a program in the background; its address.
    pub fn bg(&self, program: &[&str]) -> String {
        let args: Vec<&str> = ["run", "--bg"].iter().chain(program).copied().collect();
        self.json(&args)["address"].as_str().unwrap().to_string()
    }

    pub fn read(&self, t: &str) -> String {
        self.out(&["read", t]).1
    }

    pub fn shows(&self, t: &str, text: &str) {
        wait_until(&format!("{t} shows {text:?}"), || self.read(t).contains(text));
    }

    /// Keys one by one, like a person typing.
    pub fn typed(&self, t: &str, text: &str) {
        let keys: Vec<String> = text.chars().map(|c| if c == ' ' { "space".into() } else { c.to_string() }).collect();
        let mut args = vec!["keys", t];
        args.extend(keys.iter().map(String::as_str));
        args.push("Enter");
        self.out(&args);
    }

    pub fn file(&self, name: &str, body: &str) -> String {
        let path = self.root.join(name);
        std::fs::write(&path, body).unwrap();
        path.display().to_string()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = cmd(&self.name, &self.root).args(["server", "stop"]).output();
        LIVE.lock().unwrap().retain(|(n, _)| *n != self.name);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

pub fn cmd(session: &str, root: &Path) -> Command {
    cmd_at(Path::new(BIN), session, root)
}

pub fn cmd_at(exe: &Path, session: &str, root: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.current_dir(root)
        .env("LOCALAPPDATA", root.join("local"))
        .env("USERPROFILE", root)
        .env("HC_SESSION", session)
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("HC_SETTLE_MS", "0")
        .env_remove("HC_TERMINAL_ID")
        .env_remove("HC_SOCKET")
        .env_remove("SSH_CONNECTION")
        .env_remove("SSH_CLIENT")
        .env_remove("SSH_TTY");
    cmd
}

pub fn wait_until(what: &str, ok: impl FnMut() -> bool) {
    wait_until_for(what, Duration::from_secs(20), ok);
}

pub fn wait_until_for(what: &str, timeout: Duration, mut ok: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ok() {
        assert!(start.elapsed() < timeout, "timed out waiting: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn alive(pid: u64) -> bool {
    ProcessIdentity::open(pid as i32).is_some()
}

/// Windows can give the PID of an ended process to the next one, such as the
/// new core after a crash. It does not while a handle to the process is open.
fn hold_pids(value: &Value, held: &mut Vec<ProcessIdentity>) {
    match value {
        Value::Object(fields) => {
            held.extend(fields.get("pid").and_then(Value::as_i64).and_then(|pid| ProcessIdentity::open(pid as i32)));
            fields.values().for_each(|v| hold_pids(v, held));
        }
        Value::Array(items) => items.iter().for_each(|v| hold_pids(v, held)),
        _ => {}
    }
}

/// A core that has this name before its first start.
pub fn named_core(name: &str) -> Session {
    let s = Session::new();
    std::fs::create_dir_all(s.state()).unwrap();
    let info = serde_json::json!({ "id": herdr_core::platform::random_hex(), "name": name });
    std::fs::write(s.state().join("core.json"), info.to_string()).unwrap();
    s
}

/// The text of a terminal.
pub fn text(s: &Session, t: &str) -> String {
    s.read(t)
}
