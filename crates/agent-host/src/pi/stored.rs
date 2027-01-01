//! The sessions that Pi stored on this machine.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use tokio::{
    fs::File,
    io::{AsyncBufReadExt, BufReader},
};

use crate::platform;

const SCRIPT: &str = concat!(include_str!("find-pi.mjs"), include_str!("list-sessions.mjs"));

/// The folder of the session in this file. Only its first line has it, and the file can have gigabytes.
pub async fn folder_of(file: &str) -> Result<PathBuf> {
    let mut first = String::new();
    BufReader::new(File::open(file).await?).read_line(&mut first).await?;
    let header: Header = serde_json::from_str(&first).context("read the header of the session")?;
    Ok(header.cwd)
}

#[derive(Deserialize)]
struct Header {
    cwd: PathBuf,
}

/// The sessions of a folder, the newest first. `program` is the command that starts Pi.
pub async fn sessions(program: &str, folder: &Path) -> Result<Value> {
    let output = platform::command("node")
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
