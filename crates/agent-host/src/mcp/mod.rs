//! The MCP servers whose tools scripts of [`crate::codemode`] can call. All agents share this list, and one login is
//! enough for all of them.
//!
//! The program codemode is the only client of the servers: it reads the list for each script and keeps the logins. This
//! module only writes the list. It asks the program for the state of a server and keeps the answer until the host ends.

mod found;
mod program;

use std::{
    collections::{BTreeMap, HashMap},
    fmt, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{task::AbortHandle, time::sleep};
use uuid::Uuid;

pub use found::{Homes, Own};
use program::{Outcome, Program};
pub use program::{SERVERS_FILE, Tool};

use crate::{
    journal::{Direction, Entry, Journal},
    platform,
    work::WORK_CHANGED,
};

/// The file and the logins next to it are in this folder of the host.
const FOLDER: &str = "mcp";
/// How long the user can take a removal back. The login stays as long.
const UNDO_LIMIT: Duration = Duration::from_secs(5 * 60);
/// Scripts have functions of codemode at these names.
const RESERVED_NAMES: [&str; 7] = ["bash", "edit", "lsp", "powershell", "read", "tmux", "write"];

/// The names and the values of the variables or the headers.
pub type Secrets = BTreeMap<String, String>;

/// One entry of the file. The program knows this form too.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Server {
    /// The program keeps the login under it.
    pub id: String,
    /// Scripts call the server by it.
    pub name: String,
    #[serde(default)]
    pub note: String,
    pub on: bool,
    #[serde(flatten)]
    pub reach: Reach,
    /// In milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    #[serde(default)]
    pub tools_off: Vec<String>,
}

/// How to connect.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Reach {
    Web {
        url: String,
        #[serde(default)]
        headers: Secrets,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        oauth: Option<Value>,
    },
    Command {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: Secrets,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
}

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    servers: Vec<Server>,
    /// The servers that the user removed. Their logins still have to go.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    removed: Vec<String>,
}

/// A new server, as the user typed it.
#[derive(Deserialize)]
pub struct Draft {
    name: String,
    address: String,
    #[serde(default)]
    note: String,
    #[serde(default)]
    secrets: String,
}

/// Only the given fields change.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Change {
    on: Option<bool>,
    note: Option<String>,
    secrets: Option<String>,
    tool: Option<Switch>,
}

#[derive(Deserialize)]
struct Switch {
    name: String,
    on: bool,
}

/// What the settings show.
#[derive(Debug, Serialize)]
pub struct Shown {
    pub id: String,
    pub name: String,
    pub note: String,
    pub on: bool,
    pub address: String,
    pub is_web: bool,
    /// One on each line, as `NAME=value`.
    pub secrets: String,
    pub state: State,
    pub reason: Option<String>,
    /// The page for the login.
    pub url: Option<String>,
    pub login: bool,
    pub account: Option<String>,
    pub tools: Vec<ShownTool>,
}

#[derive(Debug, Serialize)]
pub struct ShownTool {
    #[serde(flatten)]
    pub tool: Tool,
    pub on: bool,
}

/// A server in the settings of the agents.
#[derive(Debug, Serialize)]
pub struct Offer {
    /// For [`Servers::import`].
    pub key: String,
    pub name: String,
    pub address: String,
    pub agents: Vec<&'static str>,
    pub is_there: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Off,
    Connecting,
    /// Needs a login in the browser.
    Login,
    /// The user logs in now.
    Waiting,
    Failed,
    Ready,
}

/// The user has to do something else.
#[derive(Debug)]
pub struct Refused(String);

