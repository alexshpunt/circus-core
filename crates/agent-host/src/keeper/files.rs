//! The files of one session in the state folder of the user.

use std::{
    ffi::OsStr,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{agents::Program, list::Chat, platform, process::Environment};

const START: &str = "start";
const MAIL: &str = "mail";
const OWNER: &str = "owner";
/// An empty file: no agent started this chat, one only claimed it later.
const CLAIMED: &str = "claimed";
/// The chat of an owner on another computer, as JSON.
const OWNER_CHAT: &str = "owner-chat";
/// The names of the machines where the agent started or claimed helpers, one on each line.
const MACHINES: &str = "machines";
/// The files that stay without a keeper.
const KEPT: [&str; 6] = [START, MAIL, OWNER, CLAIMED, OWNER_CHAT, MACHINES];

#[derive(Clone, Debug)]
pub struct SessionFiles {
    folder: PathBuf,
    session: String,
}

/// Everything that a keeper needs to start the agent, also when no host runs.
#[derive(Debug, Serialize, Deserialize)]
pub struct Start {
    pub program: Program,
    /// The command of Circus Core.
    pub core: String,
    /// The keeper itself has the environment of Circus Core, which can be days old.
    pub environment: Environment,
    /// The label of the terminal. The session can get another name later.
    pub label: String,
    /// The terminal of the keeper. Empty until the keeper runs.
    pub terminal: Option<String>,
    /// The next keeper of the session shows it at once.
    #[serde(default)]
    pub title: Option<String>,
}

impl SessionFiles {
    pub fn new(folder: &Path, session: &str) -> Self {
        Self { folder: folder.to_owned(), session: session.to_owned() }
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    pub fn socket(&self) -> PathBuf {
        self.with_ending("sock")
    }

    pub fn transcript(&self) -> PathBuf {
        self.folder.join(&self.session)
    }

    pub fn start(&self) -> Result<Start> {
        let path = self.with_ending(START);
        let text = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        serde_json::from_slice(&text).with_context(|| format!("understand {}", path.display()))
    }

    pub fn write_start(&self, start: &Start) -> Result<()> {
        let text = serde_json::to_vec(start).expect("the start has only text keys");
        self.replace(START, &text).context("write the start file")
    }

    pub fn mail(&self) -> io::Result<String> {
        match fs::read_to_string(self.with_ending(MAIL)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            read => read,
        }
    }

    pub fn write_mail(&self, text: &str) -> io::Result<()> {
        if text.is_empty() {
            return remove(&self.with_ending(MAIL));
        }
        self.replace(MAIL, text.as_bytes())
    }

    /// The terminal of the agent that started this session as its helper. Empty if the helper has no such agent.
    pub fn owner(&self) -> Option<String> {
        fs::read_to_string(self.with_ending(OWNER)).ok()
    }

    pub fn write_owner(&self, terminal: &str) -> io::Result<()> {
        self.replace(OWNER, terminal.as_bytes())
    }

    pub fn owner_chat(&self) -> Option<Chat> {
        serde_json::from_slice(&fs::read(self.with_ending(OWNER_CHAT)).ok()?).ok()
    }

    /// Nothing for an owner on this computer.
    pub fn write_owner_chat(&self, chat: Option<&Chat>) -> Result<()> {
        match chat {
            Some(chat) => self.replace(OWNER_CHAT, &serde_json::to_vec(chat)?)?,
            None => remove(&self.with_ending(OWNER_CHAT))?,
        }
        Ok(())
    }

    pub fn machines(&self) -> Vec<String> {
        let text = fs::read_to_string(self.with_ending(MACHINES)).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }

    pub fn write_machines(&self, machines: &[String]) -> io::Result<()> {
        self.replace(MACHINES, machines.join("\n").as_bytes())
    }

    pub fn is_claimed(&self) -> bool {
        self.with_ending(CLAIMED).exists()
    }

    pub fn mark_claimed(&self) -> io::Result<()> {
        self.replace(CLAIMED, b"")
    }

    /// The files that stay without a keeper get the name of the other session.
    pub fn rename(&mut self, session: &str) -> io::Result<()> {
        let new = Self::new(&self.folder, session);
        for ending in KEPT {
            match fs::rename(self.with_ending(ending), new.with_ending(ending)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        *self = new;
        Ok(())
    }

    /// The session has no agent any more.
    pub fn remove(&self) -> io::Result<()> {
        KEPT.iter().try_for_each(|ending| remove(&self.with_ending(ending)))
    }

    /// A killed keeper leaves what the agent said.
    pub fn remove_transcript(&self) -> io::Result<()> {
        remove(&self.transcript())
    }

    fn with_ending(&self, ending: &str) -> PathBuf {
        self.folder.join(format!("{}.{ending}", self.session))
    }

    /// A reader finds the old content or the new one, never a part.
    fn replace(&self, ending: &str, content: &[u8]) -> io::Result<()> {
        let new = self.with_ending(&format!("{ending}.new"));
        let mut file = platform::create_private_file(&new)?;
        file.write_all(content)?;
        fs::rename(&new, self.with_ending(ending))
    }
}

/// The sessions with messages that no host took yet.
pub fn sessions_with_mail(folder: &Path) -> io::Result<Vec<String>> {
    sessions_with(folder, MAIL)
}

/// The sessions that have a terminal, or had one until the machine or the core ended.
pub fn started(folder: &Path) -> io::Result<Vec<String>> {
    sessions_with(folder, START)
}

/// The sessions that agents started for their own work.
pub fn helpers(folder: &Path) -> io::Result<Vec<String>> {
    sessions_with(folder, OWNER)
}

/// The session of the agent in this terminal. The files of a session that ended stay, and the core can give an old
/// address to another program, so the newest one counts.
pub fn session_in(folder: &Path, terminal: &str) -> Option<(String, Start)> {
    let sessions = sessions_with(folder, START).ok()?.into_iter();
    let found = sessions.filter_map(|session| {
        let files = SessionFiles::new(folder, &session);
        let start = files.start().ok().filter(|start| start.terminal.as_deref() == Some(terminal))?;
        let changed = fs::metadata(files.with_ending(START)).and_then(|file| file.modified()).ok()?;
        Some((changed, session, start))
    });
    let (_, session, start) = found.max_by_key(|(changed, ..)| *changed)?;
    Some((session, start))
}

fn sessions_with(folder: &Path, ending: &str) -> io::Result<Vec<String>> {
    let mut sessions = Vec::new();
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        if path.extension() == Some(OsStr::new(ending))
            && let Some(session) = path.file_stem().and_then(OsStr::to_str)
        {
            sessions.push(session.to_owned());
        }
    }
    Ok(sessions)
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}
