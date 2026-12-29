//! Prompts between the interface and the conversation: not sent yet, sent, or in one of the two queues of Pi.
//!
//! Pi does not say which prompt a message belongs to. It says enough to find out: it puts a message at the end of
//! a queue before it accepts the prompt, and takes it out directly before the message starts.

use std::collections::VecDeque;

use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// Into the running work, after the current tool calls.
    Steer,
    /// After the running work.
    FollowUp,
}

/// A `session/prompt` of the interface that has no answer yet. An empty request gets none.
#[derive(Clone, Debug, PartialEq)]
pub struct Prompt {
    pub request: Value,
    /// The Pi command that submits the prompt.
    pub command: Value,
    pub delivery: Delivery,
    /// The journal line of the request.
    pub cause: Option<usize>,
}

#[derive(Debug)]
struct Queued {
    text: String,
    /// Empty for a message that an extension put in the queue.
    prompt: Option<Prompt>,
    /// The interface took it back: it must not come again after Pi empties its queues.
    withdrawn: bool,
}

impl Queued {
    /// The prompt to send again. A message of an extension gets no answer, so its request is empty.
    fn into_prompt(self, delivery: Delivery) -> Prompt {
        self.prompt.unwrap_or_else(|| Prompt {
            request: Value::Null,
            command: prompt_command(&self.text, &[], delivery),
            delivery,
            cause: None,
        })
    }
}

/// The delivery counts only while Pi works. An idle session starts with the prompt at once.
pub fn prompt_command(message: &str, images: &[Value], delivery: Delivery) -> Value {
    let mut command = json!({
        "type": "prompt",
        "message": message,
        "streamingBehavior": match delivery {
            Delivery::Steer => "steer",
            Delivery::FollowUp => "followUp",
        },
    });
    if !images.is_empty() {
        command["images"] = images.into();
    }
    command
}

/// The prompt that Pi did not accept or refuse yet.
struct Submitted {
    command_id: String,
    /// Empty after the interface took the prompt back.
    prompt: Option<Prompt>,
}

#[derive(Debug, PartialEq)]
pub enum Accepted {
    /// The message of the prompt starts later.
    MessageFollows,
    /// A command of an extension did the work. There will be no message.
    Handled(Prompt),
    /// The interface took the prompt back in the meantime.
    Withdrawn,
}

#[derive(Default)]
pub struct Queue {
    waiting: VecDeque<Prompt>,
    submitted: Option<Submitted>,
    /// Pi accepted this prompt outside its queues: the next message is this one.
    started: Option<Prompt>,
    steering: Vec<Queued>,
    follow_up: Vec<Queued>,
    /// The message that just left a queue and starts next.
    delivered: Option<Queued>,
    /// How many times Pi has yet to empty its queues for the converter.
    clears: usize,
}

impl Queue {
    pub fn push(&mut self, prompt: Prompt) {
        self.waiting.push_back(prompt);
    }

    /// The next prompt to send. Pi gets one at a time, so that its answers and queues stay clear.
    pub fn next(&mut self) -> Option<Prompt> {
        if self.submitted.is_some() || self.clears > 0 {
            return None;
        }
        self.waiting.pop_front()
    }

    pub fn submitted(&mut self, command_id: String, prompt: Prompt) {
        self.submitted = Some(Submitted { command_id, prompt: Some(prompt) });
    }

    pub fn awaits_answer(&self, command_id: &Value) -> bool {
        self.submitted.as_ref().is_some_and(|submitted| *command_id == submitted.command_id)
    }

    /// Pi accepted the submitted prompt.
    pub fn accepted(&mut self, disposition: &str) -> Accepted {
        let submitted = self.submitted.take();
        let Some(prompt) = submitted.and_then(|submitted| submitted.prompt) else {
            return Accepted::Withdrawn;
        };
        match disposition {
            "started" => self.started = Some(prompt),
            "queued" => {
                let queue = self.queue_mut(prompt.delivery);
                if let Some(queued) = queue.iter_mut().rfind(|queued| queued.prompt.is_none()) {
                    queued.prompt = Some(prompt);
                }
            }
            _ => return Accepted::Handled(prompt),
        }
        Accepted::MessageFollows
    }

