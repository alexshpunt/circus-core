//! After a compaction the agent gets its task again. If it goes on with its work, the task comes as a message of its own.
//! If it rests, the task waits for the next message, because it must not start work that nobody asked for.

use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard},
};

use serde_json::Value;
use uuid::Uuid;

use super::Connection;
use crate::{
    asides::{EXTENSION, TASK, prompt_of},
    clowns::UNKNOWN_SIZE,
    convert::LETTER,
    home::Home,
    keeper::{Letter, Typed},
    list::Chat,
};

#[derive(Default)]
pub struct Compactions(Mutex<Known>);

#[derive(Default)]
struct Known {
    sessions: HashMap<String, Session>,
    /// The sessions whose agent did not accept the message with the task yet, by the ID of the request.
    sent: HashMap<String, String>,
}

#[derive(Default)]
struct Session {
    /// The last one that ended. The agent can tell it several times.
    compaction: Option<String>,
    needs_task: bool,
    is_running: bool,
}

impl Session {
    fn compacted(&mut self, update: &Value) {
        let id = update["compactionId"].as_str();
        if id != self.compaction.as_deref() {
            self.compaction = id.map(str::to_owned);
            self.needs_task = true;
        }
    }
}

fn is_end(update: &Value) -> bool {
    update["sessionUpdate"] == "compaction_update" && update["status"] == "completed"
}

impl Compactions {
    fn known(&self) -> MutexGuard<'_, Known> {
        self.0.lock().expect("no code panics while it holds the compactions")
    }

    /// Hears a live message of the agent. Returns the session whose agent needs its task now. A call of a tool shows that
    /// the work goes on: after the compaction itself the agent can also come to its end.
    fn hear(&self, message: &Value) -> Option<String> {
        let mut known = self.known();
        if message["method"].is_null() {
            let session = known.sent.remove(&message["id"].to_string())?;
            if message.get("error").is_some() {
                known.sessions.entry(session).or_default().needs_task = true;
            }
            return None;
        }
        let id = message["params"]["sessionId"].as_str()?;
        let update = &message["params"]["update"];
        match update["sessionUpdate"].as_str()? {
            "state_update" => {
                let state = update["state"].as_str()?;
                known.sessions.entry(id.to_owned()).or_default().is_running = state != "idle";
            }
            "compaction_update" if is_end(update) => known.sessions.entry(id.to_owned()).or_default().compacted(update),
            "tool_call_update" => {
                let session = known.sessions.get_mut(id).filter(|session| session.is_running && session.needs_task)?;
                session.needs_task = false;
                return Some(id.to_owned());
            }
            _ => {}
        }
        None
    }

    /// Finds a compaction from before this host in the end of the conversation.
    fn opened(&self, session: &str, updates: &[Value]) {
        let last = updates.iter().rev().find(|update| {
            is_end(update) || matches!(update["sessionUpdate"].as_str(), Some("user_message" | "tool_call_update"))
        });
        if let Some(compaction) = last.filter(|update| is_end(update)) {
            self.known().sessions.entry(session.to_owned()).or_default().compacted(compaction);
        }
    }

    pub fn forget(&self, session: &str) {
        self.known().sessions.remove(session);
    }

    /// Whether this message has to bring the task.
    fn take_for(&self, session: &str, request: &Value) -> bool {
        let mut known = self.known();
        let needs_task = known.sessions.get_mut(session).is_some_and(|session| std::mem::take(&mut session.needs_task));
        if needs_task {
            known.sent.insert(request.to_string(), session.to_owned());
        }
        needs_task
    }
}

impl Connection {
    pub(super) fn hear_compactions(&self, message: &Value) {
        let Some(session) = self.compactions.hear(message) else {
            return;
        };
        self.look_for_lost_instructions(&session);
        if let Some(text) = self.context_of(&session) {
            let id = Uuid::now_v7().to_string();
            self.pass_typed(&session, Typed::Message(Letter { id, text: EXTENSION.letter(&text), from_core: true }));
        }
        if self.ask_home_for_task(&session) {
            return;
        }
        if let Some(text) = self.task_of(&session) {
            self.give_task(&session, &text);
        }
    }