impl fmt::Display for Refused {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

fn refused<T>(message: impl Into<String>) -> Result<T> {
    Err(Refused(message.into()).into())
}

/// What the program told about a server.
#[derive(Default)]
struct Live {
    state: State,
    reason: Option<String>,
    url: Option<String>,
    login: bool,
    account: Option<String>,
    tools: Vec<Tool>,
    /// An answer to an earlier question does not count.
    attempt: u64,
    work: Option<Running>,
}

/// Ends the program with the question.
struct Running(AbortHandle);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Work {
    Check,
    Login,
    Logout,
}

#[derive(Default)]
struct Memory {
    live: HashMap<String, Live>,
    attempts: u64,
    /// The removed servers with their former places.
    removed: Vec<(usize, Server)>,
}

pub struct Servers {
    file: PathBuf,
    program: Program,
    homes: Homes,
    journal: Arc<Journal>,
    /// Who holds it can also change the file.
    memory: Mutex<Memory>,
}

impl fmt::Debug for Servers {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.debug_struct("Servers").field("file", &self.file).finish_non_exhaustive()
    }
}

impl Servers {
    /// `folder` is the one of the host, with its whole path. `program` is the command of codemode.
    pub fn new(folder: &Path, program: PathBuf, homes: Homes, journal: Arc<Journal>) -> Self {
        let file = folder.join(FOLDER).join("servers.json");
        let program = Program::new(program, file.clone());
        Self { file, program, homes, journal, memory: Mutex::default() }
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    pub fn all(&self) -> Result<Vec<Shown>> {
        let memory = self.memory();
        let shown = |server| shown(server, &memory);
        Ok(self.read()?.servers.into_iter().map(shown).collect())
    }

    /// Asks again for the servers that are on. Until the answer, each one keeps its state.
    pub fn check_all(self: &Arc<Self>) -> Result<()> {
        let mut memory = self.memory();
        let mut servers = self.read()?.servers;
        servers.retain(|server| server.on);
        if servers.is_empty() {
            return Ok(());
        }
        for server in &servers {
            let live = memory.live.get(&server.id);
            let is_busy = live.is_some_and(|live| live.work.is_some());
            let is_known = live.is_some_and(|live| live.state != State::Off);
            if !is_busy {
                self.start(&mut memory, server, Work::Check, is_known);
            }
        }
        self.tell();
        Ok(())
    }

    /// Returns the ID of the new server.
    pub fn add(self: &Arc<Self>, draft: Draft) -> Result<String> {
        let mut reach = Reach::typed(draft.address.trim())?;
        *reach.secrets_mut() = secrets_of(&draft.secrets)?;
        let name = draft.name.trim();
        if !is_name(name) {
            return refused("The name needs letters, digits, - or _, and begins with a letter.");
        }
        if is_reserved(name) {
            return refused(format!("Scripts already have a function with the name {name}. Choose another name."));
        }
        let mut memory = self.memory();
        let mut file = self.read()?;
        if is_taken(&file.servers, name) {
            return refused(format!("The list already has a server with the name {name}."));
        }
        let server = Server::new(name, draft.note.trim(), reach, None);
        file.servers.push(server.clone());
        self.write(&file)?;
        self.start(&mut memory, &server, Work::Check, false);
        self.tell();
        Ok(server.id)
    }

    /// The servers in the settings of the agents.
    pub fn found(&self) -> Result<Vec<Offer>> {
        let known = self.read()?.servers;
        let mut offers: Vec<(Own, Offer)> = Vec::new();
        for own in self.homes.of_user() {
            if let Some((_, offer)) = offers.iter_mut().find(|(first, _)| first.reach.is_same(&own.reach)) {
                if !offer.agents.contains(&own.agent) {
                    offer.agents.push(own.agent);
                }
                continue;
            }
            let offer = Offer {
                key: own.key(),
                name: name_from(&own.name),
                address: own.reach.address(),
                agents: vec![own.agent],
                is_there: known.iter().any(|server| server.reach.is_same(&own.reach)),
            };
            offers.push((own, offer));
        }
        Ok(offers.into_iter().map(|(_, offer)| offer).collect())
    }

    /// Copies servers from the settings of the agents, without their logins. Returns the IDs of the new servers.
    pub fn import(self: &Arc<Self>, keys: &[String]) -> Result<Vec<String>> {
        let owns = self.homes.of_user();
        let mut memory = self.memory();
        let mut file = self.read()?;
        let mut added = Vec::new();
        for key in keys {
            let Some(own) = owns.iter().find(|own| own.key() == *key) else {
                return refused("The settings of the agents changed. Look at the list again.");
            };
            if file.servers.iter().any(|server| server.reach.is_same(&own.reach)) {
                continue;
            }
            let name = free_name(&file.servers, name_from(&own.name));
            let server = Server::new(&name, "", own.reach.clone(), own.timeout);
            file.servers.push(server.clone());
            added.push(server);
        }
        self.write(&file)?;
        for server in &added {
            self.start(&mut memory, server, Work::Check, false);
        }
        self.tell();
        Ok(added.into_iter().map(|server| server.id).collect())
    }

    pub fn change(self: &Arc<Self>, id: &str, change: Change) -> Result<()> {
        let mut memory = self.memory();
        let mut file = self.read()?;
        let server = file.server(id)?;
        let connects = change.on == Some(true) || change.secrets.is_some();
        server.on = change.on.unwrap_or(server.on);
        if let Some(note) = change.note {
            note.trim().clone_into(&mut server.note);
        }
        if let Some(secrets) = change.secrets {
            *server.reach.secrets_mut() = secrets_of(&secrets)?;
        }
        if let Some(Switch { name, on }) = change.tool {
            server.tools_off.retain(|off| *off != name);
            if !on {
                server.tools_off.push(name);
            }
        }
        let server = server.clone();
        self.write(&file)?;
        if !server.on {
            self.stop(&mut memory, id, State::Off);
        } else if connects {
            self.start(&mut memory, &server, Work::Check, false);
        }
        self.tell();
        Ok(())
    }

    pub fn retry(self: &Arc<Self>, id: &str) -> Result<()> {
        self.ask(id, Work::Check)
    }

    pub fn login(self: &Arc<Self>, id: &str) -> Result<()> {
        self.ask(id, Work::Login)
    }

    pub fn logout(self: &Arc<Self>, id: &str) -> Result<()> {
        self.ask(id, Work::Logout)
    }

    fn ask(self: &Arc<Self>, id: &str, work: Work) -> Result<()> {
        let mut memory = self.memory();
        let mut file = self.read()?;
        self.start(&mut memory, file.server(id)?, work, false);
        self.tell();
        Ok(())
    }

    /// Stops the login that waits for the user.
    pub fn cancel(&self, id: &str) -> Result<()> {
        let mut memory = self.memory();
        if memory.live.get(id).is_some_and(|live| live.state == State::Waiting) {
            self.stop(&mut memory, id, State::Login);
            self.tell();
        }
        Ok(())
    }

    /// Scripts lose the server at once. Its login goes later, because the user can take this back.
    pub fn remove(self: &Arc<Self>, id: &str) -> Result<()> {
        let mut memory = self.memory();
        let mut file = self.read()?;
        let Some(place) = file.servers.iter().position(|server| server.id == id) else {
            return refused(GONE);
        };
        let server = file.servers.remove(place);
        file.removed.push(server.id.clone());
        self.write(&file)?;
        memory.live.remove(id);
        memory.removed.push((place, server));
        self.tell();
        let (servers, id) = (self.clone(), id.to_owned());
        tokio::spawn(async move {
            sleep(UNDO_LIMIT).await;
            servers.forget(&id).await;
        });
        Ok(())
    }

    /// Takes a removal back.
    pub fn restore(self: &Arc<Self>, id: &str) -> Result<()> {
        let mut memory = self.memory();
        let mut file = self.read()?;
        let Some(at) = memory.removed.iter().position(|(_, server)| server.id == id) else {
            return refused("It is too late to put the server back. Add it again.");
        };
        let (place, mut server) = memory.removed[at].clone();
        // Another server can have the name now.
        server.name = free_name(&file.servers, server.name);
        file.servers.insert(place.min(file.servers.len()), server.clone());
        file.removed.retain(|removed| removed != id);
        self.write(&file)?;
        memory.removed.remove(at);
        if server.on {
            self.start(&mut memory, &server, Work::Check, false);
        }
        self.tell();
        Ok(())
    }

    /// Deletes the logins of removed servers that a former host left.
    pub async fn clean(&self) {
        let removed = self.read().map(|file| file.removed).unwrap_or_default();
        for id in removed {
            self.forget(&id).await;
        }
    }

    async fn forget(&self, id: &str) {
        let is_removed = {
            let mut memory = self.memory();
            // From now on it is too late to take it back.
            memory.removed.retain(|(_, server)| server.id != id);
            self.read().is_ok_and(|file| file.removed.iter().any(|removed| removed == id))
        };
        if !is_removed {
            return;
        }
        // Without an answer, the next host tries again.
        if let Err(error) = self.program.logout(id).await {
            eprintln!("Cannot delete the login of a removed MCP server: {error:#}");
            return;
        }
        let _memory = self.memory();
        let written = self.read().and_then(|mut file| {
            file.removed.retain(|removed| removed != id);
            self.write(&file)
        });
        if let Err(error) = written {
            eprintln!("Cannot forget a removed MCP server: {error:#}");
        }
    }

    /// The servers of the list that this agent also has in its own settings for a project in `folder`. An agent keeps
    /// its own copy of a server that does not work here.
    pub fn copies(&self, agent: &str, folder: &Path) -> Vec<Own> {
        let listed: Vec<_> = {
            let memory = self.memory();
            let fails = |id: &str| {
                let state = memory.live.get(id).map(|live| live.state);
                matches!(state, Some(State::Failed | State::Login | State::Waiting))
            };
            let Ok(file) = self.read() else { return Vec::new() };
            file.servers.into_iter().filter(|server| server.on && !fails(&server.id)).collect()
        };
        if listed.is_empty() {
            return Vec::new();
        }
        let mut owns = self.homes.of_agent(agent, folder);
        owns.retain(|own| listed.iter().any(|server| server.reach.is_same(&own.reach)));
        owns
    }

    /// Replaces what still runs for this server. A quiet question does not change the state before its answer.
    fn start(self: &Arc<Self>, memory: &mut Memory, server: &Server, work: Work, is_quiet: bool) {
        memory.attempts += 1;
        let attempt = memory.attempts;
        let live = memory.live.entry(server.id.clone()).or_default();
        live.attempt = attempt;
        live.url = None;
        if !is_quiet {
            live.reason = None;
            live.state = match work {
                Work::Login => State::Waiting,
                _ if server.on => State::Connecting,
                _ => State::Off,
            };
        }
        // The former program ends before the next one starts.
        live.work = None;
        let (servers, server) = (self.clone(), server.clone());
        let run = async move {
            let outcome = servers.run(&server, work, attempt).await;
            servers.finish(&server, attempt, outcome);
        };
        live.work = Some(Running(tokio::spawn(run).abort_handle()));
    }

    /// Nothing means that there is nothing to tell.
    async fn run(&self, server: &Server, work: Work, attempt: u64) -> Option<Outcome> {
        let result = match work {
            Work::Check => self.program.check(&server.id).await,
            Work::Login => self.program.login(&server.id, |url| self.show_page(&server.id, attempt, url)).await,
            Work::Logout => match self.program.logout(&server.id).await {
                Ok(()) if !server.on => return None,
                Ok(()) => self.program.check(&server.id).await,
                Err(error) => Err(error),
            },
        };
        Some(result.unwrap_or_else(|error| Outcome::Failed { reason: format!("{error:#}") }))
    }

    fn show_page(&self, id: &str, attempt: u64, url: String) {
        let mut memory = self.memory();
        if let Some(live) = memory.live.get_mut(id).filter(|live| live.attempt == attempt) {
            live.url = Some(url);
            self.tell();
        }
    }

    fn finish(&self, server: &Server, attempt: u64, outcome: Option<Outcome>) {
        let mut memory = self.memory();
        let Some(live) = memory.live.get_mut(&server.id).filter(|live| live.attempt == attempt) else { return };
        live.work = None;
        live.url = None;
        let hide = |reason: String| server.reach.without_secrets(reason);
        match outcome {
            None => (live.login, live.account) = (false, None),
            Some(Outcome::Ready { tools, login, account }) => {
                (live.state, live.reason) = (State::Ready, None);
                (live.tools, live.login, live.account) = (tools, login, account);
            }
            Some(Outcome::Login { reason }) => {
                (live.state, live.reason) = (State::Login, reason.map(hide));
                (live.login, live.account) = (false, None);
            }
            Some(Outcome::Failed { reason }) => (live.state, live.reason) = (State::Failed, Some(hide(reason))),
        }
        if !server.on {
            live.state = State::Off;
        }
        self.tell();
    }

    fn stop(&self, memory: &mut Memory, id: &str, state: State) {
        if let Some(live) = memory.live.get_mut(id) {
            // The number of no attempt.
            live.attempt = 0;
            (live.state, live.reason, live.url, live.work) = (state, None, None, None);
        }
    }

    fn memory(&self) -> MutexGuard<'_, Memory> {
        self.memory.lock().expect("no code panics while it holds the list")
    }

