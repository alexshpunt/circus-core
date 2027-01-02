//! The calls that a script of an agent makes. Some agents run scripts with a tool of ours, and only the tool knows
//! what happens in them. It tells each call here, and the chat shows it inside of the call that runs the script. What
//! happens after the end of a script goes to the agent as a message.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Failure, Host, Slot};
use crate::{
    convert::{
        meta::{DURATION, TIME, add_meta},
        sink::InnerCall,
    },
    history::Script,
    pi::tools,
};

#[derive(Deserialize)]
pub struct Told {
    /// The relative paths of the call start here.
    folder: PathBuf,
    script: Script,
    call: Call,
}

/// Everything about the call until now, so a lost message does no harm. The tools are those of Pi.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Call {
    /// The part before the last slash is the same for all calls of a script.
    id: String,
    name: String,
    input: Value,
    status: Status,
    #[serde(default)]
    result: Value,
    started_at: String,
    duration_ms: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    InProgress,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Serialize)]
pub struct Shown {
    /// The call that runs the script.
    call: String,
}

pub async fn show(State(host): State<Arc<Host>>, Json(told): Json<Told>) -> Result<Json<Shown>, Failure> {
    let Told { folder, script, call } = told;
    let call = Arc::new(InnerCall { script, update: call.update(&folder) });
    for connection in host.agents().iter().filter_map(|slot| slot.connection_now()) {
        if let Some(parent) = connection.show_inner(call.clone()).await {
            return Ok(Json(Shown { call: parent }));
        }
    }
    // The agent tells its call at the same time as it runs it. After a restart of the host, it tells it only when
    // somebody opens the chat.
    Err(Failure { status: StatusCode::CONFLICT, message: "No open chat has the call of this script yet".to_owned() })
}

#[derive(Deserialize)]
pub struct Notice {
    /// Any script of the chat, such as the last one.
    script: Script,
    text: String,
}

/// Something happened after the end of a script, such as the end of its background command.
pub async fn give_notice(State(host): State<Arc<Host>>, Json(notice): Json<Notice>) -> Result<StatusCode, Failure> {
    let Notice { script, text } = notice;
    let text = format!("<circus from=\"Codemode\">{}</circus>", text.trim());
    for connection in host.agents().iter().filter_map(|slot| slot.connection_now()) {
        if connection.give_notice(script.clone(), text.clone()).await {
            return Ok(StatusCode::ACCEPTED);
        }
    }
    // A chat that sleeps stays asleep.
    Err(Failure { status: StatusCode::CONFLICT, message: "No open chat has the call of this script".to_owned() })
}

impl Call {
    fn update(&self, folder: &Path) -> Value {
        let mut update = tools::with_arguments(&self.id, &self.name, &self.input, folder);
        let rest = match self.status {
            Status::InProgress if self.result.is_null() => Value::Null,
            Status::InProgress => tools::with_output(&self.id, &self.result),
            Status::Completed | Status::Failed | Status::Cancelled => {
                let path = tools::file_path(&self.input, folder);
                tools::finished(&self.id, &self.result, self.status == Status::Failed, path.as_deref())
            }
        };
        for (name, value) in rest.as_object().into_iter().flatten() {
            update[name] = value.clone();
        }
        update["status"] = self.status.name().into();
        add_meta(&mut update, TIME, &self.started_at.as_str().into());
        add_meta(&mut update, DURATION, &self.duration_ms.into());
        update
    }
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}
