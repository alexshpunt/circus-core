//! What the conversation of a clown knows of its instructions. Some agents keep the ones that a conversation began with,
//! and some take none. So the clown gets new ones with the next message.

use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard},
};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{CLOWNS, Clowns, FOLLOWS, working_in};
use crate::{
    asides::{self, prompt_of},
    list::Chat,
};

/// `began` is the mark of the instructions that the agent itself has for the conversation, and `told` the mark of the
/// last ones that came with a message.
pub(super) const TABLE: &str = "CREATE TABLE clown_instructions (
    agent TEXT NOT NULL,
    session TEXT NOT NULL,
    began TEXT,
    told TEXT,
    PRIMARY KEY (agent, session)
) STRICT;";

/// The messages that the agent did not answer yet, by the agent and the ID of the request.
#[derive(Default)]
pub(super) struct Told {
    sent: Mutex<HashMap<(String, String), Sent>>,
    /// The sessions whose message with the conversation so far has no answer yet. A message can have instructions too.
    histories: Mutex<HashMap<(String, String), String>>,
}

enum Sent {
    /// It opens a new session.
    Opening(Opening),
    /// It has new instructions for this session.
    News { session: String, mark: String },
}

/// How a session begins.
#[derive(Default)]
pub struct Opening {
    /// The session that a fork copies.
    source: Option<String>,
    /// The mark of the instructions that the agent takes.
    began: Option<String>,
    /// The former chats of the clown whose conversation the session needs.
    follows: Vec<Chat>,
}

impl Opening {
    /// `params` are the ones of the request that opens the session.
    pub fn new(params: &Value, instructions: Option<&str>) -> Self {
        // A wrong list counts as none: the session opens without the past.
        let follows = serde_json::from_value(params["_meta"][FOLLOWS].clone()).unwrap_or_default();
        Self { source: params["sessionId"].as_str().map(str::to_owned), began: instructions.map(mark), follows }
    }
}

impl Told {
    fn sent(&self) -> MutexGuard<'_, HashMap<(String, String), Sent>> {
        self.sent.lock().expect("no code panics while it holds the messages")
    }

    fn histories(&self) -> MutexGuard<'_, HashMap<(String, String), String>> {
        self.histories.lock().expect("no code panics while it holds the messages")
    }

    pub(super) fn has_history(&self, agent: &str, session: &str) -> bool {
        self.histories().iter().any(|((by, _), of)| by == agent && of == session)
    }

    pub(super) fn send_history(&self, request: (String, String), session: String) {
        self.histories().insert(request, session);
    }
}

impl Clowns {
    /// The answer to this request has the name of the new session.
    pub fn opens(&self, agent: &str, request: &Value, opening: Opening) {
        self.told.sent().insert((agent.to_owned(), request.to_string()), Sent::Opening(opening));
    }

    /// The agent has this session with these instructions now.
    pub fn opened(&self, agent: &str, session: &str, Opening { source, began, follows }: &Opening) -> Result<()> {
        self.work.change(&CLOWNS, |change| {
            if let Some(source) = source {
                change.execute(
                    "INSERT INTO clown_instructions (agent, session, began, told)
                     SELECT agent, ?2, began, told FROM clown_instructions WHERE agent = ?1 AND session = ?3
                     ON CONFLICT DO NOTHING",
                    params![agent, session, source],
                )?;
                change.execute(
                    "INSERT INTO clown_follows (agent, session, follows)
                     SELECT agent, ?2, follows FROM clown_follows WHERE agent = ?1 AND session = ?3
                     ON CONFLICT DO NOTHING",
                    params![agent, session, source],
                )?;
            }
            if !follows.is_empty() {
                change.execute(
                    "INSERT OR REPLACE INTO clown_follows (agent, session, follows) VALUES (?, ?, ?)",
                    params![agent, session, serde_json::to_string(follows)?],
                )?;
            }
            if began.is_some() {
                change.execute(
                    "INSERT INTO clown_instructions (agent, session, began) VALUES (?, ?, ?)
                     ON CONFLICT DO UPDATE SET began = excluded.began",
                    params![agent, session, began],
                )?;
            }
            Ok(())
        })
    }

