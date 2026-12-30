//! Several hosts, one after the other, with the same keepers and a fake Herdr Core.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};

use agent_host::{
    agents::{AgentSpec, Protocol},
    history::Store,
    keeper::Keepers,
};
use serde_json::Value;
use tokio::time::{sleep, timeout};

use super::{Run, empty_history, fake_agent};

/// What `hc send` types for the message "Go".
pub const GO: &str = "\x1b[200~Go\x1b[201~\r";
/// What `hc interrupt` types.
pub const ESCAPE: &str = "\x1b";
pub const PATIENCE: Duration = Duration::from_secs(15);

#[cfg(unix)]
pub const CORE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake-core.mjs");
#[cfg(windows)]
pub const CORE: &str = env!("CARGO_BIN_EXE_fake-core");
/// Names the test process whose files another process uses.
pub const OWNER: &str = "CIRCUS_TEST_OWNER";
/// The files of all sessions together.
const SHARED: [&str; 3] = ["circus-host", "circus-host.exe", "host.sock"];

pub struct Hosts {
    name: &'static str,
    protocol: Protocol,
    script: &'static str,
    /// Short, because the path of a socket has a limit.
    sockets: PathBuf,
}

impl Hosts {
    pub fn new(name: &'static str, protocol: Protocol, script: &'static str) -> Self {
        let owner = std::env::var(OWNER).unwrap_or_else(|_| std::process::id().to_string());
        let sockets = std::env::temp_dir().join(format!("circus-{name}-{owner}"));
        Self { name, protocol, script, sockets }
    }

    pub fn name(&self) -> &str {
        self.name
    }

    /// The agent of the script, with the keepers.
    pub fn agent(&self) -> AgentSpec {
        let program = Path::new(env!("CARGO_BIN_EXE_agent-host"));
        let keepers = Keepers::new(CORE.to_owned(), program, self.sockets.clone()).unwrap();
        fake_agent(self.protocol, self.script).kept_by(Some(keepers))
    }

    pub async fn start(&self, number: usize) -> Run {
        self.start_with_history(number, empty_history()).await
    }

    pub async fn start_with_history(&self, number: usize, store: Arc<Store>) -> Run {
        let name = format!("{}-{number}", self.name);
        Run::start_with_history(&name, self.agent(), store).await
    }

    /// Each running session has three: a socket, a transcript and what a keeper needs to start.
    pub fn files(&self) -> usize {
        let entries = fs::read_dir(&self.sockets).unwrap();
        let names = entries.map(|entry| entry.unwrap().file_name());
        names.filter(|name| !SHARED.contains(&name.to_str().unwrap())).count()
    }

    pub fn folder(&self) -> &Path {
        &self.sockets
    }

    /// The files of the terminals in the fake Core.
    pub fn terminals(&self) -> PathBuf {
        self.sockets.with_file_name(format!("{}-terminals", self.sockets.file_name().unwrap().display()))
    }

    /// The only terminal.
    fn terminal(&self) -> String {
        self.terminals().join("t0").to_str().unwrap().to_owned()
    }

    /// Everything that the terminal got until now.
    pub fn screen(&self) -> String {
        fs::read_to_string(format!("{}.screen", self.terminal())).unwrap()
    }

    /// The states that the terminal told the core, in their order.
    pub fn states(&self) -> Vec<String> {
        let screen = self.screen();
        let reports = screen.split("\x1b]7501;state=").skip(1);
        let mut states: Vec<_> = reports.map(|report| report.split(':').next().unwrap().to_owned()).collect();
        // A new title comes with the state too.
        states.dedup();
        states
    }

    /// How often a program started in the terminal.
    pub fn starts(&self) -> usize {
        self.screen().matches("\x1b[?2004h").count()
    }

    /// The fake Core tells this to everybody who listens to its events.
    pub fn tell(&self, event: &Value) {
        let path = self.events();
        let mut events = OpenOptions::new().create(true).append(true).open(path).unwrap();
        writeln!(events, "{event}").unwrap();
    }

