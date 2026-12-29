//! The messages of one session, in the order in which the agent gets them.

use serde_json::{Value, json};

use super::{CHANGED, Step, TAKEN, refusal, result};
use crate::convert::{DELIVERY, sink::REQUEST_CANCELLED};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// The agent gets the message at once and decides when it reads it.
    Now,
    /// The host keeps the message until the work ended.
    AfterWork,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Here,
    /// The agent has it and did not answer yet.
    Given,
    /// The host asked the agent to give it back.
    Recalled,
}

#[derive(Debug)]
pub struct Prompt {
    message: Value,
    delivery: Delivery,
    /// The journal line of the message.
    cause: Option<usize>,
    place: Place,
    /// The user edits it.
    is_held: bool,
    /// The request for the edit. Its answer waits until the agent gave the message back.
    hold: Option<Value>,
    /// The interface took it back, so the host must not keep it.
    is_dropped: bool,
}

impl Prompt {
    pub fn new(message: Value, delivery: Delivery, cause: Option<usize>) -> Self {
        Self { message, delivery, cause, place: Place::Here, is_held: false, hold: None, is_dropped: false }
    }

    fn id(&self) -> &Value {
        &self.message["id"]
    }

    fn waits_here(&self) -> bool {
        self.place != Place::Given && !self.is_dropped
    }

    fn steps_to_agent(&mut self) -> Step {
        self.place = Place::Given;
        let mut message = self.message.clone();
        // The agents know only their own two ways. For one that rests, both are the same.
        if self.delivery == Delivery::AfterWork {
            message["params"]["_meta"][DELIVERY] = "follow_up".into();
        }
        Step::Give { message, cause: self.cause }
    }
}

#[derive(Default)]
pub struct Session {
    /// First all of [`Delivery::Now`], then the others.
    prompts: Vec<Prompt>,
    works: bool,
    /// The agent got a message for new work and did not say yet that it works.
    starts: bool,
    /// The host of the former start had these messages. Nobody knows yet what the agent does.
    is_unknown: bool,
    /// The user stopped the work, so nothing goes to the agent by itself.
    is_paused: bool,
    /// This message goes first, as soon as the work stopped.
    urgent: Option<Value>,
    /// What the interface knows.
    told: Option<Value>,
}

impl Session {
    pub fn restore(content: &Value, is_paused: bool) -> Self {
        let prompts = content["prompts"].as_array().into_iter().flatten().map(|saved| {
            let delivery = if saved["isLater"] == true { Delivery::AfterWork } else { Delivery::Now };
            Prompt::new(saved["message"].clone(), delivery, None)
        });
        Self {
            prompts: prompts.collect(),
            is_unknown: true,
            is_paused: is_paused || content["isPaused"] == true,
            ..Self::default()
        }
    }

    pub fn requests(&self) -> impl Iterator<Item = &Value> {
        self.prompts.iter().map(|prompt| &prompt.message["id"])
    }

    /// What the next host needs.
    pub fn to_save(&self) -> Option<Value> {
        let kept = self.prompts.iter().filter(|prompt| prompt.waits_here());
        let prompts: Vec<_> = kept
            .map(|prompt| json!({ "message": prompt.message, "isLater": prompt.delivery == Delivery::AfterWork }))
            .collect();
        (!prompts.is_empty()).then(|| json!({ "prompts": prompts, "isPaused": self.is_paused }))
    }

    /// The notification with everything that waits here.
    pub fn content(&self, id: &str) -> Option<Value> {
        let waiting = self.prompts.iter().filter(|prompt| prompt.waits_here());
        let prompts: Vec<_> = waiting
            .map(|prompt| {
                json!({
                    "requestId": prompt.id(),
                    "prompt": prompt.message["params"]["prompt"],
                    "delivery": if prompt.delivery == Delivery::AfterWork { "queue" } else { "steer" },
                    "isHeld": prompt.is_held,
                })
            })
            .collect();
        (!prompts.is_empty()).then(|| {
            let params = json!({ "sessionId": id, "isPaused": self.is_paused, "prompts": prompts });
            json!({ "jsonrpc": "2.0", "method": CHANGED, "params": params })
        })
    }

