//! Follows a session of an ACP agent for its terminal, without a host.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use crate::{agents::Protocol, convert::LETTER, json_line, terminal::Sign};

/// The requests of an agent that wait for the user.
const QUESTIONS: [&str; 2] = ["session/request_permission", "elicitation/create"];

pub struct Observer {
    protocol: Protocol,
    /// A process can also have sessions of subagents.
    session: Option<String>,
    /// The requests of the host without an answer, by the text of their ID.
    requests: HashMap<String, Request>,
    replay: Option<Replay>,
    works: bool,
    /// The agent took a message, and its work did not start yet.
    starts: bool,
    /// The ID of the last message that the agent took. The answer to a message that it had before names another one.
    taken: Option<String>,
    /// The terminal shows the conversation already.
    is_shown: bool,
    can_open_again: bool,
    answered_letter: Option<String>,
    /// The host stopped the work.
    pub is_stopped: bool,
}

enum Request {
    /// `is_stored`: the agent had the session before this request.
    Open {
        is_stored: bool,
    },
    /// `is_seen`: the agent worked at some time after the request.
    Prompt {
        is_seen: bool,
    },
    Steer {
        prompt: Value,
    },
}

/// The stored conversation, told again before the answer to a request.
struct Replay {
    request: String,
    told: Vec<Value>,
    /// The messages that the replay opened. A part of another one is new.
    messages: HashSet<String>,
}

impl Observer {
    /// `is_woken`: the terminal had this session before, so it has the text and the agent stored the session.
    pub fn new(protocol: Protocol, is_woken: bool) -> Self {
        Self {
            protocol,
            session: None,
            requests: HashMap::new(),
            replay: None,
            works: false,
            starts: false,
            taken: None,
            is_shown: is_woken,
            can_open_again: is_woken,
            answered_letter: None,
            is_stopped: false,
        }
    }

    /// The message from the terminal that the last answer was for.
    pub fn answered_letter(&mut self) -> Option<String> {
        self.answered_letter.take()
    }

    /// Whether a new process of the agent can open the session. A session without a message is stored nowhere.
    pub fn can_open_again(&self) -> bool {
        self.can_open_again
    }

    /// Reads a line for the agent.
    pub fn read_input(&mut self, line: &str) -> Vec<Sign> {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let (id, params) = (message["id"].to_string(), &message["params"]);
        let Some(method) = message["method"].as_str() else {
            return vec![Sign::Answered { id }];
        };
        match method {
            "session/new" => {
                self.requests.insert(id, Request::Open { is_stored: false });
            }
            "session/fork" => {
                self.requests.insert(id, Request::Open { is_stored: true });
            }
            "session/resume" | "session/load" => {
                self.session = params["sessionId"].as_str().map(str::to_owned);
                if method == "session/load" || !params["replayFrom"].is_null() {
                    self.replay = Some(Replay { request: id.clone(), told: Vec::new(), messages: HashSet::new() });
                }
                self.requests.insert(id, Request::Open { is_stored: true });
            }
            "session/prompt" => return self.read_prompt(id, &params["prompt"]),
            "session/cancel" => self.is_stopped = true,
            "_session/steering" => {
                let prompt = params["prompt"].clone();
                self.requests.insert(id, Request::Steer { prompt });
            }
            _ => {}
        }
        Vec::new()
    }

    fn read_prompt(&mut self, id: String, prompt: &Value) -> Vec<Sign> {
        self.can_open_again = true;
        self.is_shown = true;
        let is_seen = self.works;
        self.requests.insert(id, Request::Prompt { is_seen });
        if self.protocol == Protocol::AcpV1 {
            // v1 has no update for a message of the user and none for the state.
            self.works = true;
            return vec![user_message(prompt), state("running")];
        }
        vec![self.accepted()]
    }

    /// Reads a line of the agent.
    pub fn read_output(&mut self, line: &str) -> Vec<Sign> {
        let Ok(message) = json_line::parse(line) else {
            return Vec::new();
        };
        let params = &message["params"];
        match message["method"].as_str() {
            Some("session/update") => {
                let session = params["sessionId"].as_str();
                if session.is_none() || session != self.session.as_deref() {
                    return Vec::new();
                }
                self.read_update(&params["update"])
            }
            Some("$/cancel_request") => {
                let id = params["requestId"].to_string();
                vec![Sign::Answered { id }]
            }
            Some(method) if QUESTIONS.contains(&method) => {
                let id = message["id"].to_string();
                vec![Sign::Asked { id, limit: None }]
            }
            Some(_) => Vec::new(),
            None => self.read_answer(&message),
        }
    }