    /// Pi cannot take the submitted prompt now. It stays the next one.
    pub fn postponed(&mut self) {
        if let Some(prompt) = self.refused() {
            self.waiting.push_front(prompt);
        }
    }

    pub fn refused(&mut self) -> Option<Prompt> {
        self.submitted.take()?.prompt
    }

    /// Takes the new content of the queues of Pi.
    pub fn update(&mut self, event: &Value) {
        let mut left = Vec::new();
        for (queue, name, delivery) in
            [(&mut self.steering, "steering", Delivery::Steer), (&mut self.follow_up, "followUp", Delivery::FollowUp)]
        {
            let texts: Vec<&str> = event[name].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let gone = synchronize(queue, &texts).into_iter();
            left.extend(gone.map(|queued| (queued, delivery)));
        }

        if self.clears > 0 {
            let kept = left
                .into_iter()
                .filter(|(queued, _)| !queued.withdrawn)
                .map(|(queued, delivery)| queued.into_prompt(delivery));
            self.waiting = kept.chain(self.waiting.drain(..)).collect();
        } else {
            self.delivered = left.pop().map(|(queued, _)| queued);
        }
    }

    /// A user message started. Returns the prompt that it belongs to.
    pub fn message_started(&mut self) -> Option<Prompt> {
        match self.delivered.take() {
            Some(queued) => queued.prompt,
            None => self.started.take(),
        }
    }

    /// The queues of Pi get emptied. Until [`Self::cleared`], their prompts go back to the waiting ones.
    pub fn clear(&mut self) {
        self.clears += 1;
    }

    pub fn cleared(&mut self) {
        self.clears -= 1;
    }

    /// Takes back one prompt that is not in the conversation. `InPi` means that Pi must empty its queues first.
    pub fn withdraw(&mut self, request: &Value) -> Withdrawal {
        if let Some(index) = self.waiting.iter().position(|prompt| prompt.request == *request) {
            let prompt = self.waiting.remove(index).expect("the index was found");
            return Withdrawal::Done(prompt);
        }
        if let Some(submitted) = &mut self.submitted
            && let Some(prompt) = submitted.prompt.take_if(|prompt| prompt.request == *request)
        {
            return Withdrawal::Done(prompt);
        }
        self.steering
            .iter_mut()
            .chain(&mut self.follow_up)
            .find_map(|queued| {
                let prompt = queued.prompt.take_if(|prompt| prompt.request == *request);
                queued.withdrawn |= prompt.is_some();
                prompt
            })
            .map_or(Withdrawal::Unknown, Withdrawal::InPi)
    }

    /// Takes back every prompt that is not in the conversation.
    pub fn withdraw_all(&mut self) -> Vec<Prompt> {
        let mut prompts = Vec::new();
        for queued in self.steering.iter_mut().chain(&mut self.follow_up) {
            queued.withdrawn = true;
            prompts.extend(queued.prompt.take());
        }
        prompts.extend(self.waiting.drain(..));
        prompts.extend(self.started.take());
        let submitted = self.submitted.as_mut();
        prompts.extend(submitted.and_then(|submitted| submitted.prompt.take()));
        prompts
    }

    /// The content for `_app.circus/queue`.
    pub fn content(&self) -> Value {
        let list = |queue: &[Queued]| -> Vec<Value> {
            queue
                .iter()
                .map(|queued| {
                    let mut item = json!({ "text": queued.text });
                    if let Some(prompt) = &queued.prompt {
                        item["requestId"] = prompt.request.clone();
                    }
                    item
                })
                .collect()
        };
        json!({ "steering": list(&self.steering), "followUp": list(&self.follow_up) })
    }

