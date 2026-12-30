//! When the host reads the system prompt of a session. An agent tells no change, so the host looks after the first answer
//! and at the end of each turn. After a compaction and in a new process, the next answer counts as the first one again: a
//! new process of Pi does not know yet what its extensions change in a request.

use std::{collections::HashMap, sync::Mutex};

use jiff::Timestamp;
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;

use super::{Connection, Peer};
use crate::{
    context::{Prompt, Told},
    history::Conversation,
    journal::{Direction, Entry},
    waiting::waiting,
};

/// The note in the journal that the history has another version. The windows ask for the versions again.
const PROMPT_CHANGED: &str = "_circus/prompt_changed";

#[derive(Default)]
pub struct Prompts {
    turns: Mutex<HashMap<String, Turn>>,
    /// Two looks at the same time could keep the older prompt last.
    look: AsyncMutex<()>,
}

struct Turn {
    began: Timestamp,
    is_running: bool,
    has_answer: bool,
}

impl Prompts {
    /// Takes a live message of the agent. Returns the session whose prompt the host has to read now, with the start of its
    /// turn.
    pub fn hear(&self, message: &Value) -> Option<(String, Timestamp)> {
        let session = message["params"]["sessionId"].as_str()?;
        let update = &message["params"]["update"];
        let mut turns = self.turns.lock().expect("no code panics while it holds the turns");
        let kind = update["sessionUpdate"].as_str()?;
        if kind == "state_update" && update["state"] == "idle" {
            let turn = turns.get_mut(session)?;
            // A process that opens the session says this too.
            turn.has_answer &= turn.is_running;
            turn.is_running = false;
            return turn.has_answer.then(|| (session.to_owned(), turn.began));
        }
        let new = || Turn { began: Timestamp::now(), is_running: false, has_answer: false };
        let turn = turns.entry(session.to_owned()).or_insert_with(new);
        match kind {
            "state_update" if update["state"] == "running" => {
                turn.began = Timestamp::now();
                turn.is_running = true;
            }
            "compaction_update" => turn.has_answer = false,
            "agent_message" | "agent_message_chunk" | "tool_call_update" if !turn.has_answer => {
                turn.has_answer = true;
                return Some((session.to_owned(), turn.began));
            }
            _ => {}
        }
        None
    }
}

impl Connection {
    /// The turn goes on meanwhile, and a failure does not stop it.
    pub(super) fn look_at_prompt(&self, message: &Value) {
        let Some((session, began)) = self.prompts.hear(message) else {
            return;
        };
        let Some(connection) = self.itself.upgrade() else {
            return;
        };
        self.runtime.spawn(async move {
            if let Err(error) = connection.keep_prompt(&session, began).await {
                connection.log.note(format!("The system prompt of {session} is not in the history: {error:#}"));
            }
        });
    }

    async fn keep_prompt(&self, session: &str, began: Timestamp) -> anyhow::Result<()> {
        let _one_look = self.prompts.look.lock().await;
        let told = match &self.peer {
            Peer::Acp(_) => {
                let Some(source) = self.agent.context.clone() else {
                    return Ok(());
                };
                let session = session.to_owned();
                waiting(move || source.read_prompt(&session)).await?
            }
            Peer::Pi(_) => {
                let report = self.context(session).await?;
                report
                    .map(|report| anyhow::Ok(Told { prompt: Prompt::of_report(&report)?, since: None }))
                    .transpose()?
            }
        };
        let Some(Told { prompt, since }) = told.filter(|told| !told.prompt.parts.is_empty()) else {
            return Ok(());
        };
        let message = json!({ "jsonrpc": "2.0", "method": PROMPT_CHANGED, "params": { "sessionId": session } });
        let (store, agent, session) = (self.store.clone(), self.agent.id.clone(), session.to_owned());
        let is_new = waiting(move || {
            let of = Conversation { agent: &agent, session: &session };
            let times: Vec<_> = since.into_iter().chain([began]).collect();
            store.keep_prompt(of, &prompt, &times)
        })
        .await?;
        if is_new {
            self.log.add(&Entry { message: Some(message), ..self.log.entry(Direction::Host) });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_time(prompts: &Prompts, update: &Value) -> bool {
        prompts.hear(&json!({ "params": { "sessionId": "one", "update": update } })).is_some()
    }

    #[test]
    fn first_answer_end_of_turn_and_compaction_are_the_times() {
        let prompts = Prompts::default();
        let state = |state: &str| json!({ "sessionUpdate": "state_update", "state": state });
        let answer = json!({ "sessionUpdate": "agent_message_chunk" });
        assert!(!is_time(&prompts, &state("idle")), "an opened session had no request yet");
        assert!(!is_time(&prompts, &state("running")));
        assert!(is_time(&prompts, &answer));
        assert!(!is_time(&prompts, &answer));
        assert!(is_time(&prompts, &state("idle")));
        assert!(!is_time(&prompts, &state("running")));
        assert!(!is_time(&prompts, &answer));
        assert!(!is_time(&prompts, &json!({ "sessionUpdate": "compaction_update" })));
        assert!(is_time(&prompts, &answer));
        assert!(is_time(&prompts, &state("idle")));
        assert!(!is_time(&prompts, &state("idle")), "a new process opened the session");
        assert!(!is_time(&prompts, &state("running")));
        assert!(is_time(&prompts, &answer));
    }
}
