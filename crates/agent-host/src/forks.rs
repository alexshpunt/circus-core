//! A fork remembers the work of its source as its own. So its agent hears with the first message that it is a copy.

use std::{
    collections::HashMap,
    fmt::{self, Debug, Formatter},
    sync::{Arc, Mutex, MutexGuard},
};

use anyhow::Result;
use jiff::{Timestamp, tz::TimeZone};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;

use crate::{
    asides::{self, prompt_of},
    connection::OWN_REQUEST,
    list::{Chat, List},
    work::{Topic, Work},
};

/// `told` is 1 as soon as the agent took a message with the note.
pub const FORKS: Topic = Topic {
    name: "forks",
    steps: &["
        CREATE TABLE fork_notes (
            agent TEXT NOT NULL,
            session TEXT NOT NULL,
            source TEXT NOT NULL,
            made TEXT NOT NULL,
            told INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (agent, session)
        ) STRICT;
    "],
};

pub struct Forks {
    work: Arc<Work>,
    list: Arc<List>,
    /// The requests that the agent did not answer yet, by the agent and their ID.
    sent: Mutex<HashMap<(String, String), Sent>>,
}

enum Sent {
    Fork { source: String },
    Note { session: String },
}

impl Debug for Forks {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        formatter.debug_struct("Forks").finish_non_exhaustive()
    }
}

impl Forks {
    pub fn new(work: Arc<Work>, list: Arc<List>) -> Self {
        Self { work, list, sent: Mutex::default() }
    }

    fn sent(&self) -> MutexGuard<'_, HashMap<(String, String), Sent>> {
        self.sent.lock().expect("no code panics while it holds the requests")
    }

    /// Notices a fork that the user makes. The host itself forks for a helper and for a run of a routine, and their task
    /// tells them what they are.
    pub fn asked(&self, agent: &str, message: &Value) {
        let is_own = message["id"].as_str().is_some_and(|id| id.starts_with(OWN_REQUEST));
        if message["method"] == "session/fork"
            && !is_own
            && let Some(source) = message["params"]["sessionId"].as_str()
        {
            let request = (agent.to_owned(), message["id"].to_string());
            self.sent().insert(request, Sent::Fork { source: source.to_owned() });
        }
    }

    /// Adds the note to a message for a fork whose agent does not have it.
    pub fn add_note(&self, agent: &str, message: &mut Value) -> Result<()> {
        let Some(session) = message["params"]["sessionId"].as_str().map(str::to_owned) else {
            return Ok(());
        };
        if prompt_of(message).is_none() {
            return Ok(());
        }
        let find = "SELECT source, made FROM fork_notes WHERE agent = ? AND session = ? AND told = 0";
        let fork: Option<(String, String)> = self.work.read(|database| {
            Ok(database.query_row(find, [agent, &session], |row| Ok((row.get(0)?, row.get(1)?))).optional()?)
        })?;
        let Some((source, made)) = fork else { return Ok(()) };

        let source = Chat { agent: agent.to_owned(), session: source };
        asides::FORK.add(message, &note(self.name_of(&source).as_deref(), &source, made.parse()?));
        self.sent().insert((agent.to_owned(), message["id"].to_string()), Sent::Note { session });
        Ok(())
    }

    /// The note is of use without the name too.
    fn name_of(&self, chat: &Chat) -> Option<String> {
        let view = self.list.view(Vec::new(), Vec::new()).ok()?;
        view.name_of(chat).filter(|name| !name.is_empty()).map(str::to_owned)
    }

    /// Hears each new message of an agent. After an error, the next message of the user has the note again.
    pub fn hear(&self, agent: &str, message: &Value) -> Result<()> {
        if message.get("method").is_some() {
            return self.hear_rewind(agent, message);
        }
        let sent = self.sent().remove(&(agent.to_owned(), message["id"].to_string()));
        match sent.filter(|_| message.get("error").is_none()) {
            Some(Sent::Fork { source }) => {
                let Some(session) = message["result"]["sessionId"].as_str() else { return Ok(()) };
                self.work.change(&FORKS, |change| {
                    change.execute(
                        "INSERT INTO fork_notes (agent, session, source, made) VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING",
                        params![agent, session, source, Timestamp::now().to_string()],
                    )?;
                    Ok(())
                })
            }
            Some(Sent::Note { session }) => self.set_told(agent, &session, true),
            None => Ok(()),
        }
    }

    /// The user can go back to a place before the message with the note.
    fn hear_rewind(&self, agent: &str, message: &Value) -> Result<()> {
        let params = &message["params"];
        match params["sessionId"].as_str() {
            Some(session) if params["update"]["sessionUpdate"] == "session_rewound" => {
                self.set_told(agent, session, false)
            }
            _ => Ok(()),
        }
    }

    fn set_told(&self, agent: &str, session: &str, told: bool) -> Result<()> {
        self.work.change(&FORKS, |change| {
            let set = "UPDATE fork_notes SET told = ? WHERE agent = ? AND session = ?";
            change.execute(set, params![told, agent, session])?;
            Ok(())
        })
    }
}

