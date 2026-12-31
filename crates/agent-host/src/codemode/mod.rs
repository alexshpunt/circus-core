//! One tool, `codemode`, in place of the own tools of an agent for files and commands. A script in it has the functions
//! of Pi Agent IDE. The user turns this on for each agent with `codemode_agents` in the settings.
//!
//! The program is an MCP server. Each agent learns about it in another way and loses its own tools in another way: with
//! the request that opens the session, or with the environment of its process.
//!
//! Codex has a script tool of its own. The program runs the scripts of this tool, so Codex needs no server.

mod claude;
mod codex;

use std::{
    collections::BTreeMap,
    fs,
    path::{self, Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::timeout;

pub use codex::write_launcher as write_codex_launcher;

use crate::{
    journal::AgentLog,
    mcp::{self, Own, Servers},
    platform,
    process::{Environment, agent_environment},
};

/// The first file is the plugin, and it loads the second one.
const OPENCODE_PLUGIN: [(&str, &str); 2] =
    [("index.js", include_str!("opencode.js")), ("opencode-tools.js", include_str!("opencode-tools.js"))];
/// The App knows the tool by this name. Claude Code hides the tools of a server with the name `ide`.
const SERVER: &str = "axi";
/// Where the program tells the chat about each edit and command of a script.
const CALLS_SOCKET: &str = "CODEMODE_CALLS_SOCKET";
/// Tells the plugin of OpenCode the servers that scripts have already.
const HIDDEN_SERVERS: &str = "CIRCUS_HIDDEN_SERVERS";
/// The first call after the start of the machine can be slow. The user waits for the chat meanwhile.
const CHECK_LIMIT: Duration = Duration::from_secs(10);

/// KillShell is not here: it is an old name of TaskStop, which also stops helpers. Without Bash, Claude Code has no Monitor.
const CLAUDE_TOOLS: [&str; 12] = [
    "Read",
    "Write",
    "Edit",
    "MultiEdit",
    "NotebookEdit",
    "Bash",
    "BashOutput",
    "Glob",
    "Grep",
    "LS",
    "Monitor",
    "PowerShell",
];

/// Gives the tool to one agent.
#[derive(Clone, Debug)]
pub struct Codemode {
    id: String,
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
    /// The file that starts the program in place of Codex, see [`write_codex_launcher`].
    pub codex_launcher: PathBuf,
    /// The MCP servers for the scripts.
    pub servers: Arc<Servers>,
}

#[derive(Clone, Copy, Debug)]
enum Way {
    /// Scripts have the tools for the web.
    Claude,
    /// Claude Code keeps its own tools for the web.
    ClaudeWithWeb,
    /// The program runs the scripts of Codex.
    Codex,
    /// Codex has its own script tool and also the server. It works in each version of Codex.
    CodexWithServer,
    OpenCode,
}

/// What one process gets in addition. The default is nothing: the agent has its own tools.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Toolset {
    pub environment: BTreeMap<String, String>,
    /// For the parameters of each request that opens the session.
    opening: Value,
    /// The process asks for the records after each tool, see [crate::later]. One from before the hook does not.
    #[serde(default)]
    pub has_record_hook: bool,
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
        Some(Self { id: id.to_owned(), way, agent: command.to_vec(), places: places.clone() })
    }

    /// Asks this command for what only the agent knows.
    pub fn asking(self, command: &[String]) -> Self {
        Self { agent: command.to_vec(), ..self }
    }

    /// An agent without tools cannot work, so this fails if the program does not run a script now. The agent starts in
    /// `folder`.
    pub async fn toolset(&self, folder: &Path, log: &AgentLog) -> Result<Toolset> {
        let environment = agent_environment();
        let copies = self.places.servers.copies(&self.id, folder);
        if let Way::Claude = self.way {
            // Each chat has a process of its own and waits for both checks, so they run at the same time.
            let web = claude::check(&self.places.program, &self.agent, &environment, folder);
            let (scripts, web) = tokio::join!(self.places.check(&environment), web);
            scripts?;
            let Err(error) = web else { return self.toolset_in(Way::Claude, &environment, &copies) };
            log.note(format!("scripts cannot use the web tools of Claude Code, so it keeps them: {error:#}"));
            return self.toolset_in(Way::ClaudeWithWeb, &environment, &copies);
        }
        self.places.check(&environment).await?;
        if let Way::Codex = self.way
            && let Err(error) = codex::check(&self.places.program, &self.agent, &environment).await
        {
            log.note(format!("codemode cannot run the scripts of Codex, so Codex gets it as a server: {error:#}"));
            let write = codex::write_models(&self.agent, &environment, &self.places.codex_models);
            timeout(CHECK_LIMIT, write).await.context("Codex did not tell its models in time")??;
            return self.toolset_in(Way::CodexWithServer, &environment, &copies);
        }
        self.toolset_in(self.way, &environment, &copies)
    }

    /// `copies` are servers in the settings of the agent that scripts have already. The agent works without them.
    fn toolset_in(&self, way: Way, environment: &Environment, copies: &[Own]) -> Result<Toolset> {
        let program = text(&self.places.program)?;
        let mut own = BTreeMap::from([
            (CALLS_SOCKET.to_owned(), text(&self.places.calls)?.to_owned()),
            (mcp::SERVERS_FILE.to_owned(), text(self.places.servers.file())?.to_owned()),
        ]);
        let mut add_settings = |name: &str, settings: Value| -> Result<()> {
            own.insert(name.to_owned(), with_settings(environment, name, &settings)?);
            Ok(())
        };
        let servers = json!([{ "type": "stdio", "name": SERVER, "command": program, "args": ["mcp"], "env": [] }]);
        let opening = match way {
            Way::Claude | Way::ClaudeWithWeb => {
                let mut hidden = CLAUDE_TOOLS.map(str::to_owned).to_vec();
                hidden.extend(copies.iter().map(|own| format!("mcp__{}", name_in_tools(&own.name))));
                if let Way::Claude = way {
                    hidden.extend(claude::WEB_TOOLS.map(str::to_owned));
                    own.insert(claude::AGENT_SERVER.to_owned(), claude::server(&self.agent)?.to_string());
                }
                let options = json!({
                    "disallowedTools": hidden,
                    "allowedTools": [format!("mcp__{SERVER}__codemode")],
                });
                json!({ "mcpServers": servers, "_meta": { "claudeCode": { "options": options } } })
            }
            Way::Codex => {
                add_settings("CODEX_CONFIG", codex::without_copies(copies))?;
                own.insert(codex::PROGRAM.to_owned(), text(&self.places.codex_launcher)?.to_owned());
                own.insert(codex::REAL_CODEX.to_owned(), json!(codex::command(&self.agent, environment)).to_string());
                Value::Null
            }
            Way::CodexWithServer => {
                let models = text(&self.places.codex_models)?;
                add_settings("CODEX_CONFIG", codex::settings_with_server(models, copies))?;
                json!({ "mcpServers": servers })
            }
            Way::OpenCode => {
                let plugin = text(&self.places.opencode_plugin)?;
                add_settings("OPENCODE_CONFIG_CONTENT", opencode_settings(program, plugin))?;
                let names: Vec<_> = copies.iter().map(|own| name_in_tools(&own.name)).collect();
                own.insert(HIDDEN_SERVERS.to_owned(), json!(names).to_string());
                Value::Null
            }
        };
        Ok(Toolset { environment: own, opening, has_record_hook: false })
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

    pub fn add_to_opening(&mut self, parameters: &Value) {
        merge(&mut self.opening, parameters);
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
    for (name, text) in OPENCODE_PLUGIN {
        fs::write(plugin.join(name), text).with_context(context)?;
    }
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

/// Claude Code and OpenCode change the name of a server in this way for the names of its tools.
fn name_in_tools(server: &str) -> String {
    let word = |letter: char| if letter.is_ascii_alphanumeric() || "-_".contains(letter) { letter } else { '_' };
    server.chars().map(word).collect()
}

fn text(path: &Path) -> Result<&str> {
    path.to_str().with_context(|| format!("{} is not UTF-8", path.display()))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::{journal::Journal, mcp::Homes};

    fn toolset(way: Way, environment: &[(&str, &str)]) -> Result<Toolset> {
        toolset_without(way, environment, &[])
    }

    fn toolset_without(way: Way, environment: &[(&str, &str)], copies: &[Own]) -> Result<Toolset> {
        let folder = tempfile::tempdir().unwrap();
        let journal = Arc::new(Journal::create(folder.path()).unwrap());
        let homes = Homes::in_home(folder.path());
        let places = Places {
            servers: Arc::new(Servers::new(Path::new("/host"), "/bin/codemode".into(), homes, journal)),
            program: "/bin/codemode".into(),
            calls: "/calls".into(),
            opencode_plugin: "/plugin".into(),
            codex_models: "/models.json".into(),
            codex_launcher: "/launcher".into(),
        };
        let environment = environment.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned()));
        let codemode = Codemode { id: "agent".to_owned(), way, agent: vec!["/bin/adapter".to_owned()], places };
        codemode.toolset_in(way, &environment.collect(), copies)
    }

    #[test]
    fn a_request_keeps_its_own_servers_and_settings() {
        let own = json!({ "name": "own" });
        let options = json!({ "model": "small" });
        let params = json!({ "cwd": "/", "mcpServers": [own], "_meta": { "claudeCode": { "options": options } } });
        let mut request = json!({ "method": "session/new", "params": params });
        toolset(Way::Claude, &[]).unwrap().add_to(&mut request);

        let params = &request["params"];
        assert_eq!(params["cwd"], "/");
        assert_eq!(params["mcpServers"][0], own);
        assert_eq!(params["mcpServers"][1]["command"], "/bin/codemode");
        assert_eq!(params["_meta"]["claudeCode"]["options"]["model"], "small");
        assert!(params["_meta"]["claudeCode"]["options"]["disallowedTools"].is_array());
    }

    #[test]
    fn claude_code_loses_its_web_tools_only_when_scripts_have_them() {
        let hidden = |toolset: &Toolset| toolset.opening["_meta"]["claudeCode"]["options"]["disallowedTools"].clone();
        let web = json!("WebSearch");

        let moved = toolset(Way::Claude, &[]).unwrap();
        assert!(hidden(&moved).as_array().unwrap().contains(&web));
        let server: Value = serde_json::from_str(&moved.environment[claude::AGENT_SERVER]).unwrap();
        assert_eq!(server["command"], "/bin/adapter");

        let kept = toolset(Way::ClaudeWithWeb, &[]).unwrap();
        assert!(!hidden(&kept).as_array().unwrap().contains(&web));
        assert!(!kept.environment.contains_key(claude::AGENT_SERVER));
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
        let toolset = toolset(Way::CodexWithServer, &[("CODEX_CONFIG", own)]).unwrap();
        let settings: Value = serde_json::from_str(&toolset.environment["CODEX_CONFIG"]).unwrap();
        assert_eq!(settings["model"], "small");
        assert_eq!(settings["features"]["web"], true);
        assert_eq!(settings["features"]["shell_tool"], false);
    }

    #[test]
    fn scripts_have_the_list_and_the_agent_works_without_its_copies() {
        let home = tempfile::tempdir().unwrap();
        let config = "[mcp_servers.docs]\ncommand = \"docs\"\nenv = { TOKEN = \"hunter2\" }\n";
        fs::create_dir(home.path().join(".codex")).unwrap();
        fs::write(home.path().join(".codex/config.toml"), config).unwrap();
        let copies = Homes::in_home(home.path()).of_user();

        let codex = toolset_without(Way::Codex, &[], &copies).unwrap().environment;
        assert_eq!(codex[mcp::SERVERS_FILE], "/host/mcp/servers.json");
        let settings: Value = serde_json::from_str(&codex["CODEX_CONFIG"]).unwrap();
        assert_eq!(settings["mcp_servers"]["docs"], json!({ "enabled": false, "command": "docs" }));

        let with_server = toolset_without(Way::CodexWithServer, &[], &copies).unwrap().environment;
        let settings: Value = serde_json::from_str(&with_server["CODEX_CONFIG"]).unwrap();
        assert_eq!(settings["mcp_servers"]["docs"], json!({ "enabled": false, "command": "docs" }));
        let named = settings["mcp_servers"][SERVER]["env_vars"].as_array().unwrap();
        assert!(named.contains(&mcp::SERVERS_FILE.into()));

        let opencode = toolset_without(Way::OpenCode, &[], &copies).unwrap().environment;
        assert_eq!(opencode[HIDDEN_SERVERS], r#"["docs"]"#);
    }

    #[test]
    fn the_program_starts_in_place_of_codex_and_knows_the_real_one() {
        let toolset = toolset(Way::Codex, &[]).unwrap();
        assert_eq!(toolset.environment[codex::PROGRAM], "/launcher");
        assert_eq!(toolset.environment[codex::REAL_CODEX], r#"["/bin/adapter","cli"]"#);
        assert_eq!(toolset.opening, Value::Null);
    }

    #[test]
    fn the_codex_that_the_user_chose_stays() {
        let toolset = toolset(Way::Codex, &[(codex::PROGRAM, "/own/codex")]).unwrap();
        assert_eq!(toolset.environment[codex::REAL_CODEX], r#"["/own/codex"]"#);
    }

    #[test]
    fn settings_that_nobody_can_read_are_not_replaced() {
        assert!(toolset(Way::OpenCode, &[("OPENCODE_CONFIG_CONTENT", "{ // mine")]).is_err());
    }
}