    fn read_update(&mut self, update: &Value) -> Vec<Sign> {
        let kind = update["sessionUpdate"].as_str().unwrap_or_default();
        if kind == "state_update" {
            let worked = self.works;
            self.works = update["state"] != "idle";
            if self.works && !worked {
                self.is_stopped = false;
            }
            if self.works {
                self.starts = false;
                for request in self.requests.values_mut() {
                    if let Request::Prompt { is_seen } = request {
                        *is_seen = true;
                    }
                }
            }
            return vec![Sign::Update(update.clone()), self.accepted()];
        }
        if kind != "session_info_update"
            && let Some(replay) = &mut self.replay
            && replay.has(self.protocol, kind, update)
        {
            if !self.is_shown {
                replay.told.push(update.clone());
            }
            return Vec::new();
        }
        if matches!(kind, "user_message" | "user_message_chunk") {
            self.taken = update["messageId"].as_str().map(str::to_owned);
        }
        vec![Sign::Update(update.clone())]
    }

    fn read_answer(&mut self, message: &Value) -> Vec<Sign> {
        let id = message["id"].to_string();
        let is_success = message.get("result").is_some();
        // A converter for v1 gives the request an ID of its own.
        let letter = message["id"].as_str().and_then(|id| id.strip_prefix(LETTER));
        self.answered_letter = letter.map(str::to_owned);
        let replay = self.replay.take_if(|replay| replay.request == id);
        match self.requests.remove(&id) {
            Some(Request::Open { is_stored }) if is_success => {
                if let Some(session) = message["result"]["sessionId"].as_str() {
                    self.session = Some(session.to_owned());
                }
                self.can_open_again |= is_stored;
                let Some(replay) = replay.filter(|_| !self.is_shown) else {
                    return Vec::new();
                };
                self.is_shown = true;
                vec![Sign::History(replay.told)]
            }
            Some(Request::Prompt { .. }) if self.protocol == Protocol::AcpV1 => {
                self.works = false;
                vec![state("idle")]
            }
            Some(Request::Prompt { is_seen }) => {
                let message = message["result"]["messageId"].as_str();
                let is_new = message.is_some() && message == self.taken.as_deref();
                self.starts |= is_new && !is_seen;
                vec![self.accepted()]
            }
            Some(Request::Steer { prompt }) if message["result"]["outcome"] == "injected" => {
                vec![user_message(&prompt)]
            }
            _ => Vec::new(),
        }
    }

    fn accepted(&self) -> Sign {
        let mut requests = self.requests.values();
        let is_asked = requests.any(|request| matches!(request, Request::Prompt { .. }));
        Sign::Accepted(self.starts || is_asked)
    }
}

impl Replay {
    /// Whether the update belongs to the stored conversation. The agent can work and talk meanwhile.
    fn has(&mut self, protocol: Protocol, kind: &str, update: &Value) -> bool {
        let id = update["messageId"].as_str().unwrap_or_default();
        match kind {
            "user_message" | "agent_message" => {
                self.messages.insert(id.to_owned());
                true
            }
            "user_message_chunk" | "agent_message_chunk" => {
                // A replay in v1 has no whole messages, and it has the part that the agent still writes.
                protocol == Protocol::AcpV1 || self.messages.contains(id)
            }
            _ => true,
        }
    }
}

fn user_message(prompt: &Value) -> Sign {
    Sign::Update(json!({ "sessionUpdate": "user_message", "content": prompt }))
}

