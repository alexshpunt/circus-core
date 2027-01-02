//! The messages of the ACP v1 agent as the ones of v2: answers, updates and requests to the user.

use serde_json::{Value, json};

use super::{
    converter::{Call, Converter, Opening, Purpose, Request},
    session::Session,
    setup::{self, Abilities},
    updates::{Translation, token_usage},
};
use crate::convert::sink::{AUTH_REQUIRED, Failure, METHOD_NOT_FOUND, Outcome};

const EXITED: &str = "The agent exited";
const CHILD: &str = "opencode/child-session";

impl Converter {
    pub fn receive_from_agent(&mut self, message: Value) {
        match message["method"].as_str() {
            None => self.receive_answer(message),
            Some("session/update") => self.receive_update(message),
            Some("session/request_permission") => self.ask_permission(message),
            // Both versions have the same form.
            Some("elicitation/create" | "elicitation/complete" | "$/cancel_request") => {
                let seq = self.wire.received(message.clone(), None);
                self.sink.send(message, seq);
            }
            Some(method) => {
                let error = json!({ "code": METHOD_NOT_FOUND, "message": format!("Circus has no {method}") });
                let id = message.get("id").cloned();
                self.wire.unknown(message);
                if let Some(id) = id {
                    let refusal = json!({ "jsonrpc": "2.0", "id": id, "error": error });
                    self.wire.send(refusal, None);
                }
            }
        }
    }

    /// The process is gone. Answers everything that waits for it.
    pub fn end(&mut self) {
        let mut calls: Vec<_> = self.calls.drain().collect();
        calls.sort_by_key(|(id, _)| *id);
        for (_, call) in calls {
            let request = match &call.purpose {
                Purpose::Steer { prompt, .. } => &prompt.request,
                _ => &call.request,
            };
            self.sink.answer(request, Err(Failure::internal(EXITED)));
        }
        for (id, mut session) in std::mem::take(&mut self.sessions) {
            for prompt in &session.queue {
                self.sink.answer(&prompt.request, Err(Failure::internal(EXITED)));
            }
            if session.works {
                session.works = false;
                session.last_stop = error_stop(&json!({ "code": -32603, "message": EXITED }));
                self.finish_work(&id, &mut session, None);
            }
        }
    }