    fn read(&self) -> Result<File> {
        let context = || format!("read {}", self.file.display());
        match fs::read_to_string(&self.file) {
            // The text of the error can have a secret of the file.
            Ok(text) => serde_json::from_str(&text).ok().context("it is not a list of servers").with_context(context),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Ok(File { version: 1, servers: Vec::new(), removed: Vec::new() })
            }
            Err(error) => Err(error).with_context(context),
        }
    }

    /// Only the user can read the file, also while it is new.
    fn write(&self, file: &File) -> Result<()> {
        let context = || format!("write {}", self.file.display());
        let folder = self.file.parent().context("the list has no folder")?;
        platform::create_private_folder(folder).with_context(context)?;
        let new = self.file.with_extension("new");
        // One that a crash left could be open to others.
        let _ = fs::remove_file(&new);
        let mut target = platform::create_private_file(&new).with_context(context)?;
        target.write_all(serde_json::to_string_pretty(file)?.as_bytes()).with_context(context)?;
        fs::rename(&new, &self.file).with_context(context)
    }

    /// The windows ask for the list then. The note says nothing about it, because it goes into the journal.
    fn tell(&self) {
        let params = json!({ "topic": "mcp", "ids": [] });
        let message = json!({ "jsonrpc": "2.0", "method": WORK_CHANGED, "params": params });
        if let Err(error) = self.journal.append(&Entry { message: Some(message), ..Entry::new("", Direction::Host) }) {
            println!("The windows do not hear of a change of the MCP servers: {error:#}");
        }
    }
}

