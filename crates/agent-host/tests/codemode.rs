//! Agents that work with codemode in place of their own tools.
#![cfg(target_os = "linux")]

mod common;

use std::{fs, os::unix::fs::PermissionsExt, sync::Arc};

use agent_host::{
    agents::{AgentSpec, Protocol},
    codemode::Places,
    journal::Journal,
    mcp::{Homes, Servers},
    summaries::Settings,
};
use serde_json::{Value, json};

use common::{
    Run,
    hosts::{Folder, Hosts},
    update,
};

const WORKS: &str = "#!/bin/sh\n[ \"$1\" = check ]\n";
const BROKEN: &str = "#!/bin/sh\necho 'no library' >&2\nexit 1\n";

/// Claude Code with a program that stands in for codemode.
fn agent(hosts: &Hosts, folder: &Folder, program: &str) -> AgentSpec {
    let path = folder.0.join("codemode");
    fs::write(&path, program).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    let journal = Arc::new(Journal::create(&folder.0.join("journal")).unwrap());
    let servers = Servers::new(&folder.0, path.clone(), Homes::in_home(&folder.0), journal);
    let places = Places {
        program: path,
        calls: "/calls.sock".into(),
        opencode_plugin: "/plugin".into(),
        codex_models: "/models.json".into(),
        codex_launcher: "/launcher".into(),
        servers: Arc::new(servers),
    };
    AgentSpec { id: "claude".to_owned(), ..hosts.agent() }.with_codemode(&places)
}

fn turn_on(run: &Run) {
    run.settings.set(Settings { codemode_agents: vec!["claude".to_owned()], ..Settings::default() }).unwrap();
}

async fn open(run: &Run, id: u64, folder: &Folder) -> String {
    let opened = run.request(id, "session/new", json!({ "cwd": folder.0, "mcpServers": [] })).await;
    opened["sessionId"].as_str().unwrap().to_owned()
}

/// What the agent got to open its sessions, in the order of the requests.
fn openings(folder: &Folder) -> Vec<Value> {
    let text = fs::read_to_string(folder.0.join("openings")).unwrap();
    text.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
}

fn has_codemode(opening: &Value) -> bool {
    let command = &opening["params"]["mcpServers"][0]["command"];
    let is_there = command.as_str().is_some_and(|command| command.ends_with("/codemode"));
    assert_eq!(is_there, opening["calls"] == "/calls.sock");
    assert_eq!(is_there, opening["params"]["_meta"]["claudeCode"]["options"]["disallowedTools"].is_array());
    is_there
}

fn notices(run: &Run) -> Vec<Value> {
    let records = run.records();
    records.iter().map(update).filter(|update| update["sessionUpdate"] == "notice").cloned().collect()
}

#[tokio::test]
async fn an_agent_has_its_own_tools_until_the_user_turns_codemode_on() {
    let (hosts, folder) = (Hosts::new("cm-off", Protocol::AcpV2, "fake-codex.mjs"), Folder::new("cm-off"));
    let run = Run::start_agent("cm-off", agent(&hosts, &folder, WORKS)).await;
    open(&run, 1, &folder).await;
    turn_on(&run);
    open(&run, 2, &folder).await;
    assert_eq!(openings(&folder).iter().map(has_codemode).collect::<Vec<_>>(), [false, true]);
    assert_eq!(notices(&run), Vec::<Value>::new());
    run.agent.stop().await;
}

/// Other servers in a later request would start the session of Claude Code again, in the middle of its work.
#[tokio::test]
async fn a_running_agent_gets_the_same_tools_with_each_opening_also_from_the_next_host() {
    let (hosts, folder) = (Hosts::new("cm-kept", Protocol::AcpV2, "fake-codex.mjs"), Folder::new("cm-kept"));
    let first = Run::start_agent("cm-kept-1", agent(&hosts, &folder, WORKS)).await;
    turn_on(&first);
    let session = open(&first, 1, &folder).await;
    let params = json!({ "sessionId": session, "cwd": folder.0, "mcpServers": [] });
    first.request(2, "session/resume", params.clone()).await;
    first.agent.leave().await;

    // Neither a change of the settings nor a broken program counts for an agent that runs.
    let second = Run::start_agent("cm-kept-2", agent(&hosts, &folder, BROKEN)).await;
    second.request(2, "session/resume", params).await;
    let openings = openings(&folder);
    assert_eq!(openings.len(), 3);
    assert!(openings.iter().all(has_codemode), "{openings:#?}");
    second.agent.stop().await;
}

/// The list of servers and the settings of the agent have the same server under two names.
#[tokio::test]
async fn an_agent_does_not_get_its_own_copy_of_a_server_that_scripts_have() {
    let (hosts, folder) = (Hosts::new("cm-copy", Protocol::AcpV2, "fake-codex.mjs"), Folder::new("cm-copy"));
    let own = json!({ "mcpServers": { "My Docs": { "command": "docs" }, "other": { "command": "other" } } });
    fs::write(folder.0.join(".claude.json"), own.to_string()).unwrap();
    let list = json!({ "version": 1, "servers": [{ "id": "1", "name": "docs", "on": true, "command": "docs" }] });
    fs::create_dir_all(folder.0.join("mcp")).unwrap();
    fs::write(folder.0.join("mcp/servers.json"), list.to_string()).unwrap();
    let run = Run::start_agent("cm-copy", agent(&hosts, &folder, WORKS)).await;
    turn_on(&run);
    open(&run, 1, &folder).await;
    let hidden = &openings(&folder)[0]["params"]["_meta"]["claudeCode"]["options"]["disallowedTools"];
    let hidden: Vec<_> = hidden.as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(hidden.contains(&"mcp__My_Docs"), "{hidden:?}");
    assert!(!hidden.contains(&"mcp__other"));
    run.agent.stop().await;
}

#[tokio::test]
async fn an_agent_keeps_its_own_tools_and_tells_why_if_codemode_does_not_work() {
    let (hosts, folder) = (Hosts::new("cm-broken", Protocol::AcpV2, "fake-codex.mjs"), Folder::new("cm-broken"));
    let run = Run::start_agent("cm-broken", agent(&hosts, &folder, BROKEN)).await;
    turn_on(&run);
    open(&run, 1, &folder).await;
    let told = run.wait_for(|record| update(record)["sessionUpdate"] == "notice").await;
    assert!(update(&told)["description"].as_str().unwrap().contains("no library"));
    assert!(!has_codemode(&openings(&folder)[0]));
    run.agent.stop().await;
}
