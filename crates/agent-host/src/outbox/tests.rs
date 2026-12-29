use serde_json::{Value, json};

use super::{Outbox, Step};
use crate::convert::sink::REQUEST_CANCELLED;
use crate::platform::machine_start;

const SESSION: &str = "s1";

/// An outbox between an interface and an agent, with everything that they got.
struct Talk {
    outbox: Outbox,
    /// The texts of the prompts and the names of the other messages.
    agent: Vec<String>,
    interface: Vec<Value>,
    saved: Option<Value>,
}

impl Talk {
    /// `gives_back`: the agent gives a message back that it did not take yet.
    fn new(gives_back: bool) -> Self {
        Self::with(Outbox::default(), gives_back)
    }

    fn with(mut outbox: Outbox, gives_back: bool) -> Self {
        outbox.set_gives_back(gives_back);
        Self { outbox, agent: Vec::new(), interface: Vec::new(), saved: None }
    }

    /// An agent that works on the message `1`.
    fn at_work(gives_back: bool) -> Self {
        let mut talk = Self::new(gives_back);
        talk.prompt(1, "steer");
        talk.takes(1);
        talk.state("running");
        assert_eq!(talk.heard(), ["1"]);
        talk
    }

    fn perform(&mut self, steps: Vec<Step>) {
        for step in steps {
            match step {
                Step::Give { message, .. } => self.give(&message),
                Step::Tell(message) => self.interface.push(message),
                Step::Save { content, .. } => self.saved = content,
                Step::Look(_) => {}
            }
        }
    }

    fn give(&mut self, message: &Value) {
        let text = message["params"]["prompt"][0]["text"].as_str();
        let method = message["method"].as_str().unwrap();
        self.agent.push(text.map_or_else(|| format!("{method}{}", message["params"]["requestId"]), str::to_owned));
    }

    fn send(&mut self, message: Value) {
        match self.outbox.send(&message, None) {
            Some(steps) => self.perform(steps),
            None => self.give(&message),
        }
    }

    fn prompt(&mut self, id: u64, delivery: &str) {
        self.prompt_with(id, json!({ "app.circus/delivery": delivery }));
    }

    /// The text of the message is its ID.
    fn prompt_with(&mut self, id: u64, meta: Value) {
        let prompt = [json!({ "type": "text", "text": id.to_string() })];
        let params = json!({ "sessionId": SESSION, "prompt": prompt, "_meta": meta });
        self.send(json!({ "id": id, "method": "session/prompt", "params": params }));
    }

    /// A request about the message with this ID. Its own ID is the one of the message with 100 more.
    fn ask(&mut self, what: &str, id: u64, prompt: Value) {
        let params = json!({ "sessionId": SESSION, "requestId": id, "prompt": prompt });
        self.send(json!({ "id": id + 100, "method": format!("_app.circus/outbox/{what}"), "params": params }));
    }

    fn stop(&mut self) {
        let params = json!({ "sessionId": SESSION, "_meta": { "app.circus/keepWaiting": true } });
        self.send(json!({ "method": "session/cancel", "params": params }));
    }

    fn withdraw(&mut self, id: u64) {
        self.send(json!({ "method": "$/cancel_request", "params": { "requestId": id } }));
    }

    fn hear(&mut self, message: Value) {
        let is_kept = self.outbox.hear(&message);
        if !is_kept && message["method"].is_null() {
            self.interface.push(message);
        }
        let steps = self.outbox.interface_knows();
        self.perform(steps);
    }

    fn state(&mut self, state: &str) {
        let update = json!({ "sessionUpdate": "state_update", "state": state });
        self.hear(json!({ "method": "session/update", "params": { "sessionId": SESSION, "update": update } }));
    }

    /// The agent puts the message into the conversation.
    fn takes(&mut self, id: u64) {
        self.hear(json!({ "id": id, "result": { "messageId": "m" } }));
    }

    fn gives_back(&mut self, id: u64) {
        self.hear(json!({ "id": id, "error": { "code": REQUEST_CANCELLED, "message": "" } }));
    }

    /// The whole work on the message that the agent just got.
    fn does(&mut self, id: u64) {
        self.takes(id);
        self.state("running");
        self.state("idle");
    }

    /// What the agent got since the last look.
    fn heard(&mut self) -> Vec<String> {
        std::mem::take(&mut self.agent)
    }