const GONE: &str = "The server is not in the list any more.";

impl File {
    fn server(&mut self, id: &str) -> Result<&mut Server> {
        let found = self.servers.iter_mut().find(|server| server.id == id);
        found.ok_or_else(|| Refused(GONE.to_owned()).into())
    }
}

impl Server {
    fn new(name: &str, note: &str, reach: Reach, timeout: Option<u64>) -> Self {
        Self {
            id: Uuid::now_v7().to_string(),
            name: name.to_owned(),
            note: note.to_owned(),
            on: true,
            reach,
            timeout,
            tools_off: Vec::new(),
        }
    }
}

impl Reach {
    /// What the user typed: an address or a command.
    fn typed(text: &str) -> Result<Self> {
        if is_web(text) {
            return Ok(Self::Web { url: text.to_owned(), headers: Secrets::new(), oauth: None });
        }
        let Some(words) = shlex::split(text) else { return refused("A quote in the command has no end.") };
        let mut words = words.into_iter();
        let Some(command) = words.next() else { return refused("Enter the address or the command of the server.") };
        Ok(Self::Command { command, args: words.collect(), env: Secrets::new(), cwd: None })
    }

    fn address(&self) -> String {
        match self {
            Self::Web { url, .. } => url.clone(),
            Self::Command { command, args, .. } => {
                let words: Vec<_> = [command].into_iter().chain(args).map(String::as_str).collect();
                shlex::try_join(words.iter().copied()).unwrap_or_else(|_| words.join(" "))
            }
        }
    }

