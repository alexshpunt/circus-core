//! The terminals that agents start for their commands, as Herdr Core knows them.

use std::{collections::HashMap, sync::Arc};

use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::convert::meta::BACKGROUND;

/// The terminal tools of Pi describe a terminal with this label.
const LABEL: &str = "pi.shell";

/// The known terminals by their address. It follows the events of the core.
#[derive(Clone, Debug, Default)]
pub struct Terminals(Arc<watch::Sender<HashMap<String, CommandTerminal>>>);

/// The terminal of one command. The address of an old terminal can go to another one, but its ID cannot.
#[derive(Clone, Debug, PartialEq)]
pub struct CommandTerminal {
    pub address: String,
    about: About,
    /// The command line of the program that runs in it now.
    program: Option<String>,
    end: Option<End>,
}

/// What the agent says about its terminal.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct About {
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
struct End {
    exit_code: Value,
    time: Option<Timestamp>,
}

impl Terminals {
    /// Tells about each change of a terminal in the background.
    pub fn follow(&self) -> watch::Receiver<HashMap<String, CommandTerminal>> {
        self.0.subscribe()
    }

    pub fn find(&self, id: &str) -> Option<CommandTerminal> {
        self.0.borrow().values().find(|terminal| terminal.about.id == id).cloned()
    }

    /// Everything that the core knows now.
    pub(super) fn replace(&self, terminals: &[Value]) {
        let known = terminals.iter().filter_map(CommandTerminal::read).map(|found| (found.address.clone(), found));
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
                before != after && [&before, &after].into_iter().flatten().any(|found| found.about.background);
            known.extend(after.map(|after| (address.to_owned(), after)));
            is_news
        });
    }
}

/// The terminal after the event. Nothing if it is gone or has no command of an agent.
fn change(before: Option<CommandTerminal>, kind: &Value, data: &Value) -> Option<CommandTerminal> {
    match kind.as_str()? {
        "created" | "restarted" => return CommandTerminal::read(data),
        "labels" if before.is_none() => return CommandTerminal::read(&data["record"]),
        "removed" => return None,
        _ => {}
    }
    let mut terminal = before?;
    match kind.as_str()? {
        "labels" => terminal.about = About::read(&data["labels"])?,
        "foreground" => terminal.program = command_line(data),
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

impl CommandTerminal {
    fn read(terminal: &Value) -> Option<Self> {
        Some(Self {
            address: terminal["address"].as_str()?.to_owned(),
            about: About::read(&terminal["labels"])?,
            program: command_line(&terminal["foreground"]),
            end: (terminal["state"] == "finished").then(|| End::read(terminal)),
        })
    }

    pub fn id(&self) -> &str {
        &self.about.id
    }

    pub fn is_running(&self) -> bool {
        self.end.is_none()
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

impl About {
    fn read(labels: &Value) -> Option<Self> {
        // A newer Pi can write the label in another way. Its terminals are not in the list then.
        serde_json::from_str(labels[LABEL].as_str()?).ok()
    }
}

impl End {
    fn read(terminal: &Value) -> Self {
        let time = terminal["finished_ms"].as_i64().and_then(|time| Timestamp::from_millisecond(time).ok());
        Self { exit_code: terminal["exit_code"].clone(), time }
    }
}

fn command_line(foreground: &Value) -> Option<String> {
    let words: Vec<_> = foreground["argv"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if words.is_empty() { foreground["name"].as_str().map(str::to_owned) } else { Some(words.join(" ")) }
}
