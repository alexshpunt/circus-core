//! The way for the records that come later than their message: a hook of each agent asks the host after each tool, and the
//! agent reads the answer together with the result. No agent shows this as a message, and it starts no turn.
//!
//! Claude Code and Codex run a command, which is this program, see [ask]. The bridge of Pi and a plugin of OpenCode ask the
//! host themselves. A hook that gets no answer in time changes nothing.

mod codex;

use std::{
    fs,
    io::{Read, stdin},
    path::{self, Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail};
pub use codex::Trust;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};

use crate::{codemode::Toolset, context::codex_home, platform};

const OPENCODE_PLUGIN: &str = include_str!("opencode.js");
/// The route of the host. The body names the agent and its session.
pub const ROUTE: &str = "/memory/later";
/// A tool must not feel a host that is busy or gone. The host has the answer ready.
const ANSWER_LIMIT: Duration = Duration::from_millis(300);
/// The agent ends the command after this time, for a machine that is too busy to start it.
const COMMAND_LIMIT_SECONDS: u64 = 2;
const EVENT: &str = "PostToolUse";

/// What the agents need for their hooks.
#[derive(Debug)]
pub struct Hooks {
    /// The program of Circus Core and what it needs to be [ask].
    command: Vec<String>,
    opencode_plugin: PathBuf,
    pub codex: Trust,
}

impl Hooks {
    /// Writes the files of the hooks into the folder of the host. The bridge of Pi is there too.
    pub fn open(core: &str, socket: &Path, folder: &Path) -> Result<Self> {
        let socket = text(socket)?;
        let plugin = folder.join("opencode-records");
        let write =
            |path: PathBuf, text: &str| fs::write(&path, text).with_context(|| format!("write {}", path.display()));
        fs::create_dir_all(&plugin).with_context(|| format!("write {}", plugin.display()))?;
        write(folder.join("circus-host.json"), &json!({ "socket": socket, "route": ROUTE }).to_string())?;
        write(plugin.join("index.js"), OPENCODE_PLUGIN)?;
        Ok(Self {
            command: [core, "agent-host", "later", socket].map(str::to_owned).into(),
            // OpenCode runs in the folder of its project.
            opencode_plugin: path::absolute(&plugin)?,
            codex: Trust::new(folder.join("codex-hook.json"), codex_home().join("config.toml")),
        })
    }

    /// Adds the hook to those of the user. An agent has it also without a decision model, because the user can choose one
    /// while the agent runs.
    pub fn add_to(&self, agent: &str, toolset: &mut Toolset) -> Result<()> {
        match agent {
            "claude" => {
                let (program, arguments) = self.command.split_first().context("the command has a program")?;
                let arguments: Vec<_> = arguments.iter().map(String::as_str).chain([agent]).collect();
                let hook = json!({
                    "type": "command", "command": program, "args": arguments, "timeout": COMMAND_LIMIT_SECONDS,
                });
                let settings = json!({ "hooks": { EVENT: [{ "hooks": [hook] }] } });
                toolset.add_to_opening(&json!({ "_meta": { "claudeCode": { "options": { "settings": settings } } } }));
            }
            "codex" => {
                let hook =
                    json!({ "type": "command", "command": self.codex_command(), "timeout": COMMAND_LIMIT_SECONDS });
                toolset.add_settings("CODEX_CONFIG", &json!({ "hooks": { EVENT: [{ "hooks": [hook] }] } }))?;
                // It does not run the hook before it has the trust.
                return Ok(());
            }
            "opencode" => {
                toolset
                    .add_settings("OPENCODE_CONFIG_CONTENT", &json!({ "plugins": [text(&self.opencode_plugin)?] }))?;
            }
            _ => return Ok(()),
        }
        toolset.has_record_hook = true;
        Ok(())
    }

    /// Codex gives it to the shell of the chat. It takes the trust for exactly this text.
    pub fn codex_command(&self) -> String {
        for_shell(&self.command.iter().map(String::as_str).chain(["codex"]).collect::<Vec<_>>())
    }
}

#[cfg(unix)]
fn for_shell(command: &[&str]) -> String {
    let quoted = command.iter().map(|part| format!("'{}'", part.replace('\'', r"'\''")));
    quoted.collect::<Vec<_>>().join(" ")
}

/// The shell is PowerShell or cmd. PowerShell starts no program whose name is in quotes, but it hands them on to cmd. The
/// other parts have no space.
#[cfg(windows)]
fn for_shell(command: &[&str]) -> String {
    let (program, arguments) = command.split_first().expect("the command has a program");
    format!("cmd /d /c \"{program}\" {}", arguments.join(" "))
}

fn text(path: &Path) -> Result<&str> {
    path.to_str().with_context(|| format!("{} is not UTF-8", path.display()))
}