    fn secrets(&self) -> &Secrets {
        match self {
            Self::Web { headers, .. } => headers,
            Self::Command { env, .. } => env,
        }
    }

    fn secrets_mut(&mut self) -> &mut Secrets {
        match self {
            Self::Web { headers, .. } => headers,
            Self::Command { env, .. } => env,
        }
    }

    /// One command with two values for a variable makes two servers, such as for two databases.
    fn is_same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Web { url, .. }, Self::Web { url: other, .. }) => {
                url.trim_end_matches('/') == other.trim_end_matches('/')
            }
            (
                Self::Command { command, args, env, .. },
                Self::Command { command: other, args: other_args, env: other_env, .. },
            ) => {
                let agrees = |(name, value)| other_env.get(name).is_none_or(|other| other == value);
                command == other && args == other_args && env.iter().all(agrees)
            }
            _ => false,
        }
    }

    /// A server can repeat a secret in its error.
    fn without_secrets(&self, mut text: String) -> String {
        // Short values, such as `true`, would take words out of the text and are no secrets.
        const SHORTEST: usize = 6;
        let mut secrets: Vec<_> = self.secrets().values().map(String::as_str).collect();
        // The second part of `Bearer <token>`.
        secrets.extend(self.secrets().values().filter_map(|value| value.split_once(' ')).map(|(_, token)| token));
        if let Self::Web { oauth: Some(oauth), .. } = self {
            secrets.extend(oauth["clientSecret"].as_str());
        }
        secrets.retain(|secret| secret.len() >= SHORTEST);
        secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
        for secret in secrets {
            text = text.replace(secret, "…");
        }
        text
    }
}

