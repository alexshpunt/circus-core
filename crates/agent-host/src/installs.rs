//! Which agents are on this machine, and the command that installs each one. The windows show the command and start it
//! in a terminal, because an installer can ask questions.

use std::{path::Path, time::Duration};

use serde::Serialize;
use tokio::time::timeout;

use crate::{platform, process::agent_environment, programs::adapters};

/// The first start after an install can be slow, because Windows checks each new program.
const VERSION_LIMIT: Duration = Duration::from_secs(20);

/// What is on this machine of one agent. An agent without a program is not there.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Installed {
    id: String,
    /// The agent, or else the adapter of the user that runs it.
    program: Option<String>,
    /// That of the agent itself. `None` if nobody asked for it, or if the program does not start or tells no version.
    version: Option<String>,
    /// That of the agent inside its adapter, which the chats use. `None` for an agent without an adapter.
    pub chat_version: Option<String>,
    /// What [`shell_command`] runs, so that the user can run it too.
    command: String,
}

/// The command from the page of the agent for this system, or `None` for an agent without one.
pub fn command_for(agent: &str) -> Option<String> {
    if cfg!(windows) { on_windows(agent) } else { on_unix(agent).map(str::to_owned) }
}

fn on_unix(agent: &str) -> Option<&'static str> {
    Some(match agent {
        "claude" => "curl -fsSL https://claude.ai/install.sh | bash",
        "codex" => "curl -fsSL https://chatgpt.com/codex/install.sh | sh",
        "pi" => "curl -fsSL https://pi.dev/install.sh | sh",
        "opencode" => "curl -fsSL https://opencode.ai/v2/install | bash",
        _ => return None,
    })
}

fn on_windows(agent: &str) -> Option<String> {
    let line = match agent {
        "claude" => "irm https://claude.ai/install.ps1 | iex",
        "codex" => "irm https://chatgpt.com/codex/install.ps1 | iex",
        "pi" => "irm https://pi.dev/install.ps1 | iex",
        "opencode" => return Some(through_npm("@opencode/cli", platform::folder_of_npm().as_deref())),
        _ => return None,
    };
    Some(line.to_owned())
}

/// `folder` has the npm of Circus. Without it, the user has one in `PATH`. Only this one process gets the folder.
fn through_npm(package: &str, folder: Option<&Path>) -> String {
    let install = format!("npm.cmd install -g --prefix \"$env:APPDATA\\npm\" \"{package}\"");
    match folder {
        Some(folder) => {
            // A quote in single quotes is written twice.
            let folder = folder.to_string_lossy().replace('\'', "''");
            format!("$env:Path = '{folder};' + $env:Path\n{install}")
        }
        None => install,
    }
}

/// The program and the arguments that run the command as the user would run it.
pub fn shell_command(command: &str) -> Vec<String> {
    let shell: &[&str] = if cfg!(windows) {
        &["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass", "-Command"]
    } else {
        &["sh", "-c"]
    };
    shell.iter().copied().chain([command]).map(str::to_owned).collect()
}

/// Looks for the agent. The command of each agent has the ID as its name. The version costs a start of the program.
pub async fn look(agent: &str, with_version: bool) -> Option<Installed> {
    let command = command_for(agent)?;
    let program = platform::find_program(agent);
    let version = match &program {
        Some(program) if with_version => version_of(program).await,
        _ => None,
    };
    let program = program.or_else(|| adapters::of_user(agent)).map(|path| path.to_string_lossy().into_owned());
    Some(Installed { id: agent.to_owned(), program, version, chat_version: None, command })
}

async fn version_of(program: &Path) -> Option<String> {
    let mut asked = platform::command(program);
    asked.arg("--version").env_clear().envs(agent_environment()).stdin(std::process::Stdio::null()).kill_on_drop(true);
    let output = timeout(VERSION_LIMIT, asked.output()).await.ok()?.ok()?;
    if !output.status.success() {
        return None;
    }
    // Pi writes its version to the errors.
    let text = [output.stdout, output.stderr].map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).join("\n");
    find_version(&text)
}

/// `2.1.358` of `2.1.358 (Claude Code)`, `codex-cli 0.180.0` or `v1.12.0`.
fn find_version(text: &str) -> Option<String> {
    let words = text.split_whitespace().map(|word| word.trim_start_matches('v'));
    words
        .into_iter()
        .find(|word| word.starts_with(|c: char| c.is_ascii_digit()) && word.contains('.'))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_version_of_each_agent() {
        for (text, version) in
            [("2.1.358 (Claude Code)", "2.1.358"), ("codex-cli 0.180.0\n", "0.180.0"), ("\nv1.12.0", "1.12.0")]
        {
            assert_eq!(find_version(text).as_deref(), Some(version));
        }
        assert_eq!(find_version("command not found: 7"), None);
    }

    #[test]
    fn npm_of_circus_is_only_for_this_install() {
        let own = through_npm("x", Some(Path::new("C:\\it's\\24.0.0")));
        assert_eq!(own.lines().next(), Some("$env:Path = 'C:\\it''s\\24.0.0;' + $env:Path"));
        assert!(!through_npm("x", None).contains("$env:Path"));
    }

    #[test]
    fn each_agent_of_the_product_has_a_command() {
        for agent in crate::agents::known_agents(None) {
            assert!(on_unix(&agent.id).is_some() && on_windows(&agent.id).is_some(), "{}", agent.id);
        }
    }
}