fn note(name: Option<&str>, Chat { agent, session }: &Chat, made: Timestamp) -> String {
    let name = name.map(|name| format!("“{name}” ")).unwrap_or_default();
    let made = made.to_zoned_datetime(TimeZone::system()).strftime("%F %H:%M");
    format!(
        "Your user made the copy on {made} from the chat {name}({agent}/{session}). The conversation before the first \
         message with this note comes from there. What that chat did after this place is not here.\n\n\
         The task, the helpers and the background commands that you remember belong to that chat. They report to it and \
         never to you, so do not wait for them. That chat can go on at the same time, also in the same files, so check \
         what you build on. Do not go on with its work on your own: do what your user asks here."
    )
}

#[cfg(test)]
mod tests {
    use std::{env, fs, path::Path, process};

    use serde_json::json;

    use super::*;
    use crate::journal::Journal;

    fn forks(folder: &Path) -> Forks {
        let journal = Arc::new(Journal::create(&folder.join("journal")).unwrap());
        let work = Arc::new(Work::new(folder.join("work.sqlite"), &[FORKS], journal));
        Forks::new(work, Arc::new(List::new(folder.join("list.sqlite"))))
    }

    fn fork(forks: &Forks, id: &str, source: &str, session: &str) {
        forks.asked("fake", &json!({ "id": id, "method": "session/fork", "params": { "sessionId": source } }));
        forks.hear("fake", &json!({ "id": id, "result": { "sessionId": session } })).unwrap();
    }

    /// What the agent gets after the text of the user. Then it answers with this.
    fn says(forks: &Forks, session: &str, words: &str, mut answer: Value) -> Option<String> {
        let prompt = json!([{ "type": "text", "text": words }]);
        let params = json!({ "sessionId": session, "prompt": prompt });
        let mut message = json!({ "id": 7, "method": "session/prompt", "params": params });
        forks.add_note("fake", &mut message).unwrap();
        answer["id"] = 7.into();
        forks.hear("fake", &answer).unwrap();
        message["params"]["prompt"][1]["text"].as_str().map(str::to_owned)
    }

    #[test]
    fn a_fork_hears_once_that_it_is_one() {
        let folder = env::temp_dir().join(format!("fork-notes-{}", process::id()));
        fs::create_dir_all(&folder).unwrap();
        let ok = || json!({ "result": {} });
        let first = forks(&folder);
        fork(&first, "window/1", "source", "copy");
        fork(&first, "circus-host/1", "source", "helper");
        assert_eq!(says(&first, "source", "Hello", ok()), None);
        assert_eq!(says(&first, "helper", "Hello", ok()), None, "its task tells it");
        drop(first);

        // The user can write the first message after a restart of the host.
        let second = forks(&folder);
        assert_eq!(says(&second, "copy", "/compact", ok()), None, "a command takes no other text");
        let refused = json!({ "error": { "message": "No credits" } });
        assert!(says(&second, "copy", "Hello", refused).is_some());
        let told = says(&second, "copy", "Hello", ok()).expect("the agent did not take the first message");
        assert!(told.contains("fake/source"), "{told}");
        assert_eq!(says(&second, "copy", "And?", ok()), None);

        let update = json!({ "sessionUpdate": "session_rewound", "cursorId": "c" });
        let rewound = json!({ "method": "session/update", "params": { "sessionId": "copy", "update": update } });
        second.hear("fake", &rewound).unwrap();
        assert!(says(&second, "copy", "Hello again", ok()).is_some(), "the message with the note is gone");

        fork(&second, "window/2", "copy", "copy of the copy");
        assert!(says(&second, "copy of the copy", "Hello", ok()).unwrap().contains("fake/copy"));
    }
}