fn shown(server: Server, memory: &Memory) -> Shown {
    let nothing = Live { state: if server.on { State::Connecting } else { State::Off }, ..Live::default() };
    let live = memory.live.get(&server.id).unwrap_or(&nothing);
    let is_on = |tool: &Tool| !server.tools_off.contains(&tool.name);
    let lines: Vec<_> = server.reach.secrets().iter().map(|(name, value)| format!("{name}={value}")).collect();
    Shown {
        address: server.reach.address(),
        is_web: matches!(server.reach, Reach::Web { .. }),
        secrets: lines.join("\n"),
        state: live.state,
        reason: live.reason.clone(),
        url: live.url.clone(),
        login: live.login,
        account: live.account.clone(),
        tools: live.tools.iter().map(|tool| ShownTool { on: is_on(tool), tool: tool.clone() }).collect(),
        id: server.id,
        name: server.name,
        note: server.note,
        on: server.on,
    }
}

fn is_web(address: &str) -> bool {
    address.starts_with("https://") || address.starts_with("http://")
}

fn secrets_of(text: &str) -> Result<Secrets> {
    let mut secrets = Secrets::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let is_word = |name: &str| name.chars().all(|letter| letter.is_ascii_alphanumeric() || "-_".contains(letter));
        let pair = line.split_once('=').map(|(name, value)| (name.trim(), value.trim()));
        // The line can be a secret, so the message does not repeat it.
        let Some((name, value)) = pair.filter(|(name, _)| !name.is_empty() && is_word(name)) else {
            return refused("Write each secret as NAME=value.");
        };
        secrets.insert(name.to_owned(), value.to_owned());
    }
    Ok(secrets)
}

fn is_name(name: &str) -> bool {
    name.starts_with(|first: char| first.is_ascii_alphabetic())
        && name.chars().all(|letter| letter.is_ascii_alphanumeric() || "-_".contains(letter))
}

fn is_reserved(name: &str) -> bool {
    RESERVED_NAMES.iter().any(|reserved| reserved.eq_ignore_ascii_case(name))
}

/// A script writes `_` for `-`, so two names that differ only there are one.
fn is_taken(servers: &[Server], name: &str) -> bool {
    servers.iter().any(|server| server.name.replace('-', "_") == name.replace('-', "_"))
}

