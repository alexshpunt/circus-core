//! The sessions that Pi stored on this machine.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use tokio::process::Command;

const SCRIPT: &str = include_str!("list-sessions.mjs");

/// The sessions of a folder, the newest first. `program` is the command that starts Pi.
pub async fn sessions(program: &str, folder: &Path) -> Result<Value> {
    let output = Command::new("node")
        .args(["--input-type=module", "--eval", SCRIPT, "--", program])
        .arg(folder)
        .kill_on_drop(true)
        .output()
        .await
        .context("run node")?;
    ensure!(
        output.status.success(),
        "Pi did not list its sessions: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    serde_json::from_slice(&output.stdout).context("read the list of the sessions")
}
