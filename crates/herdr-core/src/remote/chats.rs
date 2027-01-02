//! Questions of chats that run on a machine, such as for their task. The computer whose list has the chat answers them, and
//! it dialed that machine. So a question goes back over the line that is already there, and nobody dials the computer.

use super::{Core, Machine, RpcError};
use crate::api::{AgentsAnswer, AgentsAskParams, AgentsAskResult, AgentsComputer};
use crate::remote::grant_key;
use crate::wire;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, body::Bytes, client::conn::http1};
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
    params["owners"] = json!(owners_on(core, machine));
    let AgentsAnswer { status, text } = call_host(core, "POST", "/afar", &params).await?;
    let wrong = |problem: String| RpcError::internal(format!("the agent host gave a wrong answer: {problem}"));
    if !(200..300).contains(&status) {
        return Err(wrong(format!("{status}: {text}")));
    }
    serde_json::from_str(&text).map_err(|error| wrong(error.to_string()))
}

/// The terminals here that started or claimed something on the machine. Their chats answer for it.
fn owners_on(core: &Core, machine: &Machine) -> Vec<String> {
    let st = core.lock();
    let Some(grant) = grant_key(st.network_id, machine) else { return Vec::new() };
    let live = st.reg.terminals.values().filter(|t| t.state != "finished" && t.afar.contains(&grant));
    live.map(|t| t.address.clone()).collect()
}

/// Asks the agent host of this machine.
pub async fn call_host(core: &Arc<Core>, method: &str, path: &str, body: &Value) -> Result<AgentsAnswer, RpcError> {
    let method = method.parse().map_err(|_| RpcError::invalid_params(format!("{method} is no method of HTTP")))?;
    let socket = crate::agents::start(core).await?.socket;
    request(&socket, method, path, body).await.map_err(|error| {
        let log = crate::agents::log(&core.paths);
        RpcError::new(
            "unavailable",
            format!("the agent host did not answer: {error}"),
            format!("see {}", log.display()),
        )
    })
}

async fn request(
    socket: &str,
    method: Method,
    path: &str,
    body: &Value,
) -> Result<AgentsAnswer, Box<dyn std::error::Error + Send + Sync>> {
    let stream = agent_host::platform::connect(socket.as_ref()).await?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(connection);
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(hyper::header::HOST, "circus")
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(body.to_string())))?;
    let response = sender.send_request(request).await?;
    let status = response.status().as_u16();
    let body = Limited::new(response.into_body(), LARGEST_ANSWER).collect().await?.to_bytes();
    Ok(AgentsAnswer { status, text: String::from_utf8_lossy(&body).into_owned() })
}
