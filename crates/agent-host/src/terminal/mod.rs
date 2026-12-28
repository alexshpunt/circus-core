//! The session in the terminal of its keeper, for `hc` and for a person who attaches to it. Herdr Core learns from it
//! the title and the state of the agent.

mod answer;
mod input;
pub use input::CORE_WRITES;
mod text;

use std::{
    collections::HashMap,
    io::{self, Read, Write},
    mem::MaybeUninit,
    thread,
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use tokio::{sync::mpsc, time::Instant};

pub use self::input::{Input, Key};
use self::{
    answer::Answer,
    text::{Conversation, text_of},
};

const PASTE_MODE: &str = "\x1b[?2004h";
const NO_WRAP: &str = "\x1b[?7l";
const WRAP: &str = "\x1b[?7h";
const ERASE_LINE: &str = "\r\x1b[2K";
const PROMPT: &str = "> ";
/// How much of a stored conversation the terminal shows.
const HISTORY_LINES: usize = 2000;
const TITLE_LENGTH: usize = 80;
/// The input line shows the end of a long draft.
const DRAFT_LENGTH: usize = 60;

/// What the lines of an agent say about its session, in the terms of ACP.
#[derive(Debug, PartialEq)]
pub enum Sign {
    Update(Value),
    /// The agent waits for an answer of the user, but not longer than the limit.
    Asked {
        id: String,
        limit: Option<Duration>,
    },
    Answered {
        id: String,
    },
    /// The agent has a message that it did not start to work on, or not any more.
    Accepted(bool),
    /// The stored conversation, in updates.
    History(Vec<Value>),
}

/// What the core has to know.
#[derive(Debug)]
pub enum Report {
    /// The agent has another state or title. The core reads the sequence from the terminal.
    State {
        sequence: String,
        /// The last answer of an agent that stopped just now.
        answer: Option<String>,
    },
    /// The user wrote to the agent in a window.
    UserWrites,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Idle,
    Working,
    Blocked,
}

pub struct Screen {
    name: String,
    conversation: Conversation,
    answer: Answer,
    draft: String,
    title: Option<String>,
    works: bool,
    accepted: bool,
    /// A message waits for the host.
    delivers: bool,
    /// When each open question ends by itself.
    questions: HashMap<String, Option<Instant>>,
    reported: Option<(Status, Option<String>)>,
    reports: mpsc::UnboundedSender<Report>,
}

impl Screen {
    /// `name` is what the core calls the agent.
    pub fn open(name: &str, title: Option<String>, reports: mpsc::UnboundedSender<Report>) -> Self {
        let screen = Self {
            name: name.to_owned(),
            conversation: Conversation::default(),
            answer: Answer::default(),
            draft: String::new(),
            title,
            works: false,
            accepted: false,
            delivers: false,
            questions: HashMap::new(),
            reported: None,
            reports,
        };
        write(&format!("{PASTE_MODE}{}", screen.input_line()));
        screen
    }

    pub fn show(&mut self, sign: Sign) {
        match sign {
            Sign::Update(update) => {
                self.learn(&update);
                self.answer.read(&update);
                let lines = self.conversation.read(&update);
                self.print(&lines);
            }
            Sign::History(updates) => {
                let mut lines = Vec::new();
                for update in &updates {
                    self.learn_title(update);
                    lines.extend(self.conversation.read(update));
                }
                let first = lines.len().saturating_sub(HISTORY_LINES);
                self.print(&lines[first..]);
            }
            Sign::Asked { id, limit } => {
                let end = limit.map(|limit| Instant::now() + limit);
                self.questions.insert(id, end);
            }
            Sign::Answered { id } => {
                self.questions.remove(&id);
            }
            Sign::Accepted(accepted) => self.accepted = accepted,
        }
        self.report();
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub fn show_draft(&mut self, draft: &str) {
        self.draft = draft.to_owned();
        self.print(&[]);
    }

    pub fn set_delivers(&mut self, delivers: bool) {
        self.delivers = delivers;
        self.report();
    }

    /// Whether there is work that an interrupt can stop.
    pub fn is_working(&self) -> bool {
        self.works || self.accepted
    }

    /// Returns when the next question ends by itself. Without one it never returns.
    pub async fn question_ends(&self) {
        match self.questions.values().flatten().min() {
            Some(end) => tokio::time::sleep_until(*end).await,
            None => std::future::pending().await,
        }
    }

    pub fn end_questions(&mut self) {
        let now = Instant::now();
        self.questions.retain(|_, end| end.is_none_or(|end| end > now));
        self.report();
    }

    fn learn(&mut self, update: &Value) {
        if update["sessionUpdate"] == "state_update" {
            self.works = update["state"] != "idle";
            if !self.works {
                // An agent that stopped waits for no answer.
                self.questions.clear();
            }
        }
        self.learn_title(update);
    }

    fn learn_title(&mut self, update: &Value) {
        match update["sessionUpdate"].as_str().unwrap_or_default() {
            "session_info_update" if update["title"].is_string() => {
                self.title = update["title"].as_str().map(shorten);
            }
            "user_message" | "user_message_chunk" if self.title.is_none() => {
                let text = text_of(&update["content"]);
                let mut lines = text.lines().map(str::trim);
                self.title = lines.find(|line| !line.is_empty()).map(shorten);
            }
            _ => {}
        }
    }

    /// The user wrote to the agent in a window.
    pub fn user_writes(&self) {
        // Without a reader, the program ends.
        let _ = self.reports.send(Report::UserWrites);
    }

    /// Tells the core the state in OSC 7501, if it changed.
    fn report(&mut self) {
        let status = if !self.questions.is_empty() {
            Status::Blocked
        } else if self.works || self.accepted || self.delivers {
            Status::Working
        } else {
            Status::Idle
        };
        let report = (status, self.title.clone());
        if self.reported.as_ref() == Some(&report) {
            return;
        }
        let state = match status {
            Status::Idle => "idle",
            Status::Working => "working",
            Status::Blocked => "blocked:kind=question",
        };
        let title = self.title.as_ref().map(|title| STANDARD.encode(title));
        let title = title.map_or_else(String::new, |title| format!(":title={title}"));
        let sequence = format!("\x1b]7501;state={state}:app={}{title}\x1b\\", self.name);
        let last = self.reported.replace(report);
        let has_stopped = status != Status::Working && last.is_some_and(|(last, _)| last != status);
        let answer = has_stopped.then(|| self.answer.text());
        let _ = self.reports.send(Report::State { sequence, answer });
    }

    /// Puts the lines above the input line.
    fn print(&self, lines: &[String]) {
        let lines: String = lines.iter().map(|line| format!("{line}\r\n")).collect();
        write(&format!("{ERASE_LINE}{lines}{}", self.input_line()));
    }

    fn input_line(&self) -> String {
        let draft = self.draft.replace('\n', "↵");
        let start = draft.chars().count().saturating_sub(DRAFT_LENGTH);
        let end: String = draft.chars().skip(start).collect();
        let cut = if start > 0 { "…" } else { "" };
        format!("{NO_WRAP}{PROMPT}{cut}{end}{WRAP}")
    }
}

/// Gives every key to the program at once and shows none by itself. Without a terminal it changes nothing.
pub fn take_every_key() {
    let mut settings = MaybeUninit::<libc::termios>::uninit();
    // SAFETY: `tcgetattr` fills the settings if it returns 0, and the other calls only change and use them.
    unsafe {
        if libc::tcgetattr(libc::STDIN_FILENO, settings.as_mut_ptr()) == 0 {
            let mut settings = settings.assume_init();
            libc::cfmakeraw(&raw mut settings);
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw const settings);
        }
    }
}

/// Sends what the terminal gets. The thread ends with the process: a read of a terminal has no other end.
pub fn read_keys() -> mpsc::UnboundedReceiver<Vec<u8>> {
    let (sender, keys) = mpsc::unbounded_channel();
    thread::spawn(move || {
        // The kernel never gives more of a terminal at once.
        let mut buffer = [0; 8192];
        while let Ok(length @ 1..) = io::stdin().read(&mut buffer) {
            if sender.send(buffer[..length].to_vec()).is_err() {
                return;
            }
        }
    });
    keys
}

/// Shows what went wrong to a person who looks at the terminal.
pub fn note(text: &str) {
    write(&format!("{ERASE_LINE}{text}\r\n"));
}

fn shorten(title: impl AsRef<str>) -> String {
    let title = title.as_ref().chars();
    title.filter(|character| !character.is_control()).take(TITLE_LENGTH).collect()
}

pub fn write(text: &str) {
    let mut terminal = io::stdout().lock();
    // The agent works on without its terminal.
    let _ = terminal.write_all(text.as_bytes());
    let _ = terminal.flush();
}
