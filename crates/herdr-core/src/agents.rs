//! The agent host: the part of circus that talks with agents in their own protocols, for windows that show chats. It is
//! this very program as a child of the core, so its failure never reaches the core or a terminal. It starts when a
//! window first asks for it, and with the core from then on. Its stdin is a pipe from the core that never carries
//! anything: when the core ends, the pipe ends, and so does the host. The agents run in terminals and outlive both.

use crate::api::AgentsStartResult;
use crate::input::Author;
use crate::paths::Paths;
use crate::rpc::RpcError;
use crate::runtime::Core;
use agent_host::CORE_WRITES;
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio::time::{sleep, timeout};

/// How circus runs as the host.
pub const HOST: &str = "agent-host";
/// The name under which a terminal runs circus as the keeper of one agent (a link in the host's folder).
const KEEPER: &str = if cfg!(windows) { "circus-host.exe" } else { "circus-host" };
/// A profile can take seconds before the host itself starts.
pub const START_LIMIT: Duration = Duration::from_secs(20);

/// The host can start an agent for an answer, and set each of its options.
pub const CALL_LIMIT: Duration = Duration::from_secs(300);

const LOOK_AGAIN: Duration = Duration::from_millis(20);
const FIRST_PAUSE: Duration = Duration::from_millis(250);
const LONGEST_PAUSE: Duration = Duration::from_secs(30);
/// A host that ran for so long had no problem at its start.
const HEALTHY: Duration = Duration::from_secs(60);
/// Marks of the program that started the core. With them an agent thinks that it runs inside another agent.
const FOREIGN: [&str; 5] = ["HERDR", "HC_", "PI_", "CLAUDE", "CODEX_THREAD"];
/// These lead the commands of the host to this core. The last one stops the install of programs for the agents.
const OWN: [&str; 3] = ["HC_SESSION", "HC_SOCKET", "HC_NO_PROGRAMS"];

static RUNS: AtomicBool = AtomicBool::new(false);

/// What `hello` tells about the host.
pub const FEATURE: &str = "agents";

/// What the host remembers. The folder also tells that somebody uses it.
pub fn folder(paths: &Paths) -> PathBuf {
    paths.state.join("agents")
}

/// The commands of the extensions that the interface brings. The host makes this folder.
pub fn brought(paths: &Paths) -> PathBuf {
    folder(paths).join("brought")
}

/// Shorter than the socket of a holder, which `Paths` checked. On Windows it is the name of a pipe.
fn socket(paths: &Paths) -> PathBuf {
    paths.socket.with_extension("agents.sock")
}

/// The arguments of the agent host, if this process is to be one of its programs.
pub fn arguments(mut args: impl Iterator<Item = String>) -> Option<Vec<String>> {
    let program = args.next()?;
    if is_keeper(&program) {
        return Some(args.collect());
    }
    (args.next()? == HOST).then(|| args.collect())
}

fn is_keeper(program: &str) -> bool {
    Path::new(program).file_name().is_some_and(|name| name == KEEPER)
}

/// What stands before words that the core types and that are not the user's. Only a chat understands it.
pub fn mark(argv: &[String], author: Author) -> &'static str {
    let is_chat = argv.first().is_some_and(|program| is_keeper(program));
    if is_chat && author == Author::Core { CORE_WRITES } else { "" }
}

pub fn is_used(core: &Core) -> bool {
    folder(&core.paths).is_dir()
}

/// With the core, for one that had a host before: a message to a chat needs it.
pub fn start_if_used(core: &Arc<Core>) {
    if is_used(core) {
        keep_running(core);
    }
}

/// Starts the host once, and again whenever it ends.
fn keep_running(core: &Arc<Core>) {
    if !RUNS.swap(true, Ordering::SeqCst) {
        tokio::spawn(supervise(core.clone()));
    }
}

pub async fn start(core: &Arc<Core>) -> Result<AgentsStartResult, RpcError> {
    crate::api::not_stopping(&core.lock())?;
    let program = crate::client::own_exe().map_err(|e| RpcError::internal(format!("cannot find circus: {e}")))?;
    keep_running(core);
    let socket = socket(&core.paths);
    let listens = async {
        while agent_host::platform::connect(&socket).await.is_err() {
            sleep(LOOK_AGAIN).await;
        }
    };
    timeout(START_LIMIT, listens).await.map_err(|_| {
        RpcError::new(
            "unavailable",
            format!("the agent host did not start within {} s", START_LIMIT.as_secs()),
            format!("see {}", log(&core.paths).display()),
        )
    })?;
    let text = |path: &Path| path.display().to_string();
    Ok(AgentsStartResult { socket: text(&socket), program: text(&program) })
}

