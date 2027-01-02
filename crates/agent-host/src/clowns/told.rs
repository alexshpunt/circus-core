//! What the conversation of a clown knows of its instructions, see [`crate::told`].

use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard},
};

use anyhow::Result;
use rusqlite::params;
use serde_json::Value;

use super::{
    CLOWNS, Clowns,
    follows::{follows_in, owe},
    working_in,
};
use crate::{
    list::Former,
    told::{self, News, mark, told_table},
};

pub(super) const NAME: &str = "clown_instructions";
pub(super) const TABLE: &str = told_table!("clown_instructions");

/// The sessions whose message with the conversation so far has no answer yet, by the agent and the ID of the request.
#[derive(Default)]
pub(super) struct Histories(Mutex<HashMap<(String, String), String>>);

/// How a session begins. Its own part are the former sessions of the chat whose conversation the session needs.
pub type Opening = told::Opening<Vec<Former>>;

impl Opening {
    /// `params` are the ones of the request that opens the session.
    pub fn new(params: &Value, instructions: Option<&str>) -> Self {
        Self {
            source: params["sessionId"].as_str().map(str::to_owned),
            began: instructions.map(mark),
            own: follows_in(params),
        }
    }
}

impl Histories {
    fn sent(&self) -> MutexGuard<'_, HashMap<(String, String), String>> {
        self.0.lock().expect("no code panics while it holds the messages")
    }

    pub(super) fn has(&self, agent: &str, session: &str) -> bool {
        self.sent().iter().any(|((by, _), of)| by == agent && of == session)
    }

    pub(super) fn send(&self, request: (String, String), session: String) {
        self.sent().insert(request, session);
    }
}

impl Clowns {
    /// The answer to this request has the name of the new session.
    pub fn opens(&self, agent: &str, request: &Value, opening: Opening) {
        self.told.opens(agent, request, opening);
    }

    /// The agent has this session with these instructions now.
    pub fn opened(&self, agent: &str, session: &str, opening: &Opening) -> Result<()> {
        self.told.opened(agent, session, opening)?;
        self.owes(agent, session, opening)
    }

    fn owes(&self, agent: &str, session: &str, Opening { source, own: follows, .. }: &Opening) -> Result<()> {
        let source = source.as_deref().filter(|source| *source != session);
        if source.is_none() && follows.is_empty() {
            return Ok(());
        }
        self.work.change(&CLOWNS, |change| {
            if let Some(source) = source {
                change.execute(
                    "INSERT INTO clown_follows (agent, session, follows)
                     SELECT agent, ?2, follows FROM clown_follows WHERE agent = ?1 AND session = ?3
                     ON CONFLICT DO NOTHING",
                    params![agent, session, source],
                )?;
            }
            if follows.is_empty() { Ok(()) } else { owe(change, agent, session, follows) }
        })
    }

    /// Adds the instructions to a message for a clown whose conversation has others.
    pub fn add_news(&self, agent: &str, message: &mut Value) -> Result<()> {
        let Some(session) = message["params"]["sessionId"].as_str().map(str::to_owned) else {
            return Ok(());
        };
        self.told.add_news(agent, &session, message, |known| {
            let clown = self.work.read(|database| working_in(database, agent, &session))?;
            let news = clown.map(|clown| {
                let text = clown.instructions();
                News { mark: mark(&text), text }
            });
            Ok(news.filter(|news| known != Some(&*news.mark)))
        })
    }

    /// Hears each message of an agent. After an error, the next message of the user has the instructions again.
    pub fn hear(&self, agent: &str, message: &Value) -> Result<()> {
        if message.get("method").is_some() {
            return Ok(());
        }
        let history = self.histories.sent().remove(&(agent.to_owned(), message["id"].to_string()));
        if let Some(session) = history.filter(|_| message.get("error").is_none()) {
            self.forget_follows(agent, &session)?;
        }
        match self.told.hear(agent, message)? {
            Some((session, opening)) => self.owes(agent, &session, &opening),
            None => Ok(()),
        }
    }

    /// A compaction can take the messages with the instructions out of the conversation.
    pub fn compacted(&self, agent: &str, session: &str) -> Result<()> {
        self.told.compacted(agent, session)
    }

    /// The process of the session is gone, and it answers nothing any more.
    pub fn ended(&self, agent: &str, session: &str) {
        self.histories.sent().retain(|(by, _), of| by != agent || of != session);
    }

    /// Nobody writes into this session any more.
    pub fn forget_session(&self, agent: &str, session: &str) -> Result<()> {
        self.told.forget_session(agent, session)?;
        self.forget_follows(agent, session)
    }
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
        let clowns = &circus.clowns;
        let known = |session| clowns.work.read(|database| clowns.told.known(database, "fake", session)).unwrap();
        assert_eq!(known("s2"), Some(mark(&circus.clown.instructions())));
        circus.clowns.forget_session("fake", "s1").unwrap();
        assert_eq!(known("s1"), None);
    }
}
