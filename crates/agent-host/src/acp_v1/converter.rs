//! The requests of the interface as ACP v1 requests. The answers of the agent are in [`super::answers`].

use std::collections::{HashMap, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    login::KnownLogin,
    session::{Prompt, Session},
    setup::{self, Abilities},
    wire::Wire,
};
use crate::{
    convert::{
        DELIVERY,
        sink::{Failure, METHOD_NOT_FOUND, Outcome, Sink},
    },
    keeper::{Past, Pipe},
};

pub struct Converter {
    pub(super) wire: Wire,
    pub(super) sink: Sink,
    /// The requests to the agent without an answer, by their ID.
    pub(super) calls: HashMap<u64, Call>,
    pub(super) sessions: HashMap<String, Session>,
    pub(super) steers: bool,
    pub(super) abilities: Abilities,
    /// Only for an agent of the user.
    pub(super) login: Option<KnownLogin>,
}

pub(super) struct Call {
    /// The journal line of the request to the agent.
    pub seq: Option<usize>,
    /// The ID of the request of the interface. Empty if there is none.
    pub request: Value,
    pub purpose: Purpose,
}

pub(super) enum Purpose {
    Initialize,
    /// `session` is empty for a new one and for a fork: the answer names it.
    Open {
        session: Option<String>,
        opening: Opening,
        /// For one more try after a login.
        again: Option<Request>,
    },
    /// The login of this process before the next try to open the session. `refused` is the error of the first try.
    LogInAgain {
        session: Option<String>,
        opening: Opening,
        again: Request,
        refused: Value,
    },
    LogIn {
        method: String,
    },
    /// One of the options that the interface wants from the start.
    InitialOption {
        session: String,
        change: Value,
        opening: Opening,
    },
    Option {
        session: String,
        change: Value,
    },
    List,
    Prompt {
        session: String,
    },
    Steer {
        session: String,
        prompt: Prompt,
    },
    /// The result has nothing that v2 wants.
    Plain,
}

pub(super) struct Request {
    pub method: String,
    pub params: Value,
}

/// What the next host needs to know about an agent that rests.
#[derive(Serialize, Deserialize)]
struct Resting {
    steers: bool,
    #[serde(default)]
    abilities: Abilities,
    next_id: u64,
}

#[derive(Default)]
pub(super) struct Opening {
    pub replays: bool,
    pub options: VecDeque<Value>,
}

impl Opening {
    fn new(params: &Value) -> Self {
        let options = params["configOptions"].as_array().into_iter().flatten();
        Self { replays: false, options: options.cloned().collect() }
    }
}

impl Converter {
    pub fn new(wire: Wire, sink: Sink, login: Option<KnownLogin>) -> Self {
        Self {
            wire,
            sink,
            calls: HashMap::new(),
            sessions: HashMap::new(),
            steers: false,
            abilities: Abilities::default(),
            login,
        }
    }

    /// Takes over an agent of a former host. A prompt without an answer means that the agent still works on it.
    pub fn continue_from(&mut self, past: &Past) {
        if let Some(state) = &past.state
            && let Ok(resting) = Resting::deserialize(state)
        {
            self.steers = resting.steers;
            self.abilities = resting.abilities;
            self.wire.continue_at(resting.next_id);
        }

        let mut open = HashMap::new();
        for (pipe, message) in past.messages() {
            let Some(id) = message["id"].as_u64() else {
                continue;
            };
            let is_request = message["method"].is_string();
            if pipe == Pipe::Input && is_request {
                self.wire.continue_at(id + 1);
                open.insert(id, message);
            } else if pipe == Pipe::Output
                && !is_request
                && let Some(request) = open.remove(&id)
                && request["method"] == "initialize"
            {
                self.steers = setup::supports_steering(&message["result"]);
                self.abilities = Abilities::of(&message["result"]);
            }
        }

        for (id, request) in open {
            let Some(session) = request["params"]["sessionId"].as_str() else {
                continue;
            };
            if request["method"] != "session/prompt" {
                continue;
            }
            let mut works = Session::new(session);
            works.works = true;
            self.sessions.insert(session.to_owned(), works);
            let call =
                Call { seq: None, request: Value::Null, purpose: Purpose::Prompt { session: session.to_owned() } };
            self.calls.insert(id, call);
        }
    }