fn state(state: &str) -> Sign {
    Sign::Update(json!({ "sessionUpdate": "state_update", "state": state }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACCEPTED: Sign = Sign::Accepted(true);
    const NOTHING: Sign = Sign::Accepted(false);

    fn update(update: &Value) -> String {
        let params = json!({ "sessionId": "s", "update": update });
        json!({ "method": "session/update", "params": params }).to_string()
    }

    fn chunk(id: &str) -> Value {
        json!({ "sessionUpdate": "agent_message_chunk", "messageId": id })
    }

    fn resume(observer: &mut Observer) {
        let params = json!({ "sessionId": "s", "replayFrom": { "type": "start" } });
        let request = json!({ "id": "r", "method": "session/resume", "params": params });
        assert_eq!(observer.read_input(&request.to_string()), []);
    }

    #[test]
    fn agent_is_never_idle_between_a_message_and_its_work() {
        let mut observer = Observer::new(Protocol::AcpV2, false);
        observer.session = Some("s".to_owned());
        let running = json!({ "sessionUpdate": "state_update", "state": "running" });
        let idle = json!({ "sessionUpdate": "state_update", "state": "idle" });
        let prompt =
            |id: &str| json!({ "id": id, "method": "session/prompt", "params": { "sessionId": "s" } }).to_string();
        let message = |id: &str| json!({ "sessionUpdate": "user_message", "messageId": id });
        let answer = |id: &str| json!({ "id": id, "result": { "messageId": id } }).to_string();

        // The answer comes before the work.
        assert_eq!(observer.read_input(&prompt("1")), [ACCEPTED]);
        observer.read_output(&update(&message("1")));
        assert_eq!(observer.read_output(&answer("1")), [ACCEPTED]);
        let signs = observer.read_output(&update(&running));
        assert_eq!(signs, [Sign::Update(running.clone()), NOTHING]);
        observer.read_output(&update(&idle));

        // The work is over before the answer.
        observer.read_input(&prompt("2"));
        observer.read_output(&update(&message("2")));
        observer.read_output(&update(&running));
        let signs = observer.read_output(&update(&idle));
        assert_eq!(signs, [Sign::Update(idle), ACCEPTED]);
        assert_eq!(observer.read_output(&answer("2")), [NOTHING]);

        // The agent refuses the message.
        observer.read_input(&prompt("3"));
        let refusal = json!({ "id": "3", "error": {} }).to_string();
        assert_eq!(observer.read_output(&refusal), [NOTHING]);

        // The agent had the message already, so no work starts.
        resume(&mut observer);
        observer.read_output(&update(&message("4")));
        observer.read_output(&json!({ "id": "r", "result": {} }).to_string());
        observer.read_input(&prompt("4"));
        assert_eq!(observer.read_output(&answer("4")), [NOTHING]);
    }

    #[test]
    fn answer_names_the_message_of_the_terminal_once() {
        let mut observer = Observer::new(Protocol::AcpV2, false);
        let id = format!("{LETTER}first");
        observer.read_input(&json!({ "id": id, "method": "session/prompt" }).to_string());
        assert_eq!(observer.answered_letter(), None);

        observer.read_output(&json!({ "id": id, "result": {} }).to_string());
        assert_eq!(observer.answered_letter().as_deref(), Some("first"));
        assert_eq!(observer.answered_letter(), None);
        observer.read_output(&json!({ "id": "of the window", "result": {} }).to_string());
        assert_eq!(observer.answered_letter(), None);
    }

    #[test]
    fn replay_is_shown_once_and_hides_no_new_text() {
        let whole = json!({ "sessionUpdate": "agent_message", "messageId": "old" });
        let answer = json!({ "id": "r", "result": {} }).to_string();
        let mut observer = Observer::new(Protocol::AcpV2, false);
        for told in [vec![whole.clone(), chunk("old")], Vec::new()] {
            resume(&mut observer);
            observer.read_output(&update(&whole));
            assert_eq!(observer.read_output(&update(&chunk("old"))), []);
            let new = observer.read_output(&update(&chunk("new")));
            assert_eq!(new, [Sign::Update(chunk("new"))]);
            let shown = (!told.is_empty()).then_some(Sign::History(told));
            assert_eq!(observer.read_output(&answer), Vec::from_iter(shown));
        }
        assert!(observer.can_open_again());
    }

    #[test]
    fn prompt_of_the_first_version_is_the_work() {
        let mut observer = Observer::new(Protocol::AcpV1, false);
        let params = json!({ "sessionId": "s", "prompt": "Go" });
        let prompt = json!({ "id": 7, "method": "session/prompt", "params": params });
        let signs = observer.read_input(&prompt.to_string());
        assert_eq!(signs, [user_message(&"Go".into()), state("running")]);
        let answer = json!({ "id": 7, "result": { "stopReason": "end_turn" } });
        assert_eq!(observer.read_output(&answer.to_string()), [state("idle")]);
    }
}
