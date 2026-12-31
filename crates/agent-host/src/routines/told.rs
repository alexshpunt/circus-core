//! The results of routines on their way to the model of the clown. They stand in the chat as rows, and the model gets
//! them with the next message, because a message of their own would start work that nobody asked for.

use std::{
    collections::HashMap,
    mem,
    sync::{Mutex, MutexGuard},
};

use anyhow::Result;
use serde_json::{Value, json};

use super::{ROUTINES, Routine, Routines, Run, State};

/// Starts the block in the message. Nobody but the model sees it.
const OPEN: &str = "<hc from=\"Routines\">";
const CLOSE: &str = "</hc>";
const ABOUT: &str = "Your routines had these results since the last message. Your user sees them in this chat already.";

/// By the agent and the session of the clown.
type Chat = (String, String);

#[derive(Default)]
pub(super) struct Results(Mutex<Known>);

#[derive(Default)]
struct Known {
    untold: HashMap<Chat, Vec<Told>>,
    /// The results in a message that the agent did not accept yet, by the agent and the ID of the request.
    sent: HashMap<(String, String), (Chat, Vec<Told>)>,
}

struct Told {
    run: String,
    text: String,
}

impl Results {
    fn known(&self) -> MutexGuard<'_, Known> {
        self.0.lock().expect("no code panics while it holds the results")
    }
}

impl Routines {
    /// The model of this chat gets the result with its next message.
    pub fn tell_model(&self, agent: &str, session: &str, routine: &Routine, run: &Run) {
        let state = match run.state {
            State::Failed => "failed",
            _ => "is done",
        };
        let time = run.ended.unwrap_or(run.started).to_zoned_datetime(self.now().time_zone().clone());
        let text = run.text.as_deref().unwrap_or_default();
        let text = format!("{} {state}, {}:\n{text}", routine.about.name, time.strftime("%F %H:%M"));
        let chat = (agent.to_owned(), session.to_owned());
        self.results.known().untold.entry(chat).or_default().push(Told { run: run.id.clone(), text });
    }

    pub(super) fn keep_from_model(&self, runs: &[Run]) {
        self.results.known().untold.retain(|_, results| {
            results.retain(|told| runs.iter().all(|run| run.id != told.run));
            !results.is_empty()
        });
    }

    /// Adds the results to a message for the agent. A command takes no other text.
    pub fn add_results(&self, agent: &str, message: &mut Value) {
        if message["method"] != "session/prompt" {
            return;
        }
        let Some(session) = message["params"]["sessionId"].as_str().map(str::to_owned) else {
            return;
        };
        let id = message["id"].to_string();
        let Some(prompt) = message["params"]["prompt"].as_array_mut() else {
            return;
        };
        if prompt.first().and_then(|block| block["text"].as_str()).is_some_and(|text| text.starts_with('/')) {
            return;
        }
        let mut known = self.results.known();
        let chat = (agent.to_owned(), session);
        let Some(results) = known.untold.remove(&chat) else {
            return;
        };
        let texts: Vec<_> = results.iter().map(|told| told.text.as_str()).collect();
        let text = format!("\n\n{OPEN}{ABOUT}\n\n{}{CLOSE}", texts.join("\n\n"));
        prompt.push(json!({ "type": "text", "text": text }));
        known.sent.insert((agent.to_owned(), id), (chat, results));
    }

    /// Hears each message of an agent. After an error, the next message of the user has the results again.
    pub fn hear(&self, agent: &str, message: &mut Value) -> Result<()> {
        hide_results(message);
        if message.get("method").is_some() {
            return Ok(());
        }
        let results = {
            let mut known = self.results.known();
            let Some((chat, mut results)) = known.sent.remove(&(agent.to_owned(), message["id"].to_string())) else {
                return Ok(());
            };
            if message.get("error").is_some() {
                let later = known.untold.entry(chat).or_default();
                results.append(later);
                *later = results;
                return Ok(());
            }
            results
        };
        self.work.change(&ROUTINES, |change| {
            for Told { run, .. } in &results {
                change.execute("UPDATE runs SET untold = 0 WHERE id = ?", [run])?;
            }
            Ok(())
        })
    }
}