    /// The content, if the interface does not know it yet.
    pub fn news(&mut self, id: &str) -> Option<Value> {
        let content = self.content(id);
        if content == self.told {
            return None;
        }
        self.told.clone_from(&content);
        Some(content.unwrap_or_else(|| {
            let params = json!({ "sessionId": id, "isPaused": false, "prompts": [] });
            json!({ "jsonrpc": "2.0", "method": CHANGED, "params": params })
        }))
    }

    pub fn forget_told(&mut self) {
        self.told = None;
    }

    /// Nothing here differs from a session that the host does not know.
    pub fn is_plain(&self) -> bool {
        self.prompts.is_empty() && !self.works && !self.starts
    }

    pub fn has(&self, id: &Value) -> bool {
        self.position(id).is_some()
    }

    pub fn place_of(&self, id: &Value) -> Option<Place> {
        self.position(id).map(|at| self.prompts[at].place)
    }

    /// `before` is the ID of the next message, or empty.
    pub fn add(&mut self, prompt: Prompt, before: &Value) {
        let end = match prompt.delivery {
            Delivery::Now => self.prompts.iter().take_while(|other| other.delivery == Delivery::Now).count(),
            Delivery::AfterWork => self.prompts.len(),
        };
        let place = self.position(before).filter(|at| self.prompts[*at].delivery == prompt.delivery);
        self.prompts.insert(place.unwrap_or(end), prompt);
    }

    /// Gives a message to the agent past all others.
    pub fn give(&mut self, mut prompt: Prompt, steps: &mut Vec<Step>) {
        self.starts |= !self.works;
        steps.push(prompt.steps_to_agent());
        self.prompts.insert(0, prompt);
    }

    pub fn remove(&mut self, id: &Value) {
        self.prompts.retain(|prompt| prompt.id() != id);
        self.forget_urgent(id);
    }

    /// The interface has its answer already, so the one of the agent goes nowhere.
    pub fn drop_recalled(&mut self, id: &Value) {
        if let Some(at) = self.position(id) {
            self.prompts[at].is_dropped = true;
        }
        self.forget_urgent(id);
    }

    /// Takes back everything that is not in the hands of the agent. Returns the IDs.
    pub fn drop_waiting(&mut self) -> Vec<Value> {
        let dropped = self.prompts.iter().filter(|prompt| prompt.waits_here()).map(|prompt| prompt.id().clone());
        let dropped: Vec<_> = dropped.collect();
        for prompt in &mut self.prompts {
            prompt.is_dropped |= prompt.place == Place::Recalled;
        }
        self.prompts.retain(|prompt| prompt.place != Place::Here);
        self.urgent = None;
        dropped
    }

    pub fn pause(&mut self, gives_back: bool) {
        self.is_paused = true;
        self.urgent = None;
        if gives_back {
            self.recall_all();
        }
    }

    pub fn resume(&mut self) {
        self.is_paused = false;
    }

