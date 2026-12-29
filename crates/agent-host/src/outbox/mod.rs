//! The messages of the user that wait in the host until the agent may have them.
//!
//! Only Pi has a queue for messages after the work, and no agent lets the user change a message that waits. So the
//! host keeps such messages itself, in the same way for all agents. It also knows the messages that the agent has but
//! did not take yet, and gets them back when the user edits one, stops the work or wants another one first.

mod session;
#[cfg(test)]
mod tests;

use std::{collections::HashMap, fs};

use serde_json::{Value, json};

use crate::convert::{
    DELIVERY,
    meta::FROM_CORE,
    sink::{Failure, INVALID_PARAMS},
};
use session::{Delivery, Place, Prompt, Session};

/// The capability, and the notification with everything that waits here.
pub const OUTBOX: &str = "app.circus/outbox";
const CHANGED: &str = "_app.circus/outbox";
/// The key of `session/cancel`: the waiting messages stay, and none of them goes to the agent by itself.
pub const KEEP_WAITING: &str = "app.circus/keepWaiting";
/// The key of a prompt: the ID of the waiting message that comes after it.
const BEFORE: &str = "app.circus/before";
/// Interrupts the work and gives this message to the agent.
const SEND_NOW: &str = "_app.circus/outbox/send_now";
/// The user edits this message. It waits, and all behind it too.
const HOLD: &str = "_app.circus/outbox/hold";
/// The end of the edit, with the new content if there is one.
const RELEASE: &str = "_app.circus/outbox/release";

const TAKEN: &str = "The agent has the message already";

/// What the connection does next, in this order.
#[derive(Debug, PartialEq)]
pub enum Step {
    /// A message for the agent, and the journal line that it comes from.
    Give { message: Value, cause: Option<usize> },
    /// A message for the interface.
    Tell(Value),
    /// The messages of this session changed. Without content nothing waits.
    Save { session: String, content: Option<Value> },
    /// Nobody told that the agent works. Call [`Outbox::rested`] after a moment.
    Look(String),
}

#[derive(Default)]
pub struct Outbox {
    sessions: HashMap<String, Session>,
    /// The session of each `session/resume` without an answer.
    opening: HashMap<String, String>,
    /// The agent gives a message back that it did not take yet.
    gives_back: bool,
    /// The steps that wait while the interface gets a message of the agent.
    delayed: Option<Vec<Step>>,
}

impl Outbox {
    /// `saved` is what the former host had: the session, the start of the machine, the content.
    pub fn new(saved: Vec<(String, String, Value)>) -> Self {
        let now = machine_start();
        // The agents ended with the machine. A message must not start new work days later by itself.
        let sessions = saved.into_iter().map(|(id, start, content)| (id, Session::restore(&content, start != now)));
        Self { sessions: sessions.collect(), ..Self::default() }
    }

    /// The IDs of the prompts that wait here for an answer.
    pub fn requests(&self) -> impl Iterator<Item = &Value> {
        self.sessions.values().flat_map(Session::requests)
    }

    pub fn set_gives_back(&mut self, gives_back: bool) {
        self.gives_back = gives_back;
    }

    /// Takes a message of the interface. Returns nothing if the agent gets it as it is.
    pub fn send(&mut self, message: &Value, cause: Option<usize>) -> Option<Vec<Step>> {
        let params = &message["params"];
        let request = &params["requestId"];
        let id = params["sessionId"].as_str().unwrap_or_default();
        let mut steps = Vec::new();
        match message["method"].as_str()? {
            "session/prompt" if !message["id"].is_null() => self.prompt(id, message, cause, &mut steps),
            "$/cancel_request" => return self.withdraw(request),
            "session/cancel" => {
                let gives_back = self.gives_back;
                let session = self.sessions.get_mut(id)?;
                if params["_meta"][KEEP_WAITING] == true {
                    session.pause(gives_back);
                } else {
                    steps.extend(session.drop_waiting().into_iter().map(|id| cancelled(&id)));
                }
                steps.push(Step::Give { message: message.clone(), cause });
            }
            "session/close" => {
                self.sessions.get_mut(id)?.pause(false);
                steps.push(Step::Give { message: message.clone(), cause });
            }
            "session/resume" => {
                self.opening.insert(message["id"].to_string(), id.to_owned());
                return None;
            }
            method @ (SEND_NOW | HOLD | RELEASE) => {
                let gives_back = self.gives_back;
                let outcome = match self.sessions.get_mut(id) {
                    None => Err(TAKEN),
                    Some(session) => match method {
                        SEND_NOW => session.send_now(id, request, cause, gives_back, &mut steps),
                        HOLD => session.hold(request, &message["id"], cause, gives_back, &mut steps),
                        _ => session.release(request, &params["prompt"]),
                    },
                };
                match outcome {
                    Ok(true) => steps.push(result(&message["id"])),
                    // The answer comes with the one of the agent.
                    Ok(false) => {}
                    Err(reason) => steps.push(refusal(&message["id"], reason)),
                }
            }
            _ => return None,
        }
        self.go_on(id, &mut steps);
        Some(steps)
    }

