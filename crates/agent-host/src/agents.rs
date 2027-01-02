//! The agents that the host can start.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Result;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Value, json};

use crate::{
    acp_v1::KnownLogin,
    clowns::{Clowns, Outfit},
    codemode::{Codemode, Places, Toolset},
    connection::{Listeners, Recall},
    context,
    extensions::Extensions,
    forks::Forks,
    home::Home,
    instructions::{Instructed, Instructions},
    keeper::Keepers,
    later::Hooks,
    pi::Recordings,
    process::{Environment, agent_environment},
    programs::{Programs, adapters},
    registered::{self, Registered, Registration},
    routines::Routines,
    tasks::Tasks,
    waiting::waiting,
};

/// An interface names with it in `session/close` the session in which another agent goes on.
const GOES_ON_IN: &str = "app.circus/goesOnIn";

/// The protocol that the process of the agent speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    /// Needs no conversion. [`crate::acp`] runs the processes of both versions.
    AcpV2,
    /// Needs a conversion to version 2.
    AcpV1,
    /// The RPC mode of Pi, converted by [`crate::pi`].
    PiRpc,
}

impl Protocol {
    /// Whether the command alone opens the session. For the other agents a host has to do it.
    pub fn opens_session(self) -> bool {
        self == Self::PiRpc
    }
}

/// The process of one session.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Program {
    /// The ID of the agent.
    pub agent: String,
    pub protocol: Protocol,
    pub command: Vec<String>,
    pub folder: PathBuf,
    #[serde(default)]
    pub toolset: Toolset,
}