    /// The IDs that wait, as the interface knows them.
    fn waiting(&self) -> Vec<u64> {
        let last = self.interface.iter().rfind(|message| message["method"] == "_app.circus/outbox");
        let prompts = last.and_then(|message| message["params"]["prompts"].as_array());
        prompts.into_iter().flatten().filter_map(|prompt| prompt["requestId"].as_u64()).collect()
    }

    /// Whether the request got a result. Empty without an answer.
    fn outcome(&self, id: u64) -> Option<bool> {
        let answer = self.interface.iter().find(|message| message["id"] == id)?;
        Some(answer.get("result").is_some())
    }
}

#[test]
fn messages_after_the_work_go_one_by_one() {
    let mut talk = Talk::at_work(false);
    talk.prompt(2, "queue");
    talk.prompt(3, "queue");
    assert_eq!((talk.heard(), talk.waiting()), (vec![], vec![2, 3]));

    talk.state("idle");
    assert_eq!((talk.heard(), talk.waiting()), (vec!["2".to_owned()], vec![3]));
    talk.takes(2);
    assert_eq!(talk.heard(), [""; 0], "the agent did not say yet that it works");
    talk.state("running");
    talk.state("idle");
    assert_eq!((talk.heard(), talk.waiting()), (vec!["3".to_owned()], vec![]));
    assert_eq!(talk.saved, None);
}

#[test]
fn message_without_work_does_not_stop_the_next_one() {
    let mut talk = Talk::at_work(true);
    talk.prompt(2, "queue");
    talk.prompt(3, "queue");
    talk.state("idle");
    // A command of an extension has an answer and no work.
    talk.takes(2);
    let steps = talk.outbox.rested(SESSION);
    talk.perform(steps);
    assert_eq!(talk.heard(), ["2", "3"]);
}

#[test]
fn late_end_of_the_work_before_does_not_free_the_queue() {
    let mut talk = Talk::new(false);
    talk.prompt(1, "steer");
    talk.state("idle");
    talk.takes(1);
    talk.prompt(2, "queue");
    assert_eq!((talk.heard(), talk.waiting()), (vec!["1".to_owned()], vec![2]));
}

#[test]
fn steps_wait_until_the_interface_has_the_message() {
    let mut talk = Talk::at_work(false);
    talk.prompt(2, "queue");
    let idle = json!({ "sessionUpdate": "state_update", "state": "idle" });
    talk.outbox.hear(&json!({ "method": "session/update", "params": { "sessionId": SESSION, "update": idle } }));
    let other = vec![Step::Look("other".to_owned())];
    assert_eq!(talk.outbox.in_turn(other), []);
    let steps = talk.outbox.interface_knows();
    assert!(matches!(steps.last(), Some(Step::Look(id)) if id == "other"), "{steps:?}");
    talk.perform(steps);
    assert_eq!(talk.heard(), ["2"]);
}

#[test]
fn message_for_the_next_step_goes_at_once() {
    let mut talk = Talk::at_work(true);
    talk.prompt(2, "queue");
    talk.prompt(3, "steer");
    assert_eq!((talk.heard(), talk.waiting()), (vec!["3".to_owned()], vec![2]));
}

#[test]
fn send_now_stops_the_work_and_keeps_the_others() {
    let mut talk = Talk::at_work(true);
    talk.prompt(2, "steer");
    talk.prompt(3, "queue");
    talk.prompt(4, "queue");
    talk.heard();
    talk.ask("send_now", 4, Value::Null);
    assert_eq!(talk.heard(), ["session/cancelnull"]);
    assert_eq!(talk.outcome(104), Some(true));

    talk.gives_back(2);
    assert_eq!(talk.outcome(2), None, "the message goes on to wait");
    talk.state("idle");
    assert_eq!(talk.heard(), ["4", "2"]);
    assert_eq!(talk.waiting(), [3]);
}

#[test]
fn send_now_needs_nothing_from_an_agent_that_keeps_its_messages() {
    let mut talk = Talk::at_work(false);
    talk.prompt(2, "queue");
    talk.ask("send_now", 2, Value::Null);
    talk.state("idle");
    assert_eq!(talk.heard(), ["session/cancelnull", "2"]);
}

#[test]
fn stop_leaves_all_messages_to_the_user() {
    let mut talk = Talk::at_work(true);
    talk.prompt(2, "steer");
    talk.prompt(3, "queue");
    talk.stop();
    talk.gives_back(2);
    talk.state("idle");
    assert_eq!(talk.heard(), ["2", "session/cancelnull"]);
    assert_eq!(talk.waiting(), [2, 3]);

    // A new message goes on with the others behind it.
    talk.prompt(4, "steer");
    assert_eq!(talk.heard(), ["2", "4"]);
}

