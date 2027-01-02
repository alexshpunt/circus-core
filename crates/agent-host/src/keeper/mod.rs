//! A process that outlives the host. The keeper is a small program between the host and an agent: it holds the pipes
//! of the agent and remembers what they carried, so that the next host continues where the last one ended.
//!
//! Both sides send lines. The first character says what the rest of the line is: a line of the agent, or a control
//! message of the keeper as JSON.

mod attach;
mod browser;
mod client;
mod core;
mod door;
mod family;
mod files;
mod incoming;
mod lives;
mod mail;
mod recovery;
mod relations;
mod reports;
mod serve;
mod shells;
mod terminals;
mod transcript;
mod watch;

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader, Lines};

use crate::platform::{self, Connection, Reader, Writer};

pub use attach::{Size, View};
pub use client::{Chat, Helper, Keepers, KeptProcess, Opened, Past};
pub use door::{Door, Knock};
pub use family::Member;
pub use lives::Life;
pub use mail::Letter;
pub use serve::serve;
pub use shells::{ListedShell, ShellNotice};
pub use terminals::{Command, CommandTerminal, Terminals, background_of};

/// The newest program that has the `keep` command. The path stays when a build goes away. Circus Core is this program
/// too, under this name.
const PROGRAM: &str = if cfg!(windows) { "circus-host.exe" } else { "circus-host" };

const CONTROL: char = '=';

/// The interface knows the end of an agent by its first word.
const STOPPED: &str = "Exited: Circus Core stopped the terminal";
const LOST: &str = "Lost the connection to the keeper";

type SocketLines = Lines<BufReader<Reader>>;

/// One line of the agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub pipe: Pipe,
    pub line: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pipe {
    Input,
    Output,
    Error,
}

impl Pipe {
    fn mark(self) -> char {
        match self {
            Self::Input => '>',
            Self::Output => '<',
            Self::Error => '!',
        }
    }

    fn of_mark(mark: char) -> Option<Self> {
        [Self::Input, Self::Output, Self::Error].into_iter().find(|pipe| pipe.mark() == mark)
    }
}

/// What the user did in the terminal of the session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Typed {
    /// The keeper has it until the host says that the agent got it.
    Message(Letter),
    Interrupt,
}

/// What the host tells the keeper besides the lines for the agent.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Order {
    /// The host needs the first `lines` output lines of this connection never again. `state` stands for them.
    Checkpoint { lines: usize, state: Value },
    /// The agent named its session. From now on, a host finds the keeper by this name.
    Rename { session: String },
    /// The agent got the message with this ID.
    Taken { id: String },
    /// The user wrote to the agent in a window. The message follows.
    UserWrites,
    /// Ends the agent.
    Close,
}

/// What the keeper tells the host besides the lines of the agent.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Report {
    /// The first line of a connection to a running agent. The remembered lines follow.
    Attached { state: Option<Value> },
    /// Every line after this one is new.
    Live,
    /// The user typed something in the terminal.
    Typed { typed: Typed },
    /// The agent is gone. Nothing follows.
    Exited { note: String },
}

enum Frame<T> {
    Record(Record),
    Control(T),
}

impl<T: for<'a> Deserialize<'a>> Frame<T> {
    /// Returns nothing for a line that a newer version sends.
    fn parse(line: &str) -> Option<Self> {
        let mark = line.chars().next()?;
        let rest = &line[mark.len_utf8()..];
        if mark == CONTROL {
            return serde_json::from_str(rest).ok().map(Self::Control);
        }
        Pipe::of_mark(mark).map(|pipe| Self::Record(Record { pipe, line: rest.to_owned() }))
    }
}

fn record_line(pipe: Pipe, line: &str) -> String {
    format!("{}{line}\n", pipe.mark())
}

fn control_line(message: &impl Serialize) -> String {
    let message = serde_json::to_string(message).expect("the messages have only text keys");
    format!("{CONTROL}{message}\n")
}

fn split(connection: Connection) -> (SocketLines, Writer) {
    let (reader, writer) = platform::split(connection);
    (BufReader::new(reader).lines(), writer)
}

/// The command that starts the keeper of the session, the first time and each time after.
fn keep_command(folder: &Path, session: &str) -> Vec<String> {
    let text = |path: &Path| path.to_string_lossy().into_owned();
    vec![text(&folder.join(PROGRAM)), "keep".to_owned(), text(folder), session.to_owned()]
}