impl Program {
    /// The environment of a process that starts now.
    pub fn environment(&self) -> Environment {
        let own = self.toolset.environment.clone();
        agent_environment().into_iter().chain(own).collect()
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct AgentSpec {
    pub id: String,
    pub name: String,
    pub protocol: Protocol,
    #[serde(skip)]
    pub command: Vec<String>,
    /// With keepers, the processes of the sessions outlive the host.
    #[serde(skip)]
    pub keepers: Option<Keepers>,
    /// The extensions of Circus.
    #[serde(skip)]
    pub extensions: Extensions,
    /// For an agent that takes the instructions of the extensions only from a file.
    #[serde(skip)]
    pub instructions_file: Option<PathBuf>,
    /// Where the agents of this machine keep the limits of the providers. For OpenCode, whose limits the host asks.
    #[serde(skip)]
    pub limits: Option<PathBuf>,
    /// Where Pi finds the voice messages. The other agents take the sound itself.
    #[serde(skip)]
    pub recordings: Option<Recordings>,
    /// What tells the parts of the context and the system prompt. Pi tells them itself.
    #[serde(skip)]
    pub context: Option<context::Source>,
    /// Answers one question and keeps no session, for [`crate::summaries`]. Empty if the agent cannot do this.
    #[serde(skip)]
    pub ask_once: Vec<String>,
    /// Has the adapter of an agent if the user has none. Without it, the command runs as it is.
    #[serde(skip)]
    pub programs: Option<Arc<Programs>>,
    /// The permanent agents of the user. They have to know that they are some.
    #[serde(skip)]
    pub clowns: Option<Arc<Clowns>>,
    /// What the user tells all agents and those of a project.
    #[serde(skip)]
    pub instructions: Option<Arc<Instructions>>,
    /// Tell the agent of a fork that it is one.
    #[serde(skip)]
    pub forks: Option<Arc<Forks>>,
    /// Bring the results of the routines to the clowns.
    #[serde(skip)]
    pub routines: Option<Arc<Routines>>,
    /// Finds what the memory has for each message.
    #[serde(skip)]
    pub recall: Option<Arc<dyn Recall>>,
    /// The extensions that hear of the sessions.
    #[serde(skip)]
    pub listeners: Option<Arc<dyn Listeners>>,
    /// Bring the records that come later than their message.
    #[serde(skip)]
    pub hooks: Option<Arc<Hooks>>,
    /// An agent gets its task again after a compaction.
    #[serde(skip)]
    pub tasks: Option<Arc<Tasks>>,
    /// A chat that the list of another computer has gets its task and its records from there.
    #[serde(skip)]
    pub home: Option<Arc<Home>>,
    /// What the user or an extension told about an agent that is not of the product. The window shows its icon.
    #[serde(serialize_with = "about_registered")]
    pub registered: Option<Registered>,
    /// The interface learns only whether the agent can work with it.
    #[serde(serialize_with = "is_there")]
    pub codemode: Option<Codemode>,
}

/// Without the variables, which can have keys of the user.
fn about_registered<S: Serializer>(value: &Option<Registered>, serializer: S) -> Result<S::Ok, S::Error> {
    let about = value.as_ref().map(|agent| json!({ "icon": agent.registration.icon, "extension": agent.extension }));
    about.serialize(serializer)
}

fn is_there<S: Serializer>(value: &Option<Codemode>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_bool(value.is_some())
}

impl AgentSpec {
    pub fn new(id: &str, name: &str, protocol: Protocol, command: &[&str]) -> Self {
        Self {
            id: id.to_owned(),
            name: name.to_owned(),
            protocol,
            command: command.iter().map(|part| (*part).to_owned()).collect(),
            keepers: None,
            extensions: Extensions::default(),
            instructions_file: None,
            limits: None,
            recordings: None,
            context: None,
            ask_once: Vec::new(),
            programs: None,
            clowns: None,
            instructions: None,
            forks: None,
            routines: None,
            recall: None,
            listeners: None,
            hooks: None,
            tasks: None,
            home: None,
            registered: None,
            codemode: None,
        }
    }

    /// An agent that is not of the product. The first start learns which version of ACP it speaks.
    pub fn of_registered(agent: Registered, keepers: Option<Keepers>) -> Self {
        let Registration { name, command, .. } = &agent.registration;
        let command: Vec<_> = command.iter().map(String::as_str).collect();
        let spec = Self::new(&agent.id, name, Protocol::AcpV1, &command);
        Self { registered: Some(agent), keepers, ..spec }
    }

    /// Where the process without a session runs. Some agents refuse to start in the home of the user.
    pub fn lobby_folder(&self) -> Option<PathBuf> {
        self.registered.as_ref().map(|_| std::env::temp_dir())
    }

    pub fn known_login(&self) -> Option<KnownLogin> {
        self.registered.as_ref().map(|agent| KnownLogin::in_file(&agent.login))
    }

    /// The environment of each process of this agent.
    pub fn environment(&self) -> Environment {
        let own = self.registered.iter().flat_map(|agent| agent.registration.env.clone());
        agent_environment().into_iter().chain(own).collect()
    }

    /// The process with these arguments after its command.
    pub fn program(&self, arguments: &[&str], folder: &Path) -> Program {
        let arguments = arguments.iter().map(|argument| (*argument).to_owned());
        Program {
            agent: self.id.clone(),
            protocol: self.protocol,
            command: self.command.iter().cloned().chain(arguments).collect(),
            folder: folder.to_owned(),
            toolset: Toolset::default(),
        }
    }

    pub fn asked_by(self, command: &[&str]) -> Self {
        let ask_once = command.iter().map(|part| (*part).to_owned()).collect();
        Self { ask_once, ..self }
    }

    pub fn telling_context(self, source: context::Source) -> Self {
        Self { context: Some(source), ..self }
    }

    /// The bridge is an extension of Pi, so no other agent gets it. The limits of OpenCode go next to it, to those of Pi.
    pub fn extended_by(mut self, extensions: Extensions, bridge: &Path) -> Self {
        if self.id == "opencode" {
            self.limits = bridge.parent().map(|folder| folder.join("limits"));
        }
        if self.protocol == Protocol::PiRpc {
            let bridge = bridge.to_string_lossy().into_owned();
            self.command.extend(["--extension".to_owned(), bridge]);
        }
        self.extensions = extensions;
        self
    }

    /// OpenCode does not take instructions with the request that opens a session.
    pub fn instructed_in(self, folder: &Path) -> Self {
        let instructions_file = (self.id == "opencode").then(|| folder.join("opencode-instructions.md"));
        Self { instructions_file, ..self }
    }

    pub fn recording_to(self, folder: PathBuf) -> Self {
        Self { recordings: Some(Recordings::new(folder)), ..self }
    }

    pub fn with_codemode(self, places: &Places) -> Self {
        Self { codemode: Codemode::for_agent(&self.id, &self.command, places), ..self }
    }

    pub fn adapted_by(self, programs: Arc<Programs>) -> Self {
        Self { programs: Some(programs), ..self }
    }

    pub fn with_clowns(self, clowns: Arc<Clowns>) -> Self {
        Self { clowns: Some(clowns), ..self }
    }

    pub fn with_instructions(self, instructions: Arc<Instructions>) -> Self {
        Self { instructions: Some(instructions), ..self }
    }

    /// Which instructions come with the messages. Nothing for Pi, which takes the present ones in each turn.
    pub fn instructed(&self) -> Option<(&Arc<Instructions>, Instructed)> {
        let instructions = self.instructions.as_ref().filter(|_| self.protocol != Protocol::PiRpc)?;
        let instructed = if self.hears_all_in_messages() {
            Instructed::WithExtensions
        } else if self.instructions_file.is_some() {
            Instructed::ForProjects
        } else {
            Instructed::Whole
        };
        Some((instructions, instructed))
    }

    /// ACP has no field for instructions, so an agent of the user gets even those of the extensions with a message.
    pub fn hears_all_in_messages(&self) -> bool {
        self.registered.is_some()
    }

    pub fn with_forks(self, forks: Arc<Forks>) -> Self {
        Self { forks: Some(forks), ..self }
    }

    pub fn with_routines(self, routines: Arc<Routines>) -> Self {
        Self { routines: Some(routines), ..self }
    }

    pub fn with_recall(self, recall: Arc<dyn Recall>) -> Self {
        Self { recall: Some(recall), ..self }
    }

    pub fn with_listeners(self, listeners: Arc<dyn Listeners>) -> Self {
        Self { listeners: Some(listeners), ..self }
    }

    pub fn with_hooks(self, hooks: Arc<Hooks>) -> Self {
        Self { hooks: Some(hooks), ..self }
    }

    pub fn with_tasks(self, tasks: Arc<Tasks>) -> Self {
        Self { tasks: Some(tasks), ..self }
    }

    pub fn with_home(self, home: Arc<Home>) -> Self {
        Self { home: Some(home), ..self }
    }

    /// What the agent has to get if this session is one of a clown, see [`Clowns::outfit`].
    pub async fn outfit_of_clown(&self, session: Option<&str>, params: &Value) -> Option<Outfit> {
        self.clowns.as_ref()?.outfit(&self.id, session, params).await
    }

    /// The agent goes on with a session after others, if `params` of the request say so, see [`Clowns::resumes`].
    pub async fn resumes_after_others(&self, session: &str, params: &Value) -> Result<()> {
        let Some(clowns) = self.clowns.clone() else { return Ok(()) };
        let (agent, session, params) = (self.id.clone(), session.to_owned(), params.clone());
        waiting(move || clowns.resumes(&agent, &session, &params)).await
    }

    /// Before the agent of a session closes: another one goes on with its work, if `params` of the request name it.
    pub async fn hand_over(&self, params: &Value) -> Result<()> {
        let next = params["_meta"][GOES_ON_IN].as_str();
        let session = params["sessionId"].as_str();
        let Some(((next, session), keepers)) = next.zip(session).zip(self.keepers.as_ref()) else {
            return Ok(());
        };
        keepers.hand_over(session, next).await
    }

    /// Whether this machine has the program. One that the user added answered before it came into the list.
    pub fn is_installed(&self) -> bool {
        self.registered.is_some() || self.command.first().is_some_and(|command| adapters::can_run(command))
    }

    /// The same agent with a command that is on this machine. It can wait for an install.
    pub async fn with_adapter(mut self) -> Result<Self> {
        if let Some(agent) = &self.registered {
            self.protocol = registered::ask(&agent.registration).await?.protocol;
            return Ok(self);
        }
        if let Some(programs) = &self.programs {
            self.command = programs.command_of_agent(&self.command).await?;
            self.codemode = self.codemode.map(|codemode| codemode.asking(&self.command));
        }
        Ok(self)
    }

    pub fn kept_by(self, keepers: Option<Keepers>) -> Self {
        Self { keepers, ..self }
    }
}

/// The agents of the product.
pub fn known_agents(keepers: Option<Keepers>) -> Vec<AgentSpec> {
    let agents = [
        AgentSpec::new("codex", "Codex", Protocol::AcpV2, &["codex-acp"])
            .telling_context(context::Source::CodexSessions(context::codex_sessions()))
            .asked_by(&[
                "codex",
                "exec",
                "--ephemeral",
                "--skip-git-repo-check",
                "--sandbox",
                "read-only",
                "--color",
                "never",
                "--model",
                "{model}",
                "--effort",
                "{effort}",
                "-",
            ]),
        AgentSpec::new("claude", "Claude Code", Protocol::AcpV2, &["claude-agent-acp"])
            .telling_context(context::Source::ClaudeTranscripts(context::claude_projects()))
            .asked_by(&[
                "claude",
                "--print",
                "--no-session-persistence",
                "--setting-sources",
                "",
                "--tools",
                "",
                "--system-prompt",
                "{prompt}",
                "--model",
                "{model}",
                "--effort",
                "{effort}",
            ]),
        AgentSpec::new("pi", "Pi", Protocol::PiRpc, &["pi", "--mode", "rpc"]).asked_by(&[
            "pi",
            "--print",
            "--no-session",
            "--no-extensions",
            "--no-tools",
            "--no-mcp",
            "--no-skills",
            "--no-prompt-templates",
            "--no-context-files",
            "--no-themes",
            "--no-approve",
            "--system-prompt",
            "{prompt}",
            "--model",
            "{model}",
            "--thinking",
            "{effort}",
        ]),
        AgentSpec::new("opencode", "OpenCode", Protocol::AcpV1, &["opencode", "acp"])
            .telling_context(context::Source::OpenCodeDatabase(context::opencode_database()))
            // It has no way to keep no session, so the session is at least not in the lists.
            .asked_by(&["opencode", "run", "--standalone", "--archived", "--model", "{model}#{effort}"]),
    ];
    let kept = agents.map(|agent| agent.kept_by(keepers.clone()));
    kept.into()
}