    fn give_task(&self, session: &str, text: &str) {
        let id = Uuid::now_v7().to_string();
        let request = Value::from(format!("{LETTER}{id}")).to_string();
        self.compactions.known().sent.insert(request, session.to_owned());
        self.pass_typed(session, Typed::Message(Letter { id, text: TASK.letter(text), from_core: true }));
    }

    /// The task of a chat of another computer comes from there, and the agent works meanwhile. Otherwise it is no such chat.
    fn ask_home_for_task(&self, session: &str) -> bool {
        let chat = self.chat_of(session);
        let Some(home) = self.agent.home.clone().filter(|home| self.is_elsewhere(home, &chat)) else { return false };
        let Some(connection) = self.itself.upgrade() else { return true };
        self.runtime.spawn(async move {
            match home.task_again(&chat).await {
                Ok(Some(text)) => connection.give_task(&chat.session, &text),
                Ok(None) => {}
                Err(error) => {
                    connection.log.note(format!("{} does not get its task again: {error:#}", chat.session));
                }
            }
        });
        true
    }

    pub(super) fn is_elsewhere(&self, home: &Home, chat: &Chat) -> bool {
        home.is_elsewhere(chat).unwrap_or_else(|error| {
            self.log.note(format!("The home of {} is not known: {error:#}", chat.session));
            false
        })
    }

    pub(super) fn look_for_compaction(&self, session: &str) {
        if self.agent.tasks.is_none() && self.agent.listeners.is_none() {
            return;
        }
        match self.recorder.newest(session) {
            Ok(updates) => self.compactions.opened(session, &updates),
            Err(error) => self.log.note(format!("It is not known if {session} needs its task again: {error:#}")),
        }
    }

    /// Adds what the agent has to know again after a compaction, that it is a fork, and what is new for a clown, also the conversation that
    /// a former agent of it had.
    pub(super) fn remind(&self, message: &mut Value) {
        let Some(session) = message["params"]["sessionId"].as_str().map(str::to_owned) else {
            return;
        };
        if let Some(forks) = &self.agent.forks
            && let Err(error) = forks.add_note(&self.agent.id, message)
        {
            self.log.note(format!("A fork does not hear that it is one: {error:#}"));
        }
        let is_after_compaction = prompt_of(message).is_some() && self.compactions.take_for(&session, &message["id"]);
        if is_after_compaction {
            self.look_for_lost_instructions(&session);
        }
        if let Some(clowns) = &self.agent.clowns {
            let remembered = |model: &str| clowns.context_size(&self.agent.id, model).ok().flatten();
            let size = self.sizes.of(&session, remembered).unwrap_or(UNKNOWN_SIZE);
            if let Err(error) = clowns.add_history(&self.agent.id, message, &self.store, size) {
                self.log.note(format!("A clown does not get its conversation: {error:#}"));
            }
        }
        if let Some((instructions, instructed)) = self.agent.instructed()
            && let Err(error) = instructions.add_news(&self.agent.id, message, instructed)
        {
            self.log.note(format!("A chat does not get its new instructions: {error:#}"));
        }
        if let Some(clowns) = &self.agent.clowns
            && let Err(error) = clowns.add_news(&self.agent.id, message)
        {
            self.log.note(format!("A clown does not get its new instructions: {error:#}"));
        }
        if let Some(listeners) = &self.agent.listeners
            && prompt_of(message).is_some()
            && let Some(note) = listeners.take_note(&self.chat_of(&session))
        {
            EXTENSION.add(message, &note);
        }
        if is_after_compaction && let Some(text) = self.context_of(&session) {
            EXTENSION.add(message, &text);
        }
        if is_after_compaction
            && !self.ask_home_for_task(&session)
            && let Some(text) = self.task_of(&session)
        {
            TASK.add(message, &text);
        }
    }

