//! Questions of chats that run on a machine, such as for their task. The computer whose list has the chat answers them, and
//! it dialed that machine. So a question goes back over the line that is already there, and nobody dials the computer.

use super::{Core, Machine, RpcError};
use crate::api::{AgentsAnswer, AgentsAskParams, AgentsAskResult, AgentsComputer};
use crate::wire;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Request, body::Bytes, client::conn::http1};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;

/// What a computer hears from a machine that it dialed.
pub(super) const ANSWER: &str = "agents.answer";

/// A computer that is asleep keeps its line for a while. It holds up only the questions that no other one answers.
const LOOK_LIMIT: Duration = Duration::from_secs(10);
const ANSWER_LIMIT: Duration = Duration::from_secs(120);
/// The answer travels as a text in JSON, which at most doubles it.
const LARGEST_ANSWER: usize = wire::MAX_PAYLOAD / 2 - 1024;

/// First finds the computer that has the chat and only then asks it. So a change is made once, and a computer that does
/// not reply to the first question certainly changed nothing.
pub async fn ask(core: &Core, params: AgentsAskParams) -> Result<AgentsAskResult, RpcError> {
    let looks: Vec<_> = {
        let st = core.lock();
        let line = |id: &String| st.peer_lines.get(id).map(|(_, line)| line.clone());
        st.peers.iter().map(|(id, peer)| (peer.name.clone(), line(id))).collect()
    };
    let mut looking = JoinSet::new();
    for (name, line) in looks {
        let chats = json!({"chats": params.chats});
        looking.spawn(async move {
            let problem = match &line {
                None => Some("is not connected".to_owned()),
                Some(line) => match line.call(&name, ANSWER, chats, LOOK_LIMIT).await {
                    Ok(answer) if !answer.is_null() => return Ok((name, line.clone())),
                    Ok(_) => None,
                    Err(error) if error.kind == "denied" => Some("needs an update of Circus".to_owned()),
                    Err(error) => Some(format!("does not answer: {}", error.message)),
                },
            };
            Err(AgentsComputer { name, problem })
        });
    }
    let mut computers = Vec::new();
    while let Some(look) = looking.join_next().await {
        match look.map_err(|error| RpcError::internal(error.to_string()))? {
            Ok((name, line)) => {
                let answer = match line.call(&name, ANSWER, json!(params), ANSWER_LIMIT).await {
                    Ok(answer) => serde_json::from_value(answer)
                        .map_err(|error| RpcError::internal(format!("{name} gave a wrong answer: {error}")))?,
                    // The change can be made there, so nobody else may answer.
                    Err(error) => {
                        Some(AgentsAnswer { status: 503, text: format!("{}: {}", error.message, error.hint) })
                    }
                };
                return Ok(AgentsAskResult { answer, computers });
            }
            Err(computer) => computers.push(computer),
        }
    }
    Ok(AgentsAskResult { answer: None, computers })
}

/// The own host knows the chats. A chat on the machine can only name itself, and the name of the machine comes from the
/// line. A machine without the right to reach this computer gets nothing.
pub(super) async fn answer(
    core: &Arc<Core>,
    machine: &Machine,
    restricted: bool,
    mut params: Value,
) -> Result<Value, RpcError> {
    if restricted || !crate::agents::is_used(core) {
        return Ok(Value::Null);
    }
    params["machine"] = machine.name.as_str().into();
    let socket = crate::agents::start(core).await?.socket;
    post(&socket, "/afar", &params).await.map_err(|error| {
        let log = crate::agents::log(&core.paths);
        RpcError::new(
            "unavailable",
            format!("the agent host did not answer: {error}"),
            format!("see {}", log.display()),
        )
    })
}

async fn post(socket: &str, path: &str, body: &Value) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
    let stream = agent_host::platform::connect(socket.as_ref()).await?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(connection);
    let request = Request::post(path)
        .header(hyper::header::HOST, "circus")
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(body.to_string())))?;
    let response = sender.send_request(request).await?;
    let status = response.status();
    let body = Limited::new(response.into_body(), LARGEST_ANSWER).collect().await?.to_bytes();
    if !status.is_success() {
        return Err(format!("{status}: {}", String::from_utf8_lossy(&body)).into());
    }
    Ok(serde_json::from_slice(&body)?)
}