async fn supervise(core: Arc<Core>) {
    let mut pause = FIRST_PAUSE;
    loop {
        let started = Instant::now();
        let end = run(&core).await;
        if core.lock().stopping {
            return;
        }
        match end {
            Ok(status) => eprintln!("core: the agent host ended ({status}), starting it again"),
            Err(error) => eprintln!("core: cannot run the agent host: {error}"),
        }
        if started.elapsed() > HEALTHY {
            pause = FIRST_PAUSE;
        }
        sleep(pause).await;
        pause = (pause * 2).min(LONGEST_PAUSE);
    }
}

async fn run(core: &Core) -> io::Result<ExitStatus> {
    let log = OpenOptions::new().create(true).append(true).open(log(&core.paths))?;
    let program = crate::client::own_exe()?;
    let environment = environment(crate::platform::program_env().await);
    let socket = socket(&core.paths);
    let folder = folder(&core.paths);
    let mut command =
        command(&[&program, Path::new(HOST), Path::new("host"), &socket, &folder, &program], &environment);
    command
        .current_dir(crate::exec::folder(None, true))
        .env_clear()
        .envs(&environment)
        .stdin(Stdio::piped())
        .stdout(log.try_clone()?)
        .stderr(log);
    let mut child = command.spawn()?;
    // `wait` would close the pipe, and the host would end.
    let _pipe = child.stdin.take();
    child.wait().await
}

pub fn log(paths: &Paths) -> PathBuf {
    paths.state.join("agents.log")
}

fn environment(core: BTreeMap<String, String>) -> BTreeMap<String, String> {
    let foreign = |name: &str| {
        // Windows does not tell the case of a name apart.
        let name = if cfg!(windows) { name.to_ascii_uppercase() } else { name.to_owned() };
        FOREIGN.iter().any(|start| name.starts_with(start)) && !OWN.contains(&name.as_str())
    };
    core.into_iter().filter(|(name, _)| !foreign(name)).collect()
}

/// The programs and keys of the agents are often set only for an interactive shell, so the login shell starts the host.
#[cfg(unix)]
fn command(host: &[&Path], environment: &BTreeMap<String, String>) -> Command {
    let line = host.iter().map(|part| quoted(&part.to_string_lossy())).collect::<Vec<_>>().join(" ");
    let shell = environment.get("SHELL").filter(|shell| !shell.is_empty()).map_or("/bin/sh", String::as_str);
    let mut command = Command::new(shell);
    command.args(["-lic", &format!("exec {line}")]);
    crate::platform::exec_group(&mut command);
    command
}

/// Windows keeps the programs and keys of the user in the registry, and `program_env` read it.
#[cfg(windows)]
fn command(host: &[&Path], _: &BTreeMap<String, String>) -> Command {
    let mut command = Command::new(host[0]);
    // The programs that it starts share its console, which nobody sees.
    command.args(&host[1..]).creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    command
}

/// For every shell that knows single quotes, fish too.
#[cfg(unix)]
fn quoted(part: &str) -> String {
    format!("'{}'", part.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_keeps_its_core_but_no_mark_of_another_agent() {
        let names = ["PATH", "HC_SESSION", "HC_SOCKET", "HC_TERMINAL_ID", "CLAUDECODE", "PI_AGENT", "HERDR_X"];
        let kept = environment(names.map(|name| (name.to_owned(), String::new())).into());
        assert_eq!(kept.into_keys().collect::<Vec<_>>(), ["HC_SESSION", "HC_SOCKET", "PATH"]);
    }

    #[test]
    fn hc_is_the_agent_host_by_its_first_argument_and_a_keeper_by_its_name() {
        let arguments = |line: &str| super::arguments(line.split(' ').map(String::from));
        assert_eq!(arguments("/bin/circus agent-host host a b c").unwrap(), ["host", "a", "b", "c"]);
        assert_eq!(arguments(&format!("/state/agents/sessions/{KEEPER} keep a b")).unwrap(), ["keep", "a", "b"]);
        assert_eq!(arguments("/bin/circus agents connect"), None);
        assert_eq!(arguments("/bin/circus"), None);
    }
}