    fn receive_answer(&mut self, mut message: Value) {
        let call = message["id"].as_u64().and_then(|id| self.calls.remove(&id));
        let Some(Call { seq: cause, request, purpose }) = call else {
            self.wire.unknown(message);
            return;
        };
        let seq = self.wire.received(message.clone(), cause);
        let answer = match message.get_mut("error") {
            Some(error) => Err(error.take()),
            None => Ok(message["result"].take()),
        };

        let outcome = match (purpose, answer) {
            (Purpose::Prompt { session }, answer) => {
                self.end_work(&session, answer, seq);
                return;
            }
            (Purpose::Steer { session, prompt }, answer) => {
                self.end_steering(&session, prompt, answer, seq);
                return;
            }
            (Purpose::Open { session, opening, .. }, Ok(result)) => {
                let id = session.or_else(|| result["sessionId"].as_str().map(str::to_owned)).unwrap_or_default();
                self.sessions.entry(id.clone()).or_insert_with(|| Session::new(&id)).learn_options(&result);
                self.continue_opening(id, request, opening, seq);
                return;
            }
            (Purpose::InitialOption { session, change, opening }, Ok(result)) => {
                if let Some(open) = self.sessions.get_mut(&session) {
                    open.changed(&change, &result);
                    self.continue_opening(session, request, opening, seq);
                    return;
                }
                Err(Failure::no_session(&session))
            }
            (Purpose::Open { session, opening, again: Some(again) }, Err(error))
                if error["code"] == AUTH_REQUIRED && self.known_login().is_some() =>
            {
                let params = json!({ "methodId": self.known_login() });
                let purpose = Purpose::LogInAgain { session, opening, again, refused: error };
                self.call("authenticate", &params, request, purpose, seq);
                return;
            }
            (Purpose::LogInAgain { session, opening, again: Request { method, params }, .. }, Ok(_)) => {
                self.call(&method, &params, request, Purpose::Open { session, opening, again: None }, seq);
                return;
            }
            (Purpose::Open { session, .. }, Err(error))
            | (Purpose::LogInAgain { session, refused: error, .. }, Err(_)) => {
                // A session that was open before stays open.
                if let Some(id) = session
                    && self.sessions.get(&id).is_some_and(|session| session.opens)
                {
                    self.sessions.remove(&id);
                }
                Err(Failure::with_details(&error))
            }
            (Purpose::InitialOption { session, .. }, Err(error)) => {
                if self.sessions.remove(&session).is_some() {
                    let params = json!({ "sessionId": session });
                    self.call("session/close", &params, Value::Null, Purpose::Plain, seq);
                }
                Err(Failure::with_details(&error))
            }
            (Purpose::Option { session, change }, answer) => {
                let mut options = Vec::new();
                if let Some(open) = self.sessions.get_mut(&session) {
                    open.option_changes -= 1;
                    if let Ok(result) = &answer {
                        open.changed(&change, result);
                    }
                    options.clone_from(&open.options);
                }
                answer.map(|_| json!({ "configOptions": options })).map_err(|error| Failure::with_details(&error))
            }
            (Purpose::Initialize, Ok(result)) => {
                self.steers = setup::supports_steering(&result);
                self.abilities = Abilities::of(&result);
                Ok(setup::initialized(&result))
            }
            (Purpose::List, Ok(mut result)) => {
                // OpenCode also lists the sessions of subagents.
                if let Some(sessions) = result["sessions"].as_array_mut() {
                    sessions.retain(|session| session["_meta"][CHILD].is_null());
                }
                Ok(result)
            }
            (Purpose::LogIn { method }, Ok(_)) => {
                if let Some(login) = &self.login {
                    login.keep(&method);
                }
                Ok(json!({}))
            }
            (Purpose::Plain, Ok(_)) => Ok(json!({})),
            (Purpose::Initialize | Purpose::List | Purpose::Plain | Purpose::LogIn { .. }, Err(error)) => {
                Err(Failure::with_details(&error))
            }
        };
        let outcome = outcome.map(|result| Outcome { result, cause: seq }).map_err(|failure| failure.caused_by(seq));
        self.sink.answer(&request, outcome);
    }

    fn known_login(&self) -> Option<String> {
        self.login.as_ref()?.method()
    }

    /// Sets the next option that the interface wants from the start, or answers it.
    fn continue_opening(&mut self, id: String, request: Value, mut opening: Opening, cause: Option<usize>) {
        if let Some(option) = opening.options.pop_front() {
            let (method, params) = self.session(&id).change_request(&id, &option);
            let purpose = Purpose::InitialOption { session: id, change: option, opening };
            self.call(method, &params, request, purpose, cause);
            return;
        }

        let session = self.session(&id);
        session.opens = false;
        session.awaits_replay = false;
        let state = session.state();
        let result = json!({
            "sessionId": id,
            "configOptions": session.options,
            "availableCommands": session.commands,
        });
        if opening.replays {
            let complete = json!({ "sessionUpdate": "replay_complete" });
            self.sink.update(&id, complete, cause);
        }
        self.sink.update(&id, state, cause);
        self.sink.answer(&request, Ok(Outcome { result, cause }));
    }

