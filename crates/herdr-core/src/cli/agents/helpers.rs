//! The commands for an agent that has helpers: other agents, each in a chat of its own.

use super::super::{Out, call, caller};
use super::lost;
use crate::paths::Paths;
use crate::rpc::RpcError;
use crate::terminals::parse_id;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::PathBuf;

/// Without this a copy goes on with the work of its original, which it remembers as its own.
const COPY: &str = "You are a helper now: a copy of the agent that wrote the conversation above. The original goes on with \
    its own work, so do not continue what it was doing. Do only this task, then end your turn with the result.\n\n\
    Your task: ";

#[derive(clap::Args)]
pub(in crate::cli) struct StartArgs {
    /// The task, as the first message.
    message: String,
    /// One of `hc agents profiles`: it sets the agent, the model and the effort. Your own options win.
    #[arg(long, value_name = "NAME")]
    profile: Option<String>,
    /// claude, codex, opencode or pi (default: the same as yours).
    #[arg(long)]
    agent: Option<String>,
    /// Let the helper start with your whole conversation.
    #[arg(long)]
    fork: bool,
    /// Its folder (default: this one).
    #[arg(long)]
    cwd: Option<PathBuf>,
    /// The model, or a part of its name that only one model has.
    #[arg(long)]
    model: Option<String>,
    /// How much it thinks, such as low or high.
    #[arg(long)]
    effort: Option<String>,
    /// Another option of the agent.
    #[arg(long = "set", value_name = "OPTION=VALUE", value_parser = option)]
    set: Vec<(String, String)>,
}

fn option(text: &str) -> Result<(String, String), String> {
    let (name, value) = text.split_once('=').ok_or("write it as OPTION=VALUE")?;
    Ok((name.to_owned(), value.to_owned()))
}

pub(in crate::cli) fn start(paths: &Paths, args: StartArgs) -> Result<Out, RpcError> {
    let here = std::env::current_dir().map_err(|error| {
        RpcError::new("unavailable", format!("cannot find this folder: {error}"), "name another one with --cwd")
    })?;
    let mut options: BTreeMap<_, _> = args.set.into_iter().collect();
    options.extend(args.effort.map(|effort| ("effort".to_owned(), effort)));
    let owner = own_agent(paths)?;
    let wanted = json!({
        "owner": owner,
        "profile": args.profile,
        "agent": args.agent,
        // Joining an absolute folder gives that folder.
        "folder": args.cwd.map_or_else(|| here.clone(), |folder| here.join(folder)),
        "fork": args.fork,
        "model": args.model,
        "options": options,
    });
    let host = call(paths, "agents.start", json!({}))?;
    let mut helper = post(host["socket"].as_str().unwrap_or_default(), "/helpers", &wanted)?;

    let terminal = helper["terminal"].as_str().unwrap_or_default().to_owned();
    let has_no_task = |error: RpcError| RpcError {
        message: format!("{terminal} runs, but did not get its task: {}", error.message),
        ..error
    };
    if let Some(owner) = &owner {
        let relation = json!({ "terminal": terminal, "owner": owner, "ends_with_owner": true });
        call(paths, "terminal.follow", relation).map_err(has_no_task)?;
    }
    // Typed in, so that the helper sees who writes. A prompt over the host is a message of the user.
    let instructions = helper.as_object_mut().and_then(|helper| helper.remove("instructions"));
    let task = match instructions.as_ref().and_then(Value::as_str) {
        Some(instructions) => format!("{instructions}\n\n{}", args.message),
        None => args.message,
    };
    let task = if args.fork { format!("{COPY}{task}") } else { task };
    let letter = json!({ "terminal": terminal, "text": task, "caller": caller() });
    let sent = call(paths, "terminal.send", letter).map_err(has_no_task)?;
    helper["followed"] = json!(owner.is_some());
    helper["sent"] = sent;

    let agent = helper["agent"].as_str().unwrap_or_default();
    let news = match owner {
        Some(_) => "Its stops come to you as messages: end your turn when you have nothing else to do",
        None => "Nobody follows it",
    };
    let fallback = helper["fallback_because"].as_str().map(|reason| format!(" This is the fallback: {reason}."));
    let human = format!("{terminal} works ({agent}).{} {news}.", fallback.unwrap_or_default());
    Ok(Out { human, json: helper })
}