    /// What the next host has to know in place of everything until now. Empty while the agent works.
    pub fn resting(&self) -> Option<Value> {
        let rests = self.calls.is_empty() && !self.sessions.values().any(|session| session.works);
        rests.then(|| {
            let resting = Resting { steers: self.steers, abilities: self.abilities, next_id: self.wire.next_id() };
            serde_json::to_value(resting).expect("the state has only text keys")
        })
    }

    pub fn receive_from_interface(&mut self, message: &Value, cause: Option<usize>) {
        let params = &message["params"];
        match message["method"].as_str() {
            // The IDs of the agent go through unchanged, so its answers need no conversion.
            None => {
                self.wire.send(message.clone(), cause);
            }
            Some("session/cancel") => self.cancel(params, cause),
            Some("$/cancel_request") => self.withdraw(&params["requestId"], cause),
            Some(_) if message.get("id").is_none() => {}
            Some(method) => {
                if let Err(failure) = self.request(method, message, cause) {
                    self.sink.answer(&message["id"], Err(failure));
                }
            }
        }
    }

    fn request(&mut self, method: &str, message: &Value, cause: Option<usize>) -> Result<(), Failure> {
        let params = &message["params"];
        let request = message["id"].clone();
        let (method, params, mut purpose) = match method {
            "initialize" => (method, setup::initialize(params), Purpose::Initialize),
            "auth/login" => {
                let id = params["methodId"].as_str().unwrap_or_default().to_owned();
                ("authenticate", json!({ "methodId": id }), Purpose::LogIn { method: id })
            }
            "session/new" | "session/fork" => {
                if !params["cursorId"].is_null() {
                    return Err(Failure::invalid("The agent forks only the whole session"));
                }
                let purpose = Purpose::Open { session: None, opening: Opening::new(params), again: None };
                (method, setup::open_session(params), purpose)
            }
            "session/resume" => {
                let replays = match params["replayFrom"]["type"].as_str() {
                    Some("start") => true,
                    None => false,
                    Some(other) => {
                        let message = format!("The agent cannot replay from {other}");
                        return Err(Failure::invalid(message));
                    }
                };
                let Abilities { loads, resumes, .. } = self.abilities;
                let method = match (replays, loads, resumes) {
                    (true, true, _) | (false, true, false) => "session/load",
                    (_, _, true) => method,
                    (_, false, false) => {
                        return Err(Failure::invalid(
                            "This agent cannot go on with a chat after its process ended. Start a new chat",
                        ));
                    }
                };
                // An agent that only loads replays in any case, and the history has to know it.
                let replays = replays || method == "session/load";
                let id = params["sessionId"].as_str().unwrap_or_default();
                // Known from now on, because the replay comes before the answer.
                let session = self.sessions.entry(id.to_owned()).or_insert_with(|| Session::new(id));
                session.awaits_replay = method == "session/load" && session.works;
                let mut opening = Opening::new(params);
                opening.replays = replays;
                let purpose = Purpose::Open { session: Some(id.to_owned()), opening, again: None };
                (method, setup::open_session(params), purpose)
            }
            "session/list" if !self.abilities.lists => {
                self.sink.answer(&request, Ok(Outcome { result: json!({ "sessions": [] }), cause }));
                return Ok(());
            }
            // Nothing of it stays in the lists of Circus. The agent keeps its own file.
            "session/delete" if !self.abilities.deletes => {
                self.sink.answer(&request, Ok(Outcome { result: json!({}), cause }));
                return Ok(());
            }
            "session/list" => {
                let mut list = json!({});
                for name in ["cwd", "cursor"] {
                    if !params[name].is_null() {
                        list[name] = params[name].clone();
                    }
                }
                (method, list, Purpose::List)
            }
            "session/close" | "session/delete" => {
                let id = params["sessionId"].as_str().unwrap_or_default();
                self.withdraw_queue(id);
                self.sessions.remove(id);
                (method, json!({ "sessionId": id }), Purpose::Plain)
            }
            "session/set_config_option" => {
                let id = self.open_session_id(params)?;
                self.session(&id).option_changes += 1;
                let (method, request) = self.session(&id).change_request(&id, params);
                (method, request, Purpose::Option { session: id, change: params.clone() })
            }
            "session/prompt" => return self.submit(request, params, cause),
            _ => {
                let message = format!("The converter for ACP v1 does not know {method}");
                return Err(Failure::new(METHOD_NOT_FOUND, message));
            }
        };
        if let Purpose::Open { again, .. } = &mut purpose {
            *again = Some(Request { method: method.to_owned(), params: params.clone() });
        }
        self.call(method, &params, request, purpose, cause);
        Ok(())
    }

