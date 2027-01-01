//! What extensions hear of a session and tell its agent: a letter when the agent comes to rest, a note with its next
//! message, and what it has to know again after a compaction.

use std::{
    collections::HashMap,
    fmt::Debug,
    sync::{Mutex, MutexGuard},
};

use futures_util::future::BoxFuture;
use serde_json::Value;
use uuid::Uuid;

use super::{Connection, recall::words_of};
use crate::{
    keeper::{Letter, Typed},
    list::Chat,
};

pub trait Listeners: Debug + Send + Sync {
    /// The letters for an agent that came to rest. `by_user`: the user wrote since its last rest.
    fn rest(&self, chat: Chat, by_user: bool) -> BoxFuture<'_, Vec<String>>;

    /// A note for the next message of this chat.
    fn note(&self, chat: Chat, text: String);

    /// The notes that no message brought yet.
    fn take_note(&self, chat: &Chat) -> Option<String>;

    /// What the agent has to know again after a compaction.
    fn context(&self, chat: &Chat) -> Option<String>;
}

#[derive(Default)]
pub struct Rests(Mutex<HashMap<String, Rest>>);

#[derive(Default)]
struct Rest {
    is_working: bool,
    by_user: bool,
    /// Grows with each message and each start of work.
    turn: u64,
}

impl Rests {
    fn all(&self) -> MutexGuard<'_, HashMap<String, Rest>> {
        self.0.lock().expect("no code panics while it holds the rests")
    }

    /// A message goes to the agent.
    pub(super) fn given(&self, message: &Value) {
        let Some(session) = message["params"]["sessionId"].as_str() else { return };
        if message["method"] != "session/prompt" {
            return;
        }
        let mut rests = self.all();
        let rest = rests.entry(session.to_owned()).or_default();
        rest.turn += 1;
        rest.by_user |= words_of(message).is_some();
    }

    /// Hears a live message of the agent. Returns the session whose agent came to the end of its work, whether the user
    /// wrote during it, and the turn.
    fn hear(&self, message: &Value) -> Option<(String, bool, u64)> {
        let update = &message["params"]["update"];
        let state = update["state"].as_str().filter(|_| update["sessionUpdate"] == "state_update")?;
        let session = message["params"]["sessionId"].as_str()?;
        let mut rests = self.all();
        let rest = rests.entry(session.to_owned()).or_default();
        if state != "idle" {
            rest.turn += 1;
            rest.is_working = true;
            return None;
        }
        // An agent can say again that it rests, also without a reason.
        let reason = update["stopReason"].as_str()?;
        if !std::mem::take(&mut rest.is_working) {
            return None;
        }
        // The user stopped the work, or it failed: what they wrote is settled.
        let by_user = std::mem::take(&mut rest.by_user);
        matches!(reason, "end_turn" | "max_tokens").then(|| (session.to_owned(), by_user, rest.turn))
    }

    /// Whether nothing happened since this turn ended. If something did, a message of the user still counts.
    fn still_rests(&self, session: &str, turn: u64, by_user: bool) -> bool {
        let mut rests = self.all();
        let Some(rest) = rests.get_mut(session) else { return false };
        let still = rest.turn == turn;
        rest.by_user |= by_user && !still;
        still
    }

    pub(super) fn forget(&self, session: &str) {
        self.all().remove(session);
    }
}

impl Connection {
    pub(super) fn hear_rest(&self, message: &Value) {
        let Some((session, by_user, turn)) = self.rests.hear(message) else { return };
        let Some(listeners) = self.agent.listeners.clone() else { return };
        let Some(connection) = self.itself.upgrade() else { return };
        let chat = Chat { agent: self.agent.id.clone(), session: session.clone() };
        self.runtime.spawn(async move {
            let letters = listeners.rest(chat, by_user).await;
            // A message that waits goes first, and the agent comes to rest again after it.
            if letters.is_empty()
                || connection.outbox().waits(&session)
                || !connection.rests.still_rests(&session, turn, by_user)
            {
                return;
            }
            let text = letters.join("\n");
            let id = Uuid::now_v7().to_string();
            connection.pass_typed(&session, Typed::Message(Letter { id, text, from_core: true }));
        });
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn state(state: &str, reason: Option<&str>) -> Value {
        let mut update = json!({ "sessionUpdate": "state_update", "state": state });
        if let Some(reason) = reason {
            update["stopReason"] = reason.into();
        }
        json!({ "method": "session/update", "params": { "sessionId": "one", "update": update } })
    }

    fn prompt(text: &str) -> Value {
        let prompt = json!([{ "type": "text", "text": text }]);
        json!({ "id": 1, "method": "session/prompt", "params": { "sessionId": "one", "prompt": prompt } })
    }

    fn turn(rests: &Rests, messages: &[Value], reason: &str) -> Option<bool> {
        messages.iter().for_each(|message| rests.given(message));
        assert_eq!(rests.hear(&state("running", None)), None);
        rests.hear(&state("idle", Some(reason))).map(|(_, by_user, _)| by_user)
    }

    #[test]
    fn a_rest_tells_whether_the_user_wrote() {
        let rests = Rests::default();
        assert_eq!(turn(&rests, &[prompt("Fix it")], "end_turn"), Some(true));
        assert_eq!(turn(&rests, &[prompt("<circus from=\"Task\">Again</circus>")], "end_turn"), Some(false));
        assert_eq!(turn(&rests, &[], "end_turn"), Some(false));
        assert_eq!(rests.hear(&state("idle", Some("end_turn"))), None, "the agent said it again");
    }

    #[test]
    fn a_stop_by_the_user_or_a_failure_brings_nothing_and_forgets_the_message() {
        let rests = Rests::default();
        assert_eq!(turn(&rests, &[prompt("Fix it")], "cancelled"), None);
        assert_eq!(turn(&rests, &[], "end_turn"), Some(false));
        assert_eq!(turn(&rests, &[prompt("Go")], "error"), None);
        assert_eq!(turn(&rests, &[], "max_tokens"), Some(false));
    }

    #[test]
    fn a_letter_is_too_late_after_the_next_message() {
        let rests = Rests::default();
        rests.given(&prompt("Fix it"));
        rests.hear(&state("running", None));
        let (session, by_user, turn) = rests.hear(&state("idle", Some("end_turn"))).expect("a rest");
        assert!(rests.still_rests(&session, turn, by_user));
        rests.given(&prompt("<circus from=\"Reaction\">A thumb</circus>"));
        assert!(!rests.still_rests(&session, turn, by_user));
        rests.hear(&state("running", None));
        let told = rests.hear(&state("idle", Some("end_turn")));
        assert_eq!(told.map(|(_, by_user, _)| by_user), Some(true), "the message of the user still counts");
    }
}