    /// Returns whether the request has its answer now.
    pub fn send_now(
        &mut self,
        id: &str,
        request: &Value,
        cause: Option<usize>,
        gives_back: bool,
        steps: &mut Vec<Step>,
    ) -> Result<bool, &'static str> {
        let at = self.position(request).ok_or(TAKEN)?;
        if self.prompts[at].is_dropped || self.prompts[at].place == Place::Given && !gives_back {
            return Err(TAKEN);
        }
        self.prompts[at].is_held = false;
        self.is_paused = false;
        self.is_unknown = false;
        self.urgent = Some(request.clone());
        if self.works || self.starts || self.prompts[at].place == Place::Given {
            if gives_back {
                self.recall_all();
            }
            let message = json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": { "sessionId": id } });
            steps.push(Step::Give { message, cause });
        }
        Ok(true)
    }

    /// Returns whether the request has its answer now.
    pub fn hold(
        &mut self,
        request: &Value,
        hold: &Value,
        cause: Option<usize>,
        gives_back: bool,
        steps: &mut Vec<Step>,
    ) -> Result<bool, &'static str> {
        let at = self.position(request).ok_or(TAKEN)?;
        if self.prompts[at].is_dropped || self.prompts[at].place == Place::Given && !gives_back {
            return Err(TAKEN);
        }
        self.forget_urgent(request);
        self.prompts[at].is_held = true;
        // The ones behind it must not overtake it.
        for prompt in self.prompts[at..].iter_mut().filter(|prompt| prompt.place == Place::Given) {
            prompt.place = Place::Recalled;
            let params = json!({ "requestId": prompt.id() });
            let message = json!({ "jsonrpc": "2.0", "method": "$/cancel_request", "params": params });
            steps.push(Step::Give { message, cause });
        }
        if self.prompts[at].place == Place::Here {
            return Ok(true);
        }
        self.prompts[at].hold = Some(hold.clone());
        Ok(false)
    }

    /// `content` is empty if the user changed nothing.
    pub fn release(&mut self, request: &Value, content: &Value) -> Result<bool, &'static str> {
        let at = self.position(request).ok_or(TAKEN)?;
        let prompt = &mut self.prompts[at];
        if prompt.place == Place::Given || prompt.is_dropped {
            return Err(TAKEN);
        }
        prompt.is_held = false;
        if content.is_array() {
            prompt.message["params"]["prompt"] = content.clone();
        }
        Ok(true)
    }

    /// Whether the interface does not get this answer of the agent.
    pub fn keeps(&self, answer: &Value) -> bool {
        let is_back = answer["error"]["code"] == REQUEST_CANCELLED;
        let prompt = self.position(&answer["id"]).map(|at| &self.prompts[at]);
        prompt.is_some_and(|prompt| prompt.is_dropped || is_back && prompt.place == Place::Recalled)
    }

    /// The agent answered a prompt. `is_kept`: the interface did not get the answer.
    pub fn answered(&mut self, answer: &Value, is_kept: bool, steps: &mut Vec<Step>) {
        let Some(at) = self.position(&answer["id"]) else {
            return;
        };
        let prompt = &mut self.prompts[at];
        let hold = prompt.hold.take();
        let stays = is_kept && !prompt.is_dropped;
        steps.extend(hold.map(|id| if stays { result(&id) } else { refusal(&id, TAKEN) }));
        if stays {
            prompt.place = Place::Here;
        } else {
            self.remove(&answer["id"]);
        }
        // The agent begins to work on a message that it took. The end of the work before can come only now, so it does not
        // count. Without a message in the conversation there is no work to wait for.
        self.starts = !self.works && answer.get("error").is_none();
    }

    pub fn works(&mut self) {
        self.works = true;
        self.starts = false;
        self.is_unknown = false;
    }

    pub fn rests(&mut self) {
        self.works = false;
        self.starts = false;
        self.is_unknown = false;
    }

    /// The agent did not say that it works.
    pub fn looked(&mut self) {
        self.is_unknown = false;
        // A message that the agent did not take yet can still start the work.
        self.starts &= self.prompts.iter().any(|prompt| prompt.place != Place::Here);
    }

    pub fn awaits_work(&self) -> bool {
        self.starts
    }

    /// Gives the agent what it may have now.
    pub fn give_next(&mut self, steps: &mut Vec<Step>) {
        if let Some(at) = self.urgent.as_ref().and_then(|id| self.position(id)) {
            let is_free = !self.works && !self.starts && self.prompts[at].place == Place::Here;
            if !is_free || self.prompts.iter().any(|prompt| prompt.place == Place::Recalled) {
                return;
            }
            self.urgent = None;
            let mut prompt = self.prompts.remove(at);
            prompt.delivery = Delivery::Now;
            prompt.message["params"]["_meta"][DELIVERY] = "steer".into();
            self.give(prompt, steps);
        }
        if self.is_paused || self.is_unknown {
            return;
        }
        for prompt in &mut self.prompts {
            if prompt.is_held || prompt.place == Place::Recalled {
                return;
            }
            if prompt.place == Place::Given {
                continue;
            }
            if prompt.delivery == Delivery::AfterWork {
                break;
            }
            self.starts |= !self.works;
            steps.push(prompt.steps_to_agent());
        }
        let is_free = !self.works && !self.starts && self.prompts.iter().all(|prompt| prompt.place == Place::Here);
        if is_free && let Some(next) = self.prompts.first_mut() {
            self.starts = true;
            steps.push(next.steps_to_agent());
        }
    }

    /// The agent gives everything back that it did not take yet, because its work gets cancelled.
    fn recall_all(&mut self) {
        for prompt in self.prompts.iter_mut().filter(|prompt| prompt.place == Place::Given) {
            prompt.place = Place::Recalled;
        }
    }

    fn forget_urgent(&mut self, id: &Value) {
        self.urgent.take_if(|urgent| urgent == id);
    }

    fn position(&self, id: &Value) -> Option<usize> {
        self.prompts.iter().position(|prompt| prompt.id() == id)
    }
}