    fn queue_mut(&mut self, delivery: Delivery) -> &mut Vec<Queued> {
        match delivery {
            Delivery::Steer => &mut self.steering,
            Delivery::FollowUp => &mut self.follow_up,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Withdrawal {
    Done(Prompt),
    InPi(Prompt),
    /// The prompt is already in the conversation, or it never came.
    Unknown,
}

/// Pi changes one place at a time: it adds at the end or takes the first message with a text. Returns what left.
fn synchronize(queue: &mut Vec<Queued>, texts: &[&str]) -> Vec<Queued> {
    let mut excess = queue.len().saturating_sub(texts.len());
    let mut unmatched = texts.len();
    let mut left = Vec::new();
    // Backwards, because Pi takes the first one of equal messages.
    for index in (0..queue.len()).rev() {
        let matches = unmatched > 0 && queue[index].text == texts[unmatched - 1];
        if excess > 0 && !matches {
            left.push(queue.remove(index));
            excess -= 1;
        } else {
            unmatched = unmatched.saturating_sub(1);
        }
    }
    left.reverse();

    let added =
        texts.iter().skip(queue.len()).map(|text| Queued { text: (*text).to_owned(), prompt: None, withdrawn: false });
    queue.extend(added);
    left
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(request: u64, delivery: Delivery) -> Prompt {
        Prompt { request: request.into(), command: Value::Null, delivery, cause: None }
    }

    fn queues(steering: &[&str], follow_up: &[&str]) -> Value {
        json!({ "steering": steering, "followUp": follow_up })
    }

    /// Two follow-ups with the same text, in the queue of Pi.
    fn two_queued() -> Queue {
        let mut queue = Queue::default();
        for request in [1, 2] {
            queue.push(prompt(request, Delivery::FollowUp));
            let next = queue.next().unwrap();
            queue.submitted(format!("c{request}"), next);
            queue.update(&queues(&[], &vec!["same"; request as usize]));
            assert_eq!(queue.accepted("queued"), Accepted::MessageFollows);
        }
        queue
    }

    #[test]
    fn message_finds_its_prompt() {
        let mut queue = Queue::default();
        queue.push(prompt(1, Delivery::FollowUp));
        let first = queue.next().unwrap();
        queue.submitted("c1".to_owned(), first);
        queue.push(prompt(2, Delivery::FollowUp));
        assert_eq!(queue.next(), None, "Pi gets one prompt at a time");
        queue.accepted("started");
        assert_eq!(queue.message_started().unwrap().request, 1);
    }

    #[test]
    fn postponed_prompt_stays_the_next_one() {
        let mut queue = Queue::default();
        for request in [1, 2] {
            queue.push(prompt(request, Delivery::Steer));
        }
        let first = queue.next().unwrap();
        queue.submitted("c1".to_owned(), first);
        queue.postponed();
        assert_eq!(queue.next().unwrap().request, 1);
        assert_eq!(queue.next().unwrap().request, 2);
    }

    #[test]
    fn queued_messages_leave_in_their_order() {
        let mut queue = two_queued();
        queue.update(&queues(&[], &["same"]));
        assert_eq!(queue.message_started().unwrap().request, 1);
        queue.update(&queues(&[], &[]));
        assert_eq!(queue.message_started().unwrap().request, 2);
    }

    #[test]
    fn message_of_an_extension_has_no_prompt() {
        let mut queue = two_queued();
        queue.update(&queues(&["from an extension"], &["same", "same"]));
        queue.update(&queues(&[], &["same", "same"]));
        assert_eq!(queue.message_started(), None);
    }

    #[test]
    fn withdrawal_sends_the_other_prompts_again() {
        let mut queue = two_queued();
        assert_eq!(queue.withdraw(&1.into()), Withdrawal::InPi(prompt(1, Delivery::FollowUp)));
        queue.clear();
        queue.update(&queues(&[], &[]));
        assert_eq!(queue.next(), None, "Pi still empties its queues");
        queue.cleared();
        assert_eq!(queue.next().unwrap().request, 2);
        assert_eq!(queue.next(), None);
    }
}
