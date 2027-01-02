//! The first words with an agent: whether it answers at all, and which version of ACP it speaks.

use std::{env, time::Duration};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::{sync::mpsc, time::timeout};

use super::Registration;
use crate::{
    acp_v1,
    agents::Protocol,
    json_line,
    process::{LineProcess, Output, agent_environment},
};

/// The first start of an agent can download it, and Windows checks each new program.
const LIMIT: Duration = Duration::from_secs(120);
/// The last lines of its errors, for the user.
const LAST_ERRORS: usize = 5;

/// What the agent tells about itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Hello {
    pub protocol: Protocol,
    /// The name and the version of the agent, if it tells them.
    pub agent: Option<String>,
    pub version: Option<String>,
}

/// Starts the agent only to ask it. Almost all agents answer a version that they do not know with their own one. Only after
/// a failure the older version gets a try, in a process of its own.
pub async fn ask(registration: &Registration) -> Result<Hello> {
    let info = json!({ "name": env!("CARGO_PKG_NAME"), "title": "Circus", "version": env!("CARGO_PKG_VERSION") });
    let hello = json!({ "protocolVersion": 2, "info": info, "capabilities": {} });
    match ask_with(registration, &hello).await {
        Ok(hello) => Ok(hello),
        Err(error) => ask_with(registration, &acp_v1::initialize(&hello)).await.map_err(|_| error),
    }
}

async fn ask_with(registration: &Registration, params: &Value) -> Result<Hello> {
    let environment = agent_environment().into_iter().chain(registration.env.clone()).collect();
    let (sender, mut output) = mpsc::unbounded_channel();
    let process = LineProcess::spawn_in(&environment, &registration.command, Some(&env::temp_dir()), sender)?;
    let request = json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": params });
    process.write_line(request.to_string())?;

    let mut errors = Vec::new();
    let answer = timeout(LIMIT, read_answer(&mut output, &mut errors)).await;
    process.stop().await;
    let answer = match answer {
        Ok(Some(answer)) => answer,
        other => {
            let what = if other.is_ok() { "ended before it answered" } else { "did not answer" };
            let last = errors.split_off(errors.len().saturating_sub(LAST_ERRORS)).join("\n");
            bail!("{} {what} as an ACP agent. {last}", registration.name);
        }
    };
    if let Some(error) = answer.get("error") {
        bail!("{} refused the start: {}", registration.name, error["message"].as_str().unwrap_or("no reason"));
    }
    let result = &answer["result"];
    let protocol = match result["protocolVersion"].as_u64().context("the agent tells no version of ACP")? {
        // Some agents repeat the version of the client and go on in the older one.
        2 if result["capabilities"].is_object() => Protocol::AcpV2,
        0..=2 => Protocol::AcpV1,
        other => bail!("{} speaks ACP version {other}, and Circus knows 1 and 2", registration.name),
    };
    let info = if result["info"].is_object() { &result["info"] } else { &result["agentInfo"] };
    let text = |name: &str| info[name].as_str().map(str::to_owned);
    Ok(Hello { protocol, agent: text("title").or_else(|| text("name")), version: text("version") })
}

/// Nothing if the process ends first. Some agents print other lines before they answer.
async fn read_answer(output: &mut mpsc::UnboundedReceiver<Output>, errors: &mut Vec<String>) -> Option<Value> {
    while let Some(output) = output.recv().await {
        match output {
            Output::Line(line) => {
                let Ok(message) = json_line::parse(&line) else {
                    errors.push(line);
                    continue;
                };
                if message["id"] == 0 && message["method"].is_null() {
                    return Some(message);
                }
            }
            Output::ErrorLine(line) => errors.push(line),
            Output::Exited(_) => return None,
            _ => {}
        }
    }
    None
}
