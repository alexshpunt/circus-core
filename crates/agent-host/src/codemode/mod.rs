//! One tool, `codemode`, in place of the own tools of an agent for files and commands. A script in it has the functions
//! of Pi Agent IDE. The user turns this on for each agent with `codemode_agents` in the settings.
//!
//! The program is an MCP server. Each agent learns about it in another way and loses its own tools in another way: with
//! the request that opens the session, or with the environment of its process.

mod codex;

use std::{
    collections::BTreeMap,
    fs,
    path::{self, Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::timeout;

use crate::{
    platform,
    process::{Environment, agent_environment},
};

const OPENCODE_PLUGIN: &str = include_str!("opencode.js");
/// The App knows the tool by this name. Claude Code hides the tools of a server with the name `ide`.
const SERVER: &str = "axi";
/// Where the program tells the chat about each edit and command of a script.
const CALLS_SOCKET: &str = "CODEMODE_CALLS_SOCKET";
/// The first call after the start of the machine can be slow. The user waits for the chat meanwhile.
const CHECK_LIMIT: Duration = Duration::from_secs(10);

const CLAUDE_TOOLS: [&str; 13] = [
    "Read",
    "Write",
    "Edit",
    "MultiEdit",
    "NotebookEdit",
    "Bash",
    "BashOutput",
    "KillShell",
    "Glob",
    "Grep",
    "LS",
    "Monitor",
    "PowerShell",
];

/// Gives the tool to one agent.
#[derive(Clone, Debug)]
pub struct Codemode {
    way: Way,
    /// The command that starts the agent.
    agent: Vec<String>,
    places: Places,
}

#[derive(Clone, Debug)]
pub struct Places {
    /// The command that starts the program. It stays the same after an update.
    pub program: PathBuf,
    /// The socket of the host.
    pub calls: PathBuf,
    pub opencode_plugin: PathBuf,
    /// The file for the models of Codex, which this module writes.
    pub codex_models: PathBuf,
}

#[derive(Clone, Copy, Debug)]
enum Way {
    Claude,
    Codex,
    OpenCode,
}

/// What one process gets in addition. The default is nothing: the agent has its own tools.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Toolset {
    pub environment: BTreeMap<String, String>,
    /// For the parameters of each request that opens the session.
    opening: Value,
}

impl Codemode {
    /// Nothing if the agent cannot work with the tool, or if the program does not run on this system.
    pub fn for_agent(id: &str, command: &[String], places: &Places) -> Option<Self> {
        let way = match id {
            _ if !cfg!(target_os = "linux") => return None,
            "claude" => Way::Claude,
            "codex" => Way::Codex,
            "opencode" => Way::OpenCode,
            _ => return None,
        };
        Some(Self { way, agent: command.to_vec(), places: places.clone() })
    }

    /// Asks this command for what only the agent knows.
    pub fn asking(self, command: &[String]) -> Self {
        Self { agent: command.to_vec(), ..self }
    }

    /// An agent without tools cannot work, so this fails if the program does not run a script now.
    pub async fn toolset(&self) -> Result<Toolset> {
        let environment = agent_environment();
        self.places.check(&environment).await?;
        if let Way::Codex = self.way {
            let write = codex::write_models(&self.agent, &environment, &self.places.codex_models);
            timeout(CHECK_LIMIT, write).await.context("Codex did not tell its models in time")??;
        }
        self.toolset_in(&environment)
    }

    fn toolset_in(&self, environment: &Environment) -> Result<Toolset> {
        let program = text(&self.places.program)?;
        let mut own = BTreeMap::from([(CALLS_SOCKET.to_owned(), text(&self.places.calls)?.to_owned())]);
        let mut add_settings = |name: &str, settings: Value| -> Result<()> {
            own.insert(name.to_owned(), with_settings(environment, name, &settings)?);
            Ok(())
        };
        let servers = json!([{ "type": "stdio", "name": SERVER, "command": program, "args": ["mcp"], "env": [] }]);
        let opening = match self.way {
            Way::Claude => {
                let options = json!({
                    "disallowedTools": CLAUDE_TOOLS,
                    "allowedTools": [format!("mcp__{SERVER}__codemode")],
                });
                json!({ "mcpServers": servers, "_meta": { "claudeCode": { "options": options } } })
            }
            Way::Codex => {
                add_settings("CODEX_CONFIG", codex::settings(text(&self.places.codex_models)?))?;
                json!({ "mcpServers": servers })
            }
            Way::OpenCode => {
                let plugin = text(&self.places.opencode_plugin)?;
                add_settings("OPENCODE_CONFIG_CONTENT", opencode_settings(program, plugin))?;
                Value::Null
            }
        };
        Ok(Toolset { environment: own, opening })
    }
}

impl Places {
    async fn check(&self, environment: &Environment) -> Result<()> {
        if !platform::is_program(&self.program) {
            let failure = fs::read_to_string(self.program.with_extension("failed"));
            bail!("codemode is not installed: {}", failure.as_deref().unwrap_or("Circus still installs it"));
        }
        let mut check = platform::command(&self.program);
        check.arg("check").env_clear().envs(environment).stdin(Stdio::null()).kill_on_drop(true);
        let limit = || format!("codemode did not run a script in {} s", CHECK_LIMIT.as_secs());
        let output = timeout(CHECK_LIMIT, check.output()).await.with_context(limit)?.context("run codemode")?;
        if !output.status.success() {
            bail!("codemode does not work: {}", String::from_utf8_lossy(&output.stderr).trim());
        }
        Ok(())
    }
}

impl Toolset {
    /// Claude Code starts a session again if a later request for it has other servers, so all of them need this.
    pub fn add_to(&self, request: &mut Value) {
        merge(&mut request["params"], &self.opening);
    }

    /// Adds settings to a variable of the process. Those of the user and of codemode in it stay.
    pub fn add_settings(&mut self, name: &str, settings: &Value) -> Result<()> {
        let mut environment = agent_environment();
        environment.extend(self.environment.clone());
        self.environment.insert(name.to_owned(), with_settings(&environment, name, settings)?);
        Ok(())
    }
}

/// OpenCode takes only a folder.
pub fn write_opencode_plugin(folder: &Path) -> Result<PathBuf> {
    let plugin = folder.join("opencode-codemode");
    let context = || format!("write {}", plugin.display());
    fs::create_dir_all(&plugin).with_context(context)?;
    fs::write(plugin.join("index.js"), OPENCODE_PLUGIN).with_context(context)?;
    // OpenCode runs in the folder of its project.
    path::absolute(&plugin).with_context(context)
}

fn opencode_settings(program: &str, plugin: &str) -> Value {
    json!({
        "plugins": [plugin],
        "permissions": [{ "action": "execute", "resource": "*", "effect": "deny" }],
        "mcp": { "servers": { SERVER: { "type": "local", "command": [program, "mcp"], "codemode": false } } },
    })
}

/// The user can have settings in the same variable.
fn with_settings(environment: &Environment, name: &str, settings: &Value) -> Result<String> {
    let mut all = match environment.get(name).filter(|text| !text.trim().is_empty()) {
        Some(text) => serde_json::from_str(text).with_context(|| format!("read the settings in {name}"))?,
        None => json!({}),
    };
    merge(&mut all, settings);
    Ok(all.to_string())
}

/// Adds the fields and the elements of `more`. In all other places `more` wins, but nothing changes nothing.
fn merge(target: &mut Value, more: &Value) {
    match (target, more) {
        (_, Value::Null) => {}
        (Value::Object(target), Value::Object(more)) => {
            for (name, value) in more {
                merge(target.entry(name.clone()).or_insert(Value::Null), value);
            }
        }
        (Value::Array(target), Value::Array(more)) => target.extend(more.iter().cloned()),
        (target, more) => *target = more.clone(),
    }
}

fn text(path: &Path) -> Result<&str> {
    path.to_str().with_context(|| format!("{} is not UTF-8", path.display()))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn toolset(agent: &str, environment: &[(&str, &str)]) -> Result<Toolset> {
        let places = Places {
            program: "/bin/codemode".into(),
            calls: "/calls".into(),
            opencode_plugin: "/plugin".into(),
            codex_models: "/models.json".into(),
        };
        let environment = environment.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned()));
        Codemode::for_agent(agent, &[], &places).unwrap().toolset_in(&environment.collect())
    }

    #[test]
    fn a_request_keeps_its_own_servers_and_settings() {
        let own = json!({ "name": "own" });
        let options = json!({ "model": "small" });
        let params = json!({ "cwd": "/", "mcpServers": [own], "_meta": { "claudeCode": { "options": options } } });
        let mut request = json!({ "method": "session/new", "params": params });
        toolset("claude", &[]).unwrap().add_to(&mut request);

        let params = &request["params"];
        assert_eq!(params["cwd"], "/");
        assert_eq!(params["mcpServers"][0], own);
        assert_eq!(params["mcpServers"][1]["command"], "/bin/codemode");
        assert_eq!(params["_meta"]["claudeCode"]["options"]["model"], "small");
        assert!(params["_meta"]["claudeCode"]["options"]["disallowedTools"].is_array());
    }

    #[test]
    fn an_agent_with_its_own_tools_gets_the_request_as_it_is() {
        let request = json!({ "method": "session/new", "params": { "cwd": "/", "mcpServers": [] } });
        let mut same = request.clone();
        Toolset::default().add_to(&mut same);
        assert_eq!(same, request);
    }

    #[test]
    fn settings_of_the_user_in_the_environment_stay() {
        let own = r#"{ "model": "small", "features": { "web": true } }"#;
        let toolset = toolset("codex", &[("CODEX_CONFIG", own)]).unwrap();
        let settings: Value = serde_json::from_str(&toolset.environment["CODEX_CONFIG"]).unwrap();
        assert_eq!(settings["model"], "small");
        assert_eq!(settings["features"]["web"], true);
        assert_eq!(settings["features"]["shell_tool"], false);
    }

    #[test]
    fn settings_that_nobody_can_read_are_not_replaced() {
        assert!(toolset("opencode", &[("OPENCODE_CONFIG_CONTENT", "{ // mine")]).is_err());
    }
}