    /// Adds the instructions to a message for a clown whose conversation has others.
    pub fn add_news(&self, agent: &str, message: &mut Value) -> Result<()> {
        let Some(session) = message["params"]["sessionId"].as_str().map(str::to_owned) else {
            return Ok(());
        };
        if prompt_of(message).is_none() {
            return Ok(());
        }
        let found = self.work.read(|database| {
            let Some(clown) = working_in(database, agent, &session)? else {
                return Ok(None);
            };
            Ok(Some((clown.instructions(), known(database, agent, &session)?)))
        });
        let Some((instructions, known)) = found? else {
            return Ok(());
        };
        let mark = mark(&instructions);
        if known.as_ref() != Some(&mark) {
            asides::CLOWN.add(message, &instructions);
            let request = (agent.to_owned(), message["id"].to_string());
            self.told.sent().insert(request, Sent::News { session, mark });
        }
        Ok(())
    }

    /// Hears each message of an agent. After an error, the next message of the user has the instructions again.
    pub fn hear(&self, agent: &str, message: &Value) -> Result<()> {
        if message.get("method").is_some() {
            return Ok(());
        }
        let request = (agent.to_owned(), message["id"].to_string());
        let history = self.told.histories().remove(&request);
        if let Some(session) = history.filter(|_| message.get("error").is_none()) {
            self.forget_follows(agent, &session)?;
        }
        let sent = self.told.sent().remove(&request);
        let Some(sent) = sent.filter(|_| message.get("error").is_none()) else {
            return Ok(());
        };
        match sent {
            Sent::Opening(opening) => match message["result"]["sessionId"].as_str() {
                Some(session) => self.opened(agent, session, &opening),
                None => Ok(()),
            },
            Sent::News { session, mark } => self.work.change(&CLOWNS, |change| {
                change.execute(
                    "INSERT INTO clown_instructions (agent, session, told) VALUES (?, ?, ?)
                     ON CONFLICT DO UPDATE SET told = excluded.told",
                    params![agent, session, mark],
                )?;
                Ok(())
            }),
        }
    }

    /// A compaction can take the messages with the instructions out of the conversation.
    pub fn compacted(&self, agent: &str, session: &str) -> Result<()> {
        self.work.change(&CLOWNS, |change| {
            change.execute(
                "UPDATE clown_instructions SET told = NULL WHERE agent = ? AND session = ?",
                [agent, session],
            )?;
            Ok(())
        })
    }

    /// The process of the session is gone, and it answers nothing any more.
    pub fn ended(&self, agent: &str, session: &str) {
        self.told.histories().retain(|(by, _), of| by != agent || of != session);
    }

    /// Nobody writes into this session any more.
    pub fn forget_session(&self, agent: &str, session: &str) -> Result<()> {
        self.work.change(&CLOWNS, |change| {
            change.execute("DELETE FROM clown_instructions WHERE agent = ? AND session = ?", [agent, session])?;
            change.execute("DELETE FROM clown_follows WHERE agent = ? AND session = ?", [agent, session])?;
            Ok(())
        })
    }
}

/// The mark of the instructions that the conversation has now.
fn known(database: &Connection, agent: &str, session: &str) -> Result<Option<String>> {
    let find = "SELECT coalesce(told, began) FROM clown_instructions WHERE agent = ? AND session = ?";
    Ok(database.query_row(find, [agent, session], |row| row.get(0)).optional()?.flatten())
}

fn mark(instructions: &str) -> String {
    format!("{:x}", Sha256::digest(instructions))
}

#[cfg(test)]
mod tests {
    use std::{env, fs, process, sync::Arc};

    use serde_json::json;

    use super::*;
    use crate::{clowns::Clown, journal::Journal, routines::ROUTINES, work::Work};

    struct Circus {
        clowns: Clowns,
        clown: Clown,
    }