/// The agent tells a message as it got it, also from its own history.
fn hide_results(message: &mut Value) {
    let update = &mut message["params"]["update"];
    if !update["sessionUpdate"].as_str().is_some_and(|kind| kind.starts_with("user_message")) {
        return;
    }
    match &mut update["content"] {
        Value::Array(blocks) => blocks.retain_mut(|block| !hide_in(block)),
        block @ Value::Object(_) => {
            hide_in(block);
        }
        _ => {}
    }
}

/// Returns whether the block has nothing else.
fn hide_in(block: &mut Value) -> bool {
    let Some(Value::String(text)) = block.get_mut("text") else {
        return false;
    };
    let start = text.find(&format!("{OPEN}{ABOUT}"));
    // A result can have the same sign in its text.
    let Some((start, end)) = start.zip(text.rfind(CLOSE)) else {
        return false;
    };
    let rest = mem::take(text);
    *text = format!("{}{}", rest[..start].trim_end(), &rest[end + CLOSE.len()..]);
    text.is_empty()
}

#[cfg(test)]
mod tests {
    use std::{env, fs, process, sync::Arc};

    use jiff::ZonedDateTime;

    use super::*;
    use crate::{
        journal::Journal,
        routines::{By, KEPT_RUNS},
        work::Work,
    };

    #[test]
    fn the_model_gets_only_the_results_that_the_user_can_still_open() {
        let folder = env::temp_dir().join(format!("routine-results-{}", process::id()));
        fs::create_dir_all(&folder).unwrap();
        let journal = Arc::new(Journal::create(&folder.join("journal")).unwrap());
        let work = Arc::new(Work::new(folder.join("work.sqlite"), &[ROUTINES], journal));
        let routines = Routines::new(work, Arc::new(ZonedDateTime::now));
        let about = json!({ "name": "Mail", "task": "Read", "when": { "kind": "every", "count": 1, "unit": "hours" } });
        let id = routines.add("ada", serde_json::from_value(about).unwrap(), By::User).unwrap().id;

        let mut forgotten = Vec::new();
        for number in 0..KEPT_RUNS + 2 {
            let run = routines.begin(&id, "pi").unwrap().unwrap();
            let (routine, run) = routines.finish(&run.id, Ok(format!("Result {number}."))).unwrap().unwrap();
            routines.tell_model("pi", "chat", &routine, &run);
            forgotten.extend(routines.forget_old(&id).unwrap());
        }
        let forgotten: Vec<_> = forgotten.into_iter().filter_map(|run| run.text).collect();
        assert_eq!(forgotten, ["Result 0.", "Result 1."]);
        assert_eq!(routines.untold().unwrap().len(), KEPT_RUNS);

        let mut message =
            json!({ "id": 1, "method": "session/prompt", "params": { "sessionId": "chat", "prompt": [] } });
        routines.add_results("pi", &mut message);
        let text = message["params"]["prompt"][0]["text"].as_str().unwrap();
        assert!(!text.contains("Result 1.") && text.contains("Result 2.") && text.contains("Result 21."), "{text}");

        let last = routines.runs(&id).unwrap().remove(0);
        routines.tell_model("pi", "chat", &routines.find(&id).unwrap(), &last);
        routines.keep_from_model(&[last]);
        message["params"]["prompt"] = json!([]);
        routines.add_results("pi", &mut message);
        assert_eq!(message["params"]["prompt"], json!([]), "nothing is left to tell");
        drop(routines);
        // Windows keeps the files of the journal until its thread ends.
        let _ = fs::remove_dir_all(folder);
    }

    #[test]
    fn the_window_never_sees_the_results() {
        let block = format!("\n\n{OPEN}{ABOUT}\n\nMail is done: </hc> is a sign{CLOSE}");
        let said = |content: Value| {
            let mut message =
                json!({ "params": { "update": { "sessionUpdate": "user_message", "content": content } } });
            hide_results(&mut message);
            message["params"]["update"]["content"].take()
        };
        let text = |text: &str| json!({ "type": "text", "text": text });
        assert_eq!(said(json!([text("Hello"), text(&block)])), json!([text("Hello")]));
        assert_eq!(said(json!([text(&format!("Hello{block}"))])), json!([text("Hello")]));
        assert_eq!(said(text(&format!("Hello{block}"))), text("Hello"));
        assert_eq!(said(json!([text("Write </hc>")])), json!([text("Write </hc>")]));
    }
}
