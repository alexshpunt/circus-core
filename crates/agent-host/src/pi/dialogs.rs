//! Requests of Pi extensions to the user: dialogs as ACP elicitations, the rest as updates of the session.

use std::time::Duration;

use serde_json::{Value, json};

use crate::convert::notice;

const FIELD: &str = "answer";

/// Whether Pi waits for an answer to this request of an extension.
pub fn is_question(method: &str) -> bool {
    matches!(method, "select" | "confirm" | "input" | "editor")
}

pub enum Shown {
    /// A question that waits for an answer, with the ID of its request.
    Question {
        id: String,
        request: Value,
        limit: Option<Duration>,
    },
    Update(Value),
    Notification(Value),
    Skipped(&'static str),
    Unknown,
}

#[derive(Default)]
pub struct Dialogs {
    /// The open questions in their order.
    open: Vec<OpenDialog>,
}

struct OpenDialog {
    request: Value,
    pi_id: Value,
    confirms: bool,
}

impl Dialogs {
    pub fn show(&mut self, session: &str, record: &Value) -> Shown {
        let method = record["method"].as_str().unwrap_or_default();
        let notification = |name: &str, fields: Value| {
            let mut params = json!({ "sessionId": session });
            for (key, value) in fields.as_object().into_iter().flatten() {
                params[key] = value.clone();
            }
            Shown::Notification(json!({ "jsonrpc": "2.0", "method": format!("_app.circus/{name}"), "params": params }))
        };

        match method {
            _ if is_question(method) => self.ask(session, method, record),
            "notify" => {
                let severity = record["notifyType"].as_str().unwrap_or("info");
                Shown::Update(notice(severity, record["message"].as_str().unwrap_or_default(), None))
            }
            "setStatus" => notification("status", json!({ "key": record["statusKey"], "text": record["statusText"] })),
            "setWidget" => notification(
                "widget",
                json!({
                    "key": record["widgetKey"],
                    "lines": record["widgetLines"],
                    "placement": record["widgetPlacement"].as_str().unwrap_or("aboveEditor"),
                }),
            ),
            "set_editor_text" => notification("draft", json!({ "text": record["text"] })),
            "setTitle" => Shown::Skipped("This is the title of a terminal window"),
            _ => Shown::Unknown,
        }
    }

    /// The record for Pi, if the answer of the interface belongs to an open question.
    pub fn answer(&mut self, answer: &Value) -> Option<Value> {
        let OpenDialog { pi_id, confirms, .. } = self.take(answer["id"].as_str()?)?;
        let mut record = json!({ "type": "extension_ui_response", "id": pi_id });
        let value = &answer["result"]["content"][FIELD];
        if answer["result"]["action"] != "accept" || value.is_null() {
            record["cancelled"] = true.into();
        } else if confirms {
            record["confirmed"] = value.clone();
        } else {
            record["value"] = value.clone();
        }
        Some(record)
    }

    /// Pi does not wait for this question any more. Returns `false` if it already has an answer.
    pub fn expire(&mut self, id: &str) -> bool {
        self.take(id).is_some()
    }

    /// The requests of the open questions.
    pub fn open(&self) -> impl Iterator<Item = &Value> {
        self.open.iter().map(|dialog| &dialog.request)
    }

    fn take(&mut self, id: &str) -> Option<OpenDialog> {
        let place = self.open().position(|request| request["id"] == id)?;
        Some(self.open.remove(place))
    }

    /// Returns the IDs of the requests.
    pub fn close_all(&mut self) -> Vec<Value> {
        self.open.drain(..).map(|mut dialog| dialog.request["id"].take()).collect()
    }

    fn ask(&mut self, session: &str, method: &str, record: &Value) -> Shown {
        let id = format!("pi/{session}/{}", record["id"].as_str().unwrap_or_default());
        let field = match method {
            "select" => json!({ "type": "string", "enum": record["options"] }),
            "confirm" => json!({ "type": "boolean" }),
            "input" => with_text("description", &record["placeholder"]),
            _ => {
                let mut field = with_text("default", &record["prefill"]);
                field["_meta"] = json!({ "app.circus/multiline": true });
                field
            }
        };
        let title = record["title"].as_str().unwrap_or_default();
        let message = match record["message"].as_str() {
            Some(message) => format!("{title}\n\n{message}"),
            None => title.to_owned(),
        };
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "elicitation/create",
            "params": {
                "sessionId": session,
                "mode": "form",
                "message": message,
                "requestedSchema": {
                    "type": "object",
                    "properties": { FIELD: field },
                    "required": [FIELD],
                },
            },
        });
        let dialog =
            OpenDialog { request: request.clone(), pi_id: record["id"].clone(), confirms: method == "confirm" };
        self.open.push(dialog);
        Shown::Question { id, request, limit: record["timeout"].as_u64().map(Duration::from_millis) }
    }
}

fn with_text(name: &str, value: &Value) -> Value {
    let mut field = json!({ "type": "string" });
    if value.is_string() {
        field[name] = value.clone();
    }
    field
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(dialogs: &mut Dialogs, method: &str) -> String {
        let record = json!({ "id": "7", "method": method, "title": "Go on?", "options": ["Yes"] });
        match dialogs.show("s1", &record) {
            Shown::Question { id, .. } => id,
            _ => panic!("{method} is a question"),
        }
    }

    #[test]
    fn answers_get_the_form_that_pi_expects() {
        let mut dialogs = Dialogs::default();
        let accept = |id: String, value: Value| json!({ "id": id, "result": { "action": "accept", "content": { "answer": value } } });

        let id = ask(&mut dialogs, "confirm");
        let record = dialogs.answer(&accept(id, true.into())).unwrap();
        assert_eq!(record["confirmed"], true);

        let id = ask(&mut dialogs, "select");
        let record = dialogs.answer(&accept(id, "Yes".into())).unwrap();
        assert_eq!(record["value"], "Yes");

        let id = ask(&mut dialogs, "input");
        let refusal = json!({ "id": id, "result": { "action": "decline" } });
        assert_eq!(dialogs.answer(&refusal).unwrap()["cancelled"], true);
        assert!(dialogs.answer(&refusal).is_none(), "one question, one answer");
    }
}