    /// Gives the fake Core a terminal that no chat runs in. Returns its address.
    pub fn add_terminal(&self, name: &str, content: &Value) -> String {
        let path = self.terminals().join(name);
        fs::write(&path, content.to_string()).unwrap();
        path.to_str().unwrap().to_owned()
    }

    fn events(&self) -> PathBuf {
        self.terminals().with_extension("events")
    }

    pub fn type_keys(&self, keys: &str) {
        let file = format!("{}.keys", self.terminal());
        #[cfg(unix)]
        fs::write(file, keys).unwrap();
        // A file and no pipe: the fake Core removes it after it read the keys, so they must not get new text before.
        #[cfg(windows)]
        {
            let start = std::time::Instant::now();
            while Path::new(&file).exists() {
                assert!(start.elapsed() < PATIENCE, "nobody reads the keys");
                std::thread::sleep(Duration::from_millis(5));
            }
            let new = format!("{file}.new");
            fs::write(&new, keys).unwrap();
            fs::rename(new, file).unwrap();
        }
    }

    /// Runs a command of the fake Core for the terminal.
    pub fn core(&self, command: &str) {
        let status = Command::new(CORE).args([command, &self.terminal()]).status().unwrap();
        assert!(status.success(), "{command}");
    }

    /// Kills the keeper before it can say anything. The terminal then has this state, or it is gone.
    pub fn end_silently(&self, state: Option<&str>) {
        let terminal = self.terminal();
        let mut facts: Value = serde_json::from_str(&self.recovery()).unwrap();
        match state {
            Some(state) => {
                facts["state"] = state.into();
                fs::write(&terminal, facts.to_string()).unwrap();
            }
            None => fs::remove_file(&terminal).unwrap(),
        }
        let pid = fs::read_to_string(format!("{terminal}.pid")).unwrap();
        #[cfg(unix)]
        let killed = Command::new("kill").args(["-KILL", "--", &format!("-{pid}")]).status();
        #[cfg(windows)]
        let killed = Command::new("taskkill").args(["/F", "/PID", &pid]).status();
        assert!(killed.unwrap().success());
    }

    /// Whether the fake Core has a command to start the terminal again.
    pub fn recovers(&self) -> bool {
        self.recovery().contains("\"recovery\"")
    }

    /// What the fake Core knows about the terminal, with the command to start it again.
    pub fn recovery(&self) -> String {
        fs::read_to_string(self.terminal()).unwrap()
    }

    /// Ends the agent alone, as a crash does.
    pub fn crash_agent(&self) {
        let keeper = fs::read_to_string(format!("{}.pid", self.terminal())).unwrap();
        #[cfg(unix)]
        let killed = Command::new("pkill").args(["-KILL", "-P", &keeper]).status();
        #[cfg(windows)]
        let killed = {
            let children =
                format!("Get-CimInstance Win32_Process -Filter \"ParentProcessId={keeper} AND Name='node.exe'\"");
            let kill = format!("{children} | ForEach-Object {{ Stop-Process -Force -Id $_.ProcessId }}");
            Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", &kill]).status()
        };
        assert!(killed.unwrap().success());
    }

    pub fn has_terminal(&self) -> bool {
        Path::new(&self.terminal()).exists()
    }
}

/// The folder of a session. The fake agents use files in it to tell and to learn when to go on.
pub struct Folder(pub PathBuf);

impl Folder {
    pub fn new(name: &str) -> Self {
        let name = format!("circus-{name}-{}-work", std::process::id());
        let path = std::env::temp_dir().join(name);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn write(&self, file: &str) {
        fs::write(self.0.join(file), "").unwrap();
    }

    pub fn remove(&self, file: &str) {
        fs::remove_file(self.0.join(file)).unwrap();
    }

    pub fn has(&self, file: &str) -> bool {
        self.0.join(file).exists()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub async fn until(what: &str, is_true: impl Fn() -> bool) {
    let looks = async {
        while !is_true() {
            sleep(Duration::from_millis(10)).await;
        }
    };
    let come = timeout(PATIENCE, looks).await;
    assert!(come.is_ok(), "{what}");
}

impl Drop for Hosts {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.sockets);
        let _ = fs::remove_dir_all(self.terminals());
        let _ = fs::remove_file(self.events());
    }
}