    fn end_work(&mut self, id: &str, answer: Result<Value, Value>, cause: Option<usize>) {
        // A closed session tells nothing more.
        let Some(mut session) = self.sessions.remove(id) else {
            return;
        };
        let failed = answer.is_err();
        session.last_stop = match answer {
            Ok(result) => {
                if let Some(usage) = token_usage(&result["usage"]) {
                    self.sink.update(id, usage, cause);
                }
                json!({ "stopReason": result["stopReason"] })
            }
            Err(error) => error_stop(&error),
        };

        let next = session.queue.pop_front();
        // The interface must see an error, also when another prompt follows.
        session.works = next.is_some() && !failed;
        self.finish_work(id, &mut session, cause);
        self.sessions.insert(id.to_owned(), session);
        if let Some(prompt) = next {
            self.show_queue(id, cause);
            self.start_work(id, prompt, cause);
        }
    }

    fn finish_work(&self, id: &str, session: &mut Session, cause: Option<usize>) {
        for (target, update) in session.translator.finish() {
            self.sink.update(&target, update, cause);
        }
        if !session.works {
            self.sink.update(id, session.state(), cause);
        }
    }

    fn end_steering(
        &mut self,
        id: &str,
        prompt: super::session::Prompt,
        answer: Result<Value, Value>,
        cause: Option<usize>,
    ) {
        if !self.sessions.contains_key(id) {
            self.sink.answer(&prompt.request, Err(Failure::cancelled()));
            return;
        }
        match answer {
            Ok(result) if result["outcome"] == "injected" => self.show_message(id, prompt, cause),
            // The work ended in the meantime. The message starts the next one.
            Ok(_) if self.session(id).works => {
                self.session(id).queue.push_front(prompt);
                self.show_queue(id, cause);
            }
            Ok(_) => self.start_work(id, prompt, cause),
            Err(error) => {
                let failure = Failure::with_details(&error).caused_by(cause);
                self.sink.answer(&prompt.request, Err(failure));
            }
        }
    }

    fn receive_update(&mut self, message: Value) {
        let params = &message["params"];
        let id = params["sessionId"].as_str().unwrap_or_default().to_owned();
        let Some(session) = self.sessions.get_mut(&id) else {
            self.wire.skipped(message, "The session is not open");
            return;
        };

        if session.is_before_replay(&params["update"]) {
            self.wire.skipped(message, "The replay tells it again");
            return;
        }

        let completed = session.with_all_options(&params["update"]);
        let mut updates = match session.translator.translate(completed.as_ref().unwrap_or(&params["update"])) {
            Translation::Updates(updates) => updates,
            Translation::Skipped(reason) => {
                self.wire.skipped(message, reason);
                return;
            }
            Translation::Unknown => {
                self.wire.unknown(message);
                return;
            }
        };
        if let Some(reason) = updates.last().and_then(|(_, update)| session.remember(update)) {
            updates.pop();
            if updates.is_empty() {
                self.wire.skipped(message, reason);
                return;
            }
        }

        let seq = self.wire.received(message, None);
        for (target, update) in updates {
            self.sink.update(&target, update, seq);
        }
    }

    fn ask_permission(&mut self, message: Value) {
        let params = &message["params"];
        let id = params["sessionId"].as_str().unwrap_or_default();
        let Some(session) = self.sessions.get_mut(id) else {
            let answer = json!({ "outcome": { "outcome": "cancelled" } });
            let answer = json!({ "jsonrpc": "2.0", "id": message["id"], "result": answer });
            self.wire.skipped(message, "The session is not open");
            self.wire.send(answer, None);
            return;
        };

        let (updates, target, call) = session.translator.asking_call(&params["toolCall"]);
        let request = json!({
            "jsonrpc": "2.0",
            "id": message["id"],
            "method": "session/request_permission",
            "params": {
                "sessionId": target,
                "title": call["title"].as_str().unwrap_or("The agent asks for a permission"),
                "subject": { "type": "tool_call", "toolCall": call },
                "options": params["options"],
            },
        });
        let seq = self.wire.received(message, None);
        for (target, update) in updates {
            self.sink.update(&target, update, seq);
        }
        self.sink.send(request, seq);
    }
}

fn error_stop(error: &Value) -> Value {
    json!({ "stopReason": "error", "error": error })
}