    /// Hears a message of the agent, before the interface gets it. Returns whether the interface must not get it: the agent
    /// gives a message back, and it goes on to wait here. All steps wait until [`Self::interface_knows`].
    pub fn hear(&mut self, message: &Value) -> bool {
        let is_kept = message["method"].is_null() && self.sessions.values().any(|session| session.keeps(message));
        let mut steps = Vec::new();
        self.notice(message, is_kept, &mut steps);
        self.delayed.get_or_insert_default().extend(steps);
        is_kept
    }

    /// The interface got the last message of the agent. Returns the steps that waited for that, in their order.
    pub fn interface_knows(&mut self) -> Vec<Step> {
        self.delayed.take().unwrap_or_default()
    }

    /// Returns these steps, or nothing if they have to wait behind others.
    pub fn in_turn(&mut self, steps: Vec<Step>) -> Vec<Step> {
        match &mut self.delayed {
            Some(delayed) => {
                delayed.extend(steps);
                Vec::new()
            }
            None => steps,
        }
    }

    fn notice(&mut self, message: &Value, is_kept: bool, steps: &mut Vec<Step>) {
        let params = &message["params"];
        if message["method"] == "session/update" {
            let update = &params["update"];
            // The state of the terminals in the background comes without the one of the agent.
            let Some(state) = update["state"].as_str().filter(|_| update["sessionUpdate"] == "state_update") else {
                return;
            };
            let id = params["sessionId"].as_str().unwrap_or_default();
            if state == "idle" {
                if let Some(session) = self.sessions.get_mut(id) {
                    session.rests();
                }
                self.go_on(id, steps);
            } else {
                self.sessions.entry(id.to_owned()).or_default().works();
            }
            return;
        }
        if !message["method"].is_null() || message["id"].is_null() {
            return;
        }
        let key = message["id"].to_string();
        if let Some(id) = self.opening.remove(&key) {
            if message.get("error").is_none()
                && let Some(session) = self.sessions.get_mut(&id)
            {
                // The journal of the interface can begin after the last change.
                steps.extend(session.content(&id).map(Step::Tell));
                steps.push(Step::Look(id));
            }
            return;
        }
        let found = self.sessions.iter_mut().find(|(_, session)| session.has(&message["id"]));
        let Some((id, session)) = found else {
            return;
        };
        let id = id.clone();
        session.answered(message, is_kept, steps);
        if !is_kept && session.awaits_work() {
            steps.push(Step::Look(id.clone()));
        }
        self.go_on(&id, steps);
    }

    /// The agent had time to say that it works, and it did not say it.
    pub fn rested(&mut self, id: &str) -> Vec<Step> {
        let mut steps = Vec::new();
        if let Some(session) = self.sessions.get_mut(id) {
            session.looked();
            self.go_on(id, &mut steps);
        }
        steps
    }

    /// The process of the session is gone. Its messages wait for the user.
    pub fn ended(&mut self, id: &str) -> Vec<Step> {
        let mut steps = Vec::new();
        if let Some(session) = self.sessions.get_mut(id) {
            session.pause(false);
            session.rests();
            // The end of the session took the last content out of the journal.
            session.forget_told();
            self.go_on(id, &mut steps);
        }
        steps
    }

    fn prompt(&mut self, id: &str, message: &Value, cause: Option<usize>, steps: &mut Vec<Step>) {
        let meta = &message["params"]["_meta"];
        let delivery = if meta[DELIVERY] == "queue" { Delivery::AfterWork } else { Delivery::Now };
        let prompt = Prompt::new(message.clone(), delivery, cause);
        let session = self.sessions.entry(id.to_owned()).or_default();
        // What the user writes now goes on with the work. A message of an agent does not.
        if delivery == Delivery::Now && meta[FROM_CORE] != true {
            session.resume();
        }
        // Helpers can send a message in a pause, and nobody edits it.
        if meta[FROM_CORE] == true {
            session.give(prompt, steps);
        } else {
            session.add(prompt, &meta[BEFORE]);
        }
    }

    fn withdraw(&mut self, request: &Value) -> Option<Vec<Step>> {
        let (id, session) = self.sessions.iter_mut().find(|(_, session)| session.has(request))?;
        let id = id.clone();
        match session.place_of(request)? {
            Place::Given => return None,
            // The agent is about to give it back.
            Place::Recalled => session.drop_recalled(request),
            Place::Here => session.remove(request),
        }
        let mut steps = vec![cancelled(request)];
        self.go_on(&id, &mut steps);
        Some(steps)
    }

    /// Gives the agent what it may have now, and tells what changed.
    fn go_on(&mut self, id: &str, steps: &mut Vec<Step>) {
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        session.give_next(steps);
        if let Some(content) = session.news(id) {
            steps.push(Step::Tell(content));
            steps.push(Step::Save { session: id.to_owned(), content: session.to_save() });
        }
        if session.is_plain() {
            self.sessions.remove(id);
        }
    }
}

/// Names the present start of the machine. Empty where the system does not tell it.
pub fn machine_start() -> String {
    let id = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
    id.trim().to_owned()
}

fn result(id: &Value) -> Step {
    Step::Tell(json!({ "jsonrpc": "2.0", "id": id, "result": {} }))
}

fn refusal(id: &Value, reason: &str) -> Step {
    Step::Tell(Failure::new(INVALID_PARAMS, reason).to_answer(id))
}

fn cancelled(id: &Value) -> Step {
    Step::Tell(Failure::cancelled().to_answer(id))
}
