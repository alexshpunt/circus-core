//! Claude Code lets nobody call its own tools in a session. `claude mcp serve` offers them in a second process, and scripts
//! get the ones for the web from it. The others need the session, such as those for helpers and schedules, or codemode has
//! them already, so scripts do not get them.

use std::{path::Path, process::Stdio};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::time::timeout;

use super::CHECK_LIMIT;
use crate::{platform, process::Environment};

pub const WEB_TOOLS: [&str; 2] = ["WebFetch", "WebSearch"];
/// Has the server with the own tools of the agent for the scripts.
pub const AGENT_SERVER: &str = "CODEMODE_AGENT_SERVER";
/// A thorough search can take minutes, and the user can stop the script.
const CALL_LIMIT_MS: u32 = 3_600_000;

/// The Claude Code behind the `adapter`, so it has the same login and version as the chat.
pub fn server(adapter: &[String]) -> Result<Value> {
    let [program, arguments @ ..] = adapter else { bail!("Claude Code has no command") };
    let arguments: Vec<_> = arguments.iter().map(String::as_str).chain(["--cli", "mcp", "serve"]).collect();
    Ok(json!({
        "id": "agent",
        "name": "claude",
        "note": "WebSearch and WebFetch of Claude Code. Each gives JSON as text.",
        "on": true,
        "command": program,
        "args": arguments,
        "only_tools": WEB_TOOLS,
        "timeout": CALL_LIMIT_MS,
    }))
}

/// Fails if scripts cannot get the tools. An older codemode does not know the check, so it fails too.
pub async fn check(codemode: &Path, adapter: &[String], environment: &Environment, folder: &Path) -> Result<()> {
    let mut check = platform::command(codemode);
    check.arg("check-agent-server").current_dir(folder).env_clear().envs(environment);
    check.env(AGENT_SERVER, server(adapter)?.to_string());
    let output = timeout(CHECK_LIMIT, check.stdin(Stdio::null()).kill_on_drop(true).output());
    let output = output.await.context("the check did not end in time")?.context("run codemode")?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}