    fn look_for_lost_instructions(&self, session: &str) {
        if let Some(clowns) = &self.agent.clowns
            && let Err(error) = clowns.compacted(&self.agent.id, session)
        {
            self.log.note(format!("A clown can miss its new instructions: {error:#}"));
        }
        if let Some((instructions, _)) = self.agent.instructed()
            && let Err(error) = instructions.compacted(&self.agent.id, session)
        {
            self.log.note(format!("A chat can miss its new instructions: {error:#}"));
        }
    }

    fn chat_of(&self, session: &str) -> Chat {
        Chat { agent: self.agent.id.clone(), session: session.to_owned() }
    }

    fn context_of(&self, session: &str) -> Option<String> {
        self.agent.listeners.as_ref()?.context(&self.chat_of(session))
    }

    fn task_of(&self, session: &str) -> Option<String> {
        let tasks = self.agent.tasks.as_ref()?;
        tasks.after_compaction(self.chat_of(session)).unwrap_or_else(|error| {
            self.log.note(format!("{session} does not get its task again: {error:#}"));
            None
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn update(kind: &str, fields: Value) -> Value {
        let mut update = fields;
        update["sessionUpdate"] = kind.into();
        json!({ "method": "session/update", "params": { "sessionId": "one", "update": update } })
    }

    fn state(state: &str) -> Value {
        update("state_update", json!({ "state": state }))
    }

    fn compaction(id: &str, status: &str) -> Value {
        update("compaction_update", json!({ "compactionId": id, "status": status }))
    }

    fn call() -> Value {
        update("tool_call_update", json!({ "toolCallId": "a" }))
    }

    fn after(messages: &[Value]) -> Compactions {
        let compactions = Compactions::default();
        for message in messages {
            assert_eq!(compactions.hear(message), None, "{message}");
        }
        compactions
    }

    #[test]
    fn an_agent_that_goes_on_gets_its_task_one_time() {
        let compactions =
            after(&[state("running"), call(), compaction("a", "in_progress"), compaction("a", "completed")]);
        assert_eq!(compactions.hear(&call()).as_deref(), Some("one"));
        assert_eq!(compactions.hear(&call()), None);
        assert_eq!(compactions.hear(&compaction("a", "completed")), None);
        assert_eq!(compactions.hear(&call()), None, "the agent told the same compaction again");
        assert!(!compactions.take_for("one", &json!(1)));
    }

    #[test]
    fn an_agent_that_rests_gets_its_task_with_the_next_message() {
        let compactions = after(&[state("running"), compaction("a", "completed"), state("idle"), call()]);
        assert!(compactions.take_for("one", &json!(1)));
        assert!(!compactions.take_for("one", &json!(2)));
        compactions.hear(&json!({ "id": 1, "error": {} }));
        assert!(compactions.take_for("one", &json!(3)), "the agent did not get the first message");
        compactions.hear(&json!({ "id": 3, "result": {} }));
        assert!(!compactions.take_for("one", &json!(4)));
    }

    #[test]
    fn a_failed_compaction_brings_nothing() {
        let compactions = after(&[state("running"), compaction("a", "failed"), call(), state("idle")]);
        assert!(!compactions.take_for("one", &json!(1)));
    }

    #[test]
    fn a_new_host_finds_a_compaction_that_nothing_followed() {
        let needs_task = |messages: &[Value]| {
            let updates: Vec<_> = messages.iter().map(|message| message["params"]["update"].clone()).collect();
            let compactions = Compactions::default();
            compactions.opened("one", &updates);
            compactions.take_for("one", &json!(1))
        };
        let reply = update("agent_message", json!({}));
        assert!(needs_task(&[call(), compaction("a", "completed"), reply]));
        assert!(!needs_task(&[compaction("a", "completed"), call()]));
        assert!(!needs_task(&[compaction("a", "completed"), update("user_message", json!({}))]));
        assert!(!needs_task(&[compaction("a", "failed")]));
    }
}