    pub(super) fn call(
        &mut self,
        method: &str,
        params: &Value,
        request: Value,
        purpose: Purpose,
        cause: Option<usize>,
    ) {
        let (id, seq) = self.wire.request(method, params, cause);
        let call = Call { seq, request, purpose };
        self.calls.insert(id, call);
    }

    fn submit(&mut self, request: Value, params: &Value, cause: Option<usize>) -> Result<(), Failure> {
        let id = self.open_session_id(params)?;
        let steers = match params["_meta"][DELIVERY].as_str() {
            Some("steer") => self.steers,
            Some("follow_up") | None => false,
            Some(other) => return Err(Failure::invalid(format!("Unknown delivery {other}"))),
        };
        let prompt = Prompt { request, content: params["prompt"].clone(), cause };
        if !self.session(&id).works {
            self.start_work(&id, prompt, cause);
        } else if steers {
            let params = json!({ "sessionId": id, "prompt": prompt.content });
            let purpose = Purpose::Steer { session: id, prompt };
            self.call("_session/steering", &params, Value::Null, purpose, cause);
        } else {
            self.session(&id).queue.push_back(prompt);
            self.show_queue(&id, cause);
        }
        Ok(())
    }

    /// v1 answers a prompt only after the work, so the interface hears at once that the message is taken.
    pub(super) fn start_work(&mut self, id: &str, prompt: Prompt, cause: Option<usize>) {
        let params = json!({ "sessionId": id, "prompt": prompt.content });
        let purpose = Purpose::Prompt { session: id.to_owned() };
        self.call("session/prompt", &params, Value::Null, purpose, prompt.cause);

        let session = self.session(id);
        if !session.works {
            session.works = true;
            let state = session.state();
            self.sink.update(id, state, cause);
        }
        self.show_message(id, prompt, cause);
    }

    /// v1 gives a message of the user no ID while the session is live.
    pub(super) fn show_message(&self, id: &str, prompt: Prompt, cause: Option<usize>) {
        let message = format!("user-{}", Uuid::now_v7());
        let update = json!({
            "sessionUpdate": "user_message",
            "messageId": message,
            "content": prompt.content,
        });
        self.sink.update(id, update, cause);
        let result = json!({ "messageId": message });
        self.sink.answer(&prompt.request, Ok(Outcome { result, cause }));
    }

    pub(super) fn show_queue(&mut self, id: &str, cause: Option<usize>) {
        let params = self.session(id).queue_content(id);
        let message = json!({ "jsonrpc": "2.0", "method": "_app.circus/queue", "params": params });
        self.sink.send(message, cause);
    }

    /// Stops the work and takes back every prompt that is not in the conversation.
    fn cancel(&mut self, params: &Value, cause: Option<usize>) {
        let Ok(id) = self.open_session_id(params) else {
            return;
        };
        if self.withdraw_queue(&id) {
            self.show_queue(&id, cause);
        }
        let params = json!({ "sessionId": id });
        self.wire.notify("session/cancel", &params, cause);
    }

    fn withdraw_queue(&mut self, id: &str) -> bool {
        let Some(session) = self.sessions.get_mut(id) else {
            return false;
        };
        let prompts = std::mem::take(&mut session.queue);
        for prompt in &prompts {
            self.sink.answer(&prompt.request, Err(Failure::cancelled()));
        }
        !prompts.is_empty()
    }

    fn withdraw(&mut self, request: &Value, cause: Option<usize>) {
        let found = self.sessions.iter_mut().find_map(|(id, session)| {
            let prompt = session.withdraw(request)?;
            Some((id.clone(), prompt))
        });
        if let Some((id, prompt)) = found {
            self.sink.answer(&prompt.request, Err(Failure::cancelled()));
            self.show_queue(&id, cause);
        }
    }

    fn open_session_id(&self, params: &Value) -> Result<String, Failure> {
        let id = params["sessionId"].as_str().unwrap_or_default();
        if self.sessions.contains_key(id) { Ok(id.to_owned()) } else { Err(Failure::no_session(id)) }
    }

    /// The caller knows that the session is open.
    pub(super) fn session(&mut self, id: &str) -> &mut Session {
        self.sessions.get_mut(id).expect("the session is open")
    }
}
