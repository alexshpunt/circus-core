//! The commands for an agent that has helpers: other agents, each in a chat of its own.

use super::super::{Out, call, caller};
use super::lost;
use crate::paths::Paths;
use crate::rpc::RpcError;
use crate::terminals::parse_id;
use serde_json::{Value, json};
use std::io::{Read, Write};

pub(in crate::cli) fn last(paths: &Paths, terminal: &str) -> Result<Out, RpcError> {
    // The whole record has only the beginning of the answer.
    let wanted = json!({ "terminal": terminal, "caller": caller(), "fields": ["address", "following"] });
    let found = call(paths, "terminal.get", wanted)?;
    let Some(answer) = found["following"]["stop"]["answer"].as_str() else {
        let hint = format!("see what it does with `circus read {terminal}`");
        return Err(RpcError::new("not_found", format!("{terminal} told no answer to its owner yet"), hint));
    };
    Ok(Out { human: answer.to_owned(), json: json!({ "terminal": found["address"], "answer": answer }) })
}

pub(in crate::cli) fn claim(paths: &Paths, terminal: &str) -> Result<Out, RpcError> {
    let Some(owner) = own_agent(paths)? else {
        let hint = "run it in the terminal or the chat of the agent that will be the owner";
        return Err(RpcError::new("invalid_params", "only an agent can follow another one", hint));
    };
    let found = call(paths, "terminal.get", json!({ "terminal": terminal, "fields": ["address"] }))?;
    let address = found["address"].as_str().unwrap_or(terminal);
    let chat = match machine_of(address) {
        Some((machine, _)) => owner_on(paths, &owner, machine)?,
        None => Value::Null,
    };
    let wanted = json!({ "terminal": address, "owner": owner, "owner_chat": chat });
    let json = call(paths, "terminal.follow", wanted)?;
    Ok(Out { human: format!("{terminal} is your helper: its stops come to you as messages"), json })
}

pub(in crate::cli) fn release(paths: &Paths, terminal: &str) -> Result<Out, RpcError> {
    let json = call(paths, "terminal.follow", json!({ "terminal": terminal, "owner": null }))?;
    Ok(Out { human: format!("{terminal} has no owner now"), json })
}

pub(in crate::cli) fn close(paths: &Paths, terminal: &str) -> Result<Out, RpcError> {
    let Some(owner) = own_agent(paths)? else {
        let hint = "run it in the terminal or the chat of the agent that started the helper";
        return Err(RpcError::new("invalid_params", "only an agent can close its helper", hint));
    };
    // A helper that ended has no terminal, but its chat is still there.
    let terminal = match call(paths, "terminal.get", json!({ "terminal": terminal, "fields": ["address"] })) {
        Err(error) if error.kind == "not_found" => terminal.to_owned(),
        found => found?["address"].as_str().unwrap_or(terminal).to_owned(),
    };
    let closed = match machine_of(&terminal) {
        Some((machine, there)) => {
            let wanted = json!({ "terminal": there, "owner_chat": owner_on(paths, &owner, machine)? });
            let mut closed = ask_host_on(paths, machine, "/helpers/closed", &wanted)?;
            for helper in closed.as_array_mut().into_iter().flatten() {
                helper["terminal"] = format!("{machine}/{}", helper["terminal"].as_str().unwrap_or_default()).into();
            }
            closed
        }
        None => ask_host(paths, "POST", "/helpers/closed", Some(&json!({ "terminal": terminal, "owner": owner })))?,
    };
    let under = closed.as_array().map_or(0, Vec::len).saturating_sub(1);
    let human = match under {
        0 => format!("{terminal} is closed"),
        1 => format!("{terminal} and the helper under it are closed"),
        _ => format!("{terminal} and the {under} helpers under it are closed"),
    };
    Ok(Out { human, json: json!({ "closed": closed }) })
}

pub(in crate::cli) fn give_back(paths: &Paths, terminal: &str) -> Result<Out, RpcError> {
    let json = call(paths, "terminal.stopped", json!({ "terminal": terminal, "with_user": false }))?;
    Ok(Out { human: format!("{terminal} works for its owner again"), json })
}

/// The machine of a terminal that is not here, and its address there.
fn machine_of(address: &str) -> Option<(&str, &str)> {
    address.split_once('/')
}

/// The chat of the agent here that has helpers on the machine. The windows look for them there from now on.
fn owner_on(paths: &Paths, owner: &str, machine: &str) -> Result<Value, RpcError> {
    ask_host(paths, "POST", "/helpers/afar", Some(&json!({ "owner": owner, "machine": machine })))
}

fn ask_host_on(paths: &Paths, machine: &str, path: &str, body: &Value) -> Result<Value, RpcError> {
    let wanted = json!({ "on": machine, "method": "POST", "path": path, "body": body });
    let answer = call(paths, "agents.call", wanted)?;
    let text = answer["text"].as_str().unwrap_or_default();
    match answer["status"].as_u64() {
        Some(200) => serde_json::from_str(text).map_err(lost),
        status => {
            let is_wrong = status.is_some_and(|status| (400..500).contains(&status));
            Err(refused(is_wrong, &format!("{machine}: {text}")))
        }
    }
}

fn refused(is_wrong: bool, text: &str) -> RpcError {
    if is_wrong {
        RpcError::new("invalid_params", text, "see `circus agents --help`")
    } else {
        RpcError::new("unavailable", text, "")
    }
}

/// The agent that runs this command. A person at a shell needs no messages about a helper.
fn own_agent(paths: &Paths) -> Result<Option<String>, RpcError> {
    let mut next = std::env::var("HC_TERMINAL_ID").ok();
    // An agent can run its commands in terminals of their own, below its terminal.
    for _ in 0..crate::notes::MAX_DEPTH {
        let Some(terminal) = next else { break };
        let found = match call(paths, "terminal.get", json!({ "terminal": terminal })) {
            Err(error) if error.kind == "not_found" => break,
            found => found?,
        };
        if !found["status"].is_null() {
            return Ok(Some(terminal));
        }
        // An agent on another machine cannot own a helper on this one.
        next = found["parent"].as_str().filter(|parent| parse_id(parent).is_some()).map(str::to_owned);
    }
    Ok(None)
}

/// Asks the agent host, and starts it if needed. It ends the connection after the answer.
pub(in crate::cli) fn ask_host(
    paths: &Paths,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, RpcError> {
    let host = call(paths, "agents.start", json!({}))?;
    let socket = host["socket"].as_str().unwrap_or_default();
    let body = body.map(Value::to_string).unwrap_or_default();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nhost: circus\r\nconnection: close\r\n\
        content-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut host = crate::platform::connect(std::path::Path::new(socket)).map_err(lost)?;
    host.write_all(request.as_bytes()).map_err(lost)?;
    let mut answer = String::new();
    host.read_to_string(&mut answer).map_err(lost)?;

    let (head, body) = answer.split_once("\r\n\r\n").ok_or_else(|| lost("it gave no answer"))?;
    match head.split_whitespace().nth(1) {
        Some("200") => serde_json::from_str(body).map_err(lost),
        status => Err(refused(status.is_some_and(|status| status.starts_with('4')), body)),
    }
}
