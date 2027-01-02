//! The terminals that Circus Core has for the chats: the commands of the agents, and the [shells](super::shells) of the
//! user. A label of each terminal tells what it is for.

use std::{collections::HashMap, sync::Arc};

use jiff::Timestamp;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::convert::meta::BACKGROUND;

/// What a label tells about a terminal.
pub trait About: Clone + PartialEq + DeserializeOwned {
    const LABEL: &str;

    /// The address of an old terminal can go to another one, but this ID cannot.
    fn id(&self) -> &str;

    /// Whether the chats show it, so that each change of it is news.
    fn is_shown(&self) -> bool;
}

/// The known terminals of one kind by their address. It follows the events of the core.
#[derive(Clone, Debug)]
pub struct Terminals<A>(Arc<watch::Sender<HashMap<String, Terminal<A>>>>);

#[derive(Clone, Debug, PartialEq)]
pub struct Terminal<A> {
    pub address: String,
    pub(super) about: A,
    /// The command line of the program that runs in it now.
    program: Option<String>,
    /// The folder of this program, or the last one that the core could read.
    pub(super) folder: Option<String>,
    pub(super) end: Option<End>,
}

/// The terminal of one command of an agent.
pub type CommandTerminal = Terminal<Command>;

/// What the terminal tools of Pi say about their terminal.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Command {
    #[serde(rename = "session")]
    id: String,
    /// The session of the agent.
    agent: String,
    command: String,
    name: Option<String>,
    background: bool,
    started: String,
    tool_call_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct End {
    /// Nothing if a signal ended the program.
    pub exit_code: Value,
    pub time: Option<Timestamp>,
    /// Somebody ended it with a command of the core.
    pub was_killed: bool,
}

impl About for Command {
    const LABEL: &str = "pi.shell";

    fn id(&self) -> &str {
        &self.id
    }

    fn is_shown(&self) -> bool {
        self.background
    }
}

impl<A> Default for Terminals<A> {
    fn default() -> Self {
        Self(Arc::default())
    }
}

impl<A: About> Terminals<A> {
    /// Tells about each change of a terminal that the chats show.
    pub fn follow(&self) -> watch::Receiver<HashMap<String, Terminal<A>>> {
        self.0.subscribe()
    }

    pub fn find(&self, id: &str) -> Option<Terminal<A>> {
        self.0.borrow().values().find(|terminal| terminal.about.id() == id).cloned()
    }

    /// Everything that the core knows now.
    pub(super) fn replace(&self, terminals: &[Value]) {
        let known = terminals.iter().filter_map(Terminal::read).map(|found| (found.address.clone(), found));
        self.0.send_replace(known.collect());
    }

    pub(super) fn apply(&self, event: &Value) {
        let Some(address) = event["terminal"].as_str() else {
            return;
        };
        self.0.send_if_modified(|known| {
            let before = known.remove(address);
            let after = change(before.clone(), &event["type"], &event["data"]);
            let is_news =
                before != after && [&before, &after].into_iter().flatten().any(|found| found.about.is_shown());
            known.extend(after.map(|after| (address.to_owned(), after)));
            is_news
        });
    }
}

/// The terminal after the event. Nothing if it is gone or is not of this kind.
fn change<A: About>(before: Option<Terminal<A>>, kind: &Value, data: &Value) -> Option<Terminal<A>> {
    match kind.as_str()? {
        "created" | "restarted" => return Terminal::read(data),
        "labels" if before.is_none() => return Terminal::read(&data["record"]),
        "removed" => return None,
        _ => {}
    }
    let mut terminal = before?;
    match kind.as_str()? {
        "labels" => terminal.about = read(&data["labels"])?,
        "foreground" => {
            terminal.program = command_line(data);
            terminal.folder = folder(data).or(terminal.folder);
        }
        "finished" => {
            terminal.program = None;
            terminal.end = Some(End::read(data));
        }
        _ => {}
    }
    Some(terminal)
}

/// The commands that the agent of the session runs in the background or ran there, the oldest first.
pub fn background_of(known: &HashMap<String, CommandTerminal>, session: &str) -> Vec<CommandTerminal> {
    let own = known.values().filter(|terminal| terminal.about.background && terminal.about.agent == session);
    let mut own: Vec<_> = own.cloned().collect();
    own.sort_by(|a, b| (&a.about.started, &a.about.id).cmp(&(&b.about.started, &b.about.id)));
    own
}

impl<A: About> Terminal<A> {
    fn read(terminal: &Value) -> Option<Self> {
        Some(Self {
            address: terminal["address"].as_str()?.to_owned(),
            about: read(&terminal["labels"])?,
            program: command_line(&terminal["foreground"]),
            folder: folder(&terminal["foreground"]).or_else(|| folder(terminal)),
            end: (terminal["state"] == "finished").then(|| End::read(terminal)),
        })
    }

    pub fn is_running(&self) -> bool {
        self.end.is_none()
    }
}

impl CommandTerminal {
    pub fn id(&self) -> &str {
        &self.about.id
    }

    /// Whether the agent of the session runs it in the background now.
    pub fn runs_for(&self, session: &str) -> bool {
        self.is_running() && self.about.background && self.about.agent == session
    }

    /// Everything about the terminal except its output, as an ACP update.
    pub fn update(&self) -> Value {
        let (machine, _) = self.address.split_once('/').unzip();
        let mut update = json!({
            "sessionUpdate": "terminal_update",
            "terminalId": self.about.id,
            "command": self.about.command,
            "capabilities": self.is_running().then(|| json!({ "cancel": {} })),
            "_meta": { BACKGROUND: {
                "name": self.about.name,
                "machine": machine,
                "program": self.program,
                "folder": self.folder,
                "toolCallId": self.about.tool_call_id,
                "startedAt": self.about.started,
                "endedAt": self.end.as_ref().and_then(|end| end.time),
            } },
        });
        if let Some(end) = &self.end {
            update["exitStatus"] = json!({ "exitCode": end.exit_code });
        }
        update
    }
}

/// A newer program can write its label in another way. Its terminals are not in the list then.
fn read<A: About>(labels: &Value) -> Option<A> {
    serde_json::from_str(labels[A::LABEL].as_str()?).ok()
}

impl End {
    fn read(terminal: &Value) -> Self {
        let time = terminal["finished_ms"].as_i64().and_then(|time| Timestamp::from_millisecond(time).ok());
        Self { exit_code: terminal["exit_code"].clone(), time, was_killed: terminal["reason"] == "killed" }
    }
}

/// Of a program, or of a terminal without one.
fn folder(of: &Value) -> Option<String> {
    ["last_cwd", "cwd"].into_iter().find_map(|name| of[name].as_str()).map(str::to_owned)
}

fn command_line(foreground: &Value) -> Option<String> {
    let words: Vec<_> = foreground["argv"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if words.is_empty() { foreground["name"].as_str().map(str::to_owned) } else { Some(words.join(" ")) }
}