    impl Circus {
        fn new(name: &str) -> Self {
            let folder = env::temp_dir().join(format!("clown-told-{name}-{}", process::id()));
            fs::create_dir_all(&folder).unwrap();
            let journal = Arc::new(Journal::create(&folder.join("journal")).unwrap());
            let work = Arc::new(Work::new(folder.join("work.sqlite"), &[CLOWNS, ROUTINES], journal));
            let clowns = Clowns::new(work, folder.join("clowns"));
            let wanted = json!({ "name": "Ada", "agent": "fake" });
            let clown = clowns.create(serde_json::from_value(wanted).unwrap()).unwrap();
            let mut circus = Self { clowns, clown };
            circus.change(json!({ "session": "s1" }));
            circus
        }

        fn change(&mut self, changes: Value) {
            let changes = changes.as_object().unwrap().clone();
            self.clown = self.clowns.change(&self.clown.id, self.clown.version, changes).unwrap();
        }

        fn opening(&self, source: Option<&str>) -> Opening {
            Opening::new(&json!({ "sessionId": source }), Some(&self.clown.instructions()))
        }

        /// What the agent gets after the text of the user. Then it answers with this.
        fn news(&self, answer: &Value) -> Option<String> {
            let prompt = json!([{ "type": "text", "text": "Hello" }]);
            let mut message =
                json!({ "id": 7, "method": "session/prompt", "params": { "sessionId": "s1", "prompt": prompt } });
            self.clowns.add_news("fake", &mut message).unwrap();
            let mut answer = answer.clone();
            answer["id"] = 7.into();
            self.clowns.hear("fake", &answer).unwrap();
            message["params"]["prompt"][1]["text"].as_str().map(str::to_owned)
        }

        fn hears(&self) -> Option<String> {
            self.news(&json!({ "result": {} }))
        }
    }

    #[test]
    fn a_clown_hears_once_what_its_agent_does_not_know() {
        let mut circus = Circus::new("once");
        let answer = json!({ "id": 1, "result": { "sessionId": "s1" } });
        circus.clowns.opens("fake", &json!(1), circus.opening(None));
        circus.clowns.hear("fake", &answer).unwrap();
        assert_eq!(circus.hears(), None);

        circus.change(json!({ "name": "Bob" }));
        let refused = circus.news(&json!({ "error": { "message": "No credits" } }));
        assert!(refused.unwrap().contains("Your name is Bob."));
        assert!(circus.hears().unwrap().contains("Your name is Bob."), "the agent did not take the first message");
        assert_eq!(circus.hears(), None);
        circus.change(json!({ "color": "Teal" }));
        assert_eq!(circus.hears(), None, "the instructions did not change");

        circus.clowns.compacted("fake", "s1").unwrap();
        assert!(circus.hears().is_some(), "the agent has only the first name again");
        circus.change(json!({ "name": "Ada" }));
        assert!(circus.hears().unwrap().contains("Your name is Ada."));
        circus.clowns.compacted("fake", "s1").unwrap();
        assert_eq!(circus.hears(), None);
    }

    #[test]
    fn a_chat_that_becomes_a_clown_works_on_in_its_folder() {
        let circus = Circus::new("of-chat");
        let wanted = json!({ "name": "Coco", "agent": "fake", "session": "s2", "works_in": "/work" });
        let coco = circus.clowns.create(serde_json::from_value(wanted).unwrap()).unwrap();
        let told = coco.instructions();
        assert!(told.contains("Your name is Coco."), "{told}");
        assert!(told.contains("You work in the folder /work") && told.contains(&coco.folder), "{told}");
    }

    #[test]
    fn an_agent_without_instructions_hears_them_with_the_first_message() {
        let circus = Circus::new("none");
        circus.clowns.opened("fake", "s1", &Opening::new(&json!({}), None)).unwrap();
        assert!(circus.hears().is_some());
        assert_eq!(circus.hears(), None);
    }

    #[test]
    fn a_fork_knows_what_its_source_knows() {
        let mut circus = Circus::new("fork");
        assert!(circus.hears().is_some());
        circus.change(json!({ "session": "s2" }));
        circus.clowns.opened("fake", "s2", &Opening::new(&json!({ "sessionId": "s1" }), None)).unwrap();
        let known = |session| circus.clowns.work.read(|database| known(database, "fake", session)).unwrap();
        assert_eq!(known("s2"), Some(mark(&circus.clown.instructions())));
        circus.clowns.forget_session("fake", "s1").unwrap();
        assert_eq!(known("s1"), None);
    }
}