fn free_name(servers: &[Server], name: String) -> String {
    let others = (2..).map(|number| format!("{name}-{number}"));
    let mut names = [name.clone()].into_iter().chain(others);
    names.find(|name| !is_taken(servers, name)).expect("the numbers do not end")
}

/// An agent can allow more letters in a name, and names that scripts cannot use.
fn name_from(name: &str) -> String {
    let word = |letter: char| if letter.is_ascii_alphanumeric() || letter == '_' { letter } else { '-' };
    let name: String = name.chars().map(word).collect();
    let name = name.trim_matches('-');
    if is_name(name) && !is_reserved(name) {
        name.to_owned()
    } else {
        format!("server-{name}").trim_end_matches('-').to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(text: &str, env: &str) -> Reach {
        let mut reach = Reach::typed(text).unwrap();
        *reach.secrets_mut() = secrets_of(env).unwrap();
        reach
    }

    #[test]
    fn a_typed_command_keeps_its_quotes() {
        let typed = r#"npx -y server "two words""#;
        let Reach::Command { command, args, .. } = Reach::typed(typed).unwrap() else { panic!("it is a command") };
        assert_eq!((command.as_str(), args), ("npx", ["-y", "server", "two words"].map(str::to_owned).to_vec()));
        let shown = Reach::typed(typed).unwrap().address();
        assert_eq!(Reach::typed(&shown).unwrap(), Reach::typed(typed).unwrap());
        assert!(Reach::typed("npx 'open").is_err());
        assert!(Reach::typed("").is_err());
    }

    #[test]
    fn a_secret_can_have_an_equals_sign_and_a_wrong_line_is_not_repeated() {
        assert_eq!(secrets_of("A=b=c\n\n X-Key = d ").unwrap(), [("A", "b=c"), ("X-Key", "d")].map(own).into());
        // The settings of an agent can have an empty variable.
        assert_eq!(secrets_of("EMPTY=").unwrap(), [own(("EMPTY", ""))].into());
        let error = secrets_of("hunter2hunter2").unwrap_err();
        assert!(!error.to_string().contains("hunter2"));
    }

    fn own((name, value): (&str, &str)) -> (String, String) {
        (name.to_owned(), value.to_owned())
    }

    #[test]
    fn an_error_loses_the_secrets_but_not_its_words() {
        let mut reach = Reach::typed("https://example.com/mcp").unwrap();
        *reach.secrets_mut() = secrets_of("Authorization=Bearer abcdef123\nX-Debug=true").unwrap();
        let hidden = reach.without_secrets("It is true: abcdef123 is wrong in 'Bearer abcdef123'".to_owned());
        assert_eq!(hidden, "It is true: … is wrong in '…'");
    }

    #[test]
    fn the_same_command_for_another_database_is_another_server() {
        let first = command("npx postgres-mcp", "DATABASE_URL=one");
        assert!(first.is_same(&command("npx postgres-mcp", "")));
        assert!(!first.is_same(&command("npx postgres-mcp", "DATABASE_URL=two")));
        assert!(!first.is_same(&command("npx postgres-mcp --other", "")));
    }

    #[test]
    fn names_of_agents_become_names_for_scripts() {
        assert_eq!(name_from("My Docs (new)"), "My-Docs--new");
        assert_eq!(name_from("7zip"), "server-7zip");
        assert_eq!(name_from("…"), "server");
        assert_eq!(name_from("Bash"), "server-Bash");
        let servers = [Server::new("a-b", "", command("x", ""), None)];
        assert_eq!(free_name(&servers, "a_b".to_owned()), "a_b-2");
    }

    #[test]
    fn the_file_has_the_form_that_the_program_reads() {
        let entry = json!({
            "id": "1", "name": "db", "note": "", "on": true, "command": "npx", "args": ["-y"],
            "env": { "A": "b" }, "cwd": "/work", "timeout": 5000, "tools_off": ["drop"],
        });
        let server: Server = serde_json::from_value(entry.clone()).unwrap();
        assert_eq!(serde_json::to_value(server).unwrap(), entry);
    }
}