/// The command of the hook. It prints what the agent has to know, or nothing. A failure is no matter for the agent.
pub async fn ask(socket: &Path, agent: &str) {
    let mut event = String::new();
    // The agent closes it at once.
    if stdin().read_to_string(&mut event).is_ok()
        && let Some(answer) = answer(socket, agent, &event).await
    {
        println!("{answer}");
    }
}

async fn answer(socket: &Path, agent: &str, event: &str) -> Option<Value> {
    let event: Value = serde_json::from_str(event).ok()?;
    // The records are for the agent that got the message, not for one that it started.
    if event["agent_id"].is_string() {
        return None;
    }
    let question = json!({ "agent": agent, "session": event["session_id"] });
    let answer = timeout(ANSWER_LIMIT, post(socket, &question)).await.ok()?.ok()?;
    let output = json!({ "hookEventName": EVENT, "additionalContext": answer["text"].as_str()? });
    Some(json!({ "hookSpecificOutput": output }))
}

async fn post(socket: &Path, question: &Value) -> Result<Value> {
    let body = question.to_string();
    let request = format!(
        "POST {ROUTE} HTTP/1.1\r\nhost: circus\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    let (mut reader, mut writer) = platform::split(platform::connect(socket).await?);
    writer.write_all(request.as_bytes()).await?;
    let mut answer = String::new();
    reader.read_to_string(&mut answer).await?;
    let (head, body) = answer.split_once("\r\n\r\n").context("the host broke off")?;
    if !head.starts_with("HTTP/1.1 200") {
        bail!("the host refused: {body}");
    }
    Ok(serde_json::from_str(body)?)
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::Instant;

    use axum::{Json, Router, routing::post};

    use super::*;

    const LONGEST: Duration = Duration::from_secs(1);

    fn socket(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("circus-later-{}-{name}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        folder.join("s")
    }

    #[tokio::test]
    async fn the_hook_brings_the_text_of_the_host_but_not_to_a_subagent() {
        let socket = socket("host");
        let host = Router::new()
            .route(ROUTE, post(|Json(asked): Json<Value>| async move { Json(json!({ "text": asked.to_string() })) }));
        let listener = platform::listen(&socket).unwrap();
        tokio::spawn(async move { axum::serve(listener, host).await });
        let told = answer(&socket, "codex", r#"{ "session_id": "s1" }"#).await.unwrap();
        let expected =
            json!({ "hookEventName": "PostToolUse", "additionalContext": r#"{"agent":"codex","session":"s1"}"# });
        assert_eq!(told, json!({ "hookSpecificOutput": expected }));
        assert_eq!(answer(&socket, "codex", r#"{ "session_id": "s1", "agent_id": "a1" }"#).await, None);
        assert_eq!(answer(&socket, "codex", "no JSON").await, None);
    }

    #[tokio::test]
    async fn a_host_that_is_silent_or_gone_does_not_hold_the_tool() {
        let silent = socket("silent");
        let _listener = platform::listen(&silent).unwrap();
        for socket in [silent, socket("gone")] {
            let start = Instant::now();
            assert_eq!(answer(&socket, "claude", r#"{ "session_id": "s1" }"#).await, None);
            assert!(start.elapsed() < LONGEST, "{:?}", start.elapsed());
        }
    }
}

#[cfg(test)]
mod shell_tests {
    use std::{env, fs, process::Command};

    use super::for_shell;

    #[cfg(unix)]
    const SHELLS: [&[&str]; 1] = [&["sh", "-c"]];
    #[cfg(windows)]
    const SHELLS: [&[&str]; 2] = [&["powershell", "-NoProfile", "-Command"], &["cmd", "/C"]];

    #[test]
    fn each_shell_starts_a_program_in_a_folder_with_a_space() {
        let folder = env::temp_dir().join(format!("circus later {}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let program = folder.join(if cfg!(windows) { "it's.exe" } else { "it's" });
        let own = env::current_exe().unwrap();
        // Unix starts no file that is still open for writing, also in a process that another test forks.
        #[cfg(unix)]
        std::os::unix::fs::symlink(own, &program).unwrap();
        #[cfg(windows)]
        fs::copy(own, &program).unwrap();
        let text = for_shell(&[program.to_str().unwrap(), "--list", "for_shell_finds_this"]);
        for shell in SHELLS {
            let mut command = Command::new(shell[0]);
            command.args(&shell[1..]);
            #[cfg(windows)]
            if shell[0] == "cmd" {
                // As Codex does.
                std::os::windows::process::CommandExt::raw_arg(&mut command, format!("\"{text}\""));
            } else {
                command.arg(&text);
            }
            #[cfg(unix)]
            command.arg(&text);
            let output = command.output().unwrap();
            let told = String::from_utf8_lossy(&output.stdout);
            assert!(told.contains("0 tests"), "{shell:?} {text}: {told} {}", String::from_utf8_lossy(&output.stderr));
        }
        fs::remove_dir_all(folder).unwrap();
    }
}