pub(in crate::cli) fn profiles(paths: &Paths) -> Result<Out, RpcError> {
    let host = call(paths, "agents.start", json!({}))?;
    let profiles = exchange(host["socket"].as_str().unwrap_or_default(), "GET", "/profiles", "")?;
    let lines: Vec<_> = profiles.as_array().into_iter().flatten().map(about_profile).collect();
    let human = if lines.is_empty() {
        "There are no profiles. Your user adds them in Circus: Settings, Workflow.".to_owned()
    } else {
        lines.join("\n")
    };
    Ok(Out { human, json: json!({ "profiles": profiles }) })
}

fn about_profile(profile: &Value) -> String {
    let runs = |choice: &Value| {
        let parts = ["agent", "model", "effort"].map(|part| choice[part].as_str());
        parts.into_iter().flatten().collect::<Vec<_>>().join(", ")
    };
    let text = |part: &str| profile[part].as_str().unwrap_or_default();
    let fallback = &profile["fallback"];
    let fallback = if fallback.is_null() { String::new() } else { format!(" (or {})", runs(fallback)) };
    format!("{}: {}\n  {}{fallback}", text("name"), text("description"), runs(profile))
}

pub(in crate::cli) fn last(paths: &Paths, terminal: &str) -> Result<Out, RpcError> {
    // The whole record has only the beginning of the answer.
    let wanted = json!({ "terminal": terminal, "caller": caller(), "fields": ["address", "following"] });
    let found = call(paths, "terminal.get", wanted)?;
    let Some(answer) = found["following"]["stop"]["answer"].as_str() else {
        let hint = format!("see what it does with `hc read {terminal}`");
        return Err(RpcError::new("not_found", format!("{terminal} told no answer to its owner yet"), hint));
    };
    Ok(Out { human: answer.to_owned(), json: json!({ "terminal": found["address"], "answer": answer }) })
}

pub(in crate::cli) fn claim(paths: &Paths, terminal: &str) -> Result<Out, RpcError> {
    let Some(owner) = own_agent(paths)? else {
        let hint = "run it in the terminal or the chat of the agent that will be the owner";
        return Err(RpcError::new("invalid_params", "only an agent can follow another one", hint));
    };
    let json = call(paths, "terminal.follow", json!({ "terminal": terminal, "owner": owner }))?;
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
    let host = call(paths, "agents.start", json!({}))?;
    let wanted = json!({ "terminal": terminal, "owner": owner });
    let closed = post(host["socket"].as_str().unwrap_or_default(), "/helpers/closed", &wanted)?;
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

pub(in crate::cli) fn rename(paths: &Paths, title: &str) -> Result<Out, RpcError> {
    let Some(terminal) = own_agent(paths)? else {
        let hint = "an agent runs it in its own chat";
        return Err(RpcError::new("invalid_params", "only an agent can rename its chat", hint));
    };
    let host = call(paths, "agents.start", json!({}))?;
    let wanted = json!({ "terminal": terminal, "title": title });
    let json = post(host["socket"].as_str().unwrap_or_default(), "/titles", &wanted)?;
    Ok(Out { human: format!("Your chat is called {} now", json["title"].as_str().unwrap_or_default()), json })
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

fn post(socket: &str, path: &str, body: &Value) -> Result<Value, RpcError> {
    exchange(socket, "POST", path, &body.to_string())
}

/// Asks the agent host. It ends the connection after the answer.
fn exchange(socket: &str, method: &str, path: &str, body: &str) -> Result<Value, RpcError> {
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
        Some(status) if status.starts_with('4') => Err(RpcError::new("invalid_params", body, "see `hc agents --help`")),
        _ => Err(RpcError::new("unavailable", body, "")),
    }
}