#[test]
fn stop_without_the_key_gives_everything_back() {
    let mut talk = Talk::at_work(true);
    talk.prompt(2, "queue");
    talk.send(json!({ "method": "session/cancel", "params": { "sessionId": SESSION } }));
    assert_eq!((talk.outcome(2), talk.waiting()), (Some(false), vec![]));
}

#[test]
fn edit_holds_the_message_and_the_ones_behind_it() {
    let mut talk = Talk::at_work(true);
    talk.prompt(2, "queue");
    talk.prompt(3, "queue");
    talk.ask("hold", 2, Value::Null);
    assert_eq!(talk.outcome(102), Some(true));
    talk.state("idle");
    assert_eq!(talk.heard(), [""; 0]);

    talk.ask("release", 2, json!([{ "type": "text", "text": "changed" }]));
    assert_eq!((talk.heard(), talk.waiting()), (vec!["changed".to_owned()], vec![3]));
}

#[test]
fn edit_takes_a_message_back_from_the_agent() {
    let mut talk = Talk::at_work(true);
    talk.prompt(2, "steer");
    talk.prompt(3, "steer");
    talk.heard();
    talk.ask("hold", 2, Value::Null);
    assert_eq!(talk.heard(), ["$/cancel_request2", "$/cancel_request3"]);
    assert_eq!(talk.outcome(102), None);
    talk.gives_back(2);
    assert_eq!(talk.outcome(102), Some(true));
    talk.gives_back(3);
    talk.ask("release", 2, Value::Null);
    assert_eq!(talk.heard(), ["2", "3"]);
}

#[test]
fn edit_of_a_message_that_the_agent_took_fails() {
    let mut talk = Talk::at_work(true);
    talk.prompt(2, "steer");
    talk.ask("hold", 2, Value::Null);
    talk.takes(2);
    assert_eq!((talk.outcome(102), talk.outcome(2)), (Some(false), Some(true)));

    let mut talk = Talk::at_work(false);
    talk.prompt(2, "steer");
    talk.ask("hold", 2, Value::Null);
    assert_eq!(talk.outcome(102), Some(false));
}

#[test]
fn withdrawn_message_is_gone_and_can_come_back_to_its_place() {
    let mut talk = Talk::at_work(true);
    talk.prompt(2, "queue");
    talk.prompt(3, "queue");
    talk.withdraw(2);
    assert_eq!((talk.outcome(2), talk.waiting()), (Some(false), vec![3]));
    talk.prompt_with(4, json!({ "app.circus/delivery": "queue", "app.circus/before": 3 }));
    assert_eq!(talk.waiting(), [4, 3]);
}

#[test]
fn message_of_an_agent_does_not_end_a_pause() {
    let mut talk = Talk::at_work(true);
    talk.prompt(2, "queue");
    talk.stop();
    talk.state("idle");
    talk.heard();
    talk.prompt_with(3, json!({ "app.circus/delivery": "steer", "app.circus/fromCore": true }));
    talk.does(3);
    assert_eq!((talk.heard(), talk.waiting()), (vec!["3".to_owned()], vec![2]));
}

#[test]
fn next_host_goes_on_with_the_messages() {
    let mut talk = Talk::at_work(false);
    talk.prompt(2, "queue");
    let saved = talk.saved.unwrap();
    let open = json!({ "id": 50, "method": "session/resume", "params": { "sessionId": SESSION } });
    let next = |start: &str| {
        let outbox = Outbox::new(vec![(SESSION.to_owned(), start.to_owned(), saved.clone())]);
        let mut talk = Talk::with(outbox, false);
        talk.send(open.clone());
        talk.hear(json!({ "id": 50, "result": {} }));
        assert_eq!((talk.heard(), talk.waiting()), (vec!["session/resumenull".to_owned()], vec![2]));
        let steps = talk.outbox.rested(SESSION);
        talk.perform(steps);
        talk.heard()
    };
    assert_eq!(next(&machine_start()), ["2"]);
    assert_eq!(next("another start"), [""; 0]);
}

#[test]
fn messages_wait_for_the_user_after_the_end_of_the_agent() {
    let mut talk = Talk::at_work(false);
    talk.prompt(2, "queue");
    let steps = talk.outbox.ended(SESSION);
    talk.perform(steps);
    assert_eq!((talk.heard(), talk.waiting()), (vec![], vec![2]));
    assert_eq!(talk.interface.last().unwrap()["params"]["isPaused"], true);
}
