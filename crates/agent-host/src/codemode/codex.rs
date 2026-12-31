//! Codex has a script tool of its own, `exec`, with the tools of Codex as functions. Codex lets another program run these
//! scripts, and codemode does so. For this, its adapter starts codemode in place of Codex, and codemode starts the real
//! Codex. So a script has the functions of codemode and the tools of Codex, and the model has one script tool.
//!
//! This way of Codex is under development. If the [check] of it fails, Codex gets codemode as a server and loses its own
//! tools by its settings. Its shell has a switch. Its tool that changes files has none: Codex offers it for each model
//! whose entry in the catalog of models names it. So Codex gets its own catalog again, without these names.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use tempfile::NamedTempFile;
use tokio::time::timeout;

use super::{CALLS_SOCKET, SERVER, merge};
use crate::{
    mcp::{self, Own, Reach},
    platform,
    process::Environment,
};

/// The adapter starts this program as Codex. Without it, the adapter has a Codex of its own.
pub const PROGRAM: &str = "CODEX_PATH";
/// Tells codemode the command of the real Codex.
pub const REAL_CODEX: &str = "CODEMODE_CODEX";
/// The check runs a whole turn, but only once for each version of Codex. It ends itself a little earlier.
const CHECK_LIMIT: Duration = Duration::from_secs(20);

/// The adapter takes only one path, without arguments.
pub fn write_launcher(folder: &Path, codemode: &Path) -> Result<PathBuf> {
    let launcher = folder.join("codex-codemode");
    let context = || format!("write {}", launcher.display());
    let program = codemode.to_str().with_context(context)?.replace('\'', r"'\''");
    fs::write(&launcher, format!("#!/bin/sh\nexec '{program}' codex \"$@\"\n")).with_context(context)?;
    platform::make_program(&launcher).with_context(context)?;
    Ok(launcher)
}

/// The real Codex behind the `adapter`. The user can choose another one.
pub fn command(adapter: &[String], environment: &Environment) -> Vec<String> {
    match environment.get(PROGRAM).filter(|path| !path.is_empty()) {
        Some(path) => vec![path.clone()],
        None => adapter.iter().cloned().chain(["cli".to_owned()]).collect(),
    }
}

/// Fails if codemode cannot run the scripts of this Codex.
pub async fn check(codemode: &Path, adapter: &[String], environment: &Environment) -> Result<()> {
    let mut check = platform::command(codemode);
    check.arg("check-codex").env_clear().envs(environment);
    check.env(REAL_CODEX, json!(command(adapter, environment)).to_string());
    let output = timeout(CHECK_LIMIT, check.stdin(Stdio::null()).kill_on_drop(true).output());
    let output = output.await.context("the check did not end in time")?.context("run codemode")?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

/// Codex does not start the `copies`.
pub fn without_copies(copies: &[Own]) -> Value {
    let switched_off = copies.iter().map(|own| {
        // Codex refuses an entry that has only the switch, and it does not read each file of a project.
        let entry = match &own.reach {
            Reach::Web { url, .. } => json!({ "enabled": false, "url": url }),
            Reach::Command { command, .. } => json!({ "enabled": false, "command": command }),
        };
        (own.name.clone(), entry)
    });
    json!({ "mcp_servers": switched_off.collect::<Map<_, _>>() })
}

/// Without its shell, Codex offers other tools only inside its own code mode, except the ones of these servers.
pub fn settings_with_server(models: &str, copies: &[Own]) -> Value {
    let mut settings = json!({
        "model_catalog_json": models,
        "features": {
            "shell_tool": false,
            "code_mode": { "enabled": true, "direct_only_tool_namespaces": [format!("mcp__{SERVER}")] },
        },
        "mcp_servers": {
            SERVER: {
                "default_tools_approval_mode": "approve",
                // Codex gives a server only the variables that it names.
                "env_vars": ["HC_TERMINAL_ID", "HC_SOCKET", "HC_SESSION", CALLS_SOCKET, mcp::SERVERS_FILE],
            },
        },
    });
    merge(&mut settings, &without_copies(copies));
    settings
}

/// Asks the Codex that will run, because another version can have other fields in its catalog.
pub async fn write_models(agent: &[String], environment: &Environment, file: &Path) -> Result<()> {
    let [program, arguments @ ..] = agent else { bail!("Codex has no command") };
    let mut ask = platform::command(program);
    ask.args(arguments).args(["cli", "debug", "models"]).env_clear().envs(environment);
    let output = ask.stdin(Stdio::null()).kill_on_drop(true).output().await.context("ask Codex for its models")?;
    if !output.status.success() {
        bail!("Codex did not tell its models: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    let models = without_patches(serde_json::from_slice(&output.stdout).context("read the models of Codex")?)?;
    // A session of Codex can read the file at any time.
    let folder = file.parent().context("the file of the models has no folder")?;
    let new = NamedTempFile::new_in(folder)?;
    fs::write(new.path(), models.to_string())?;
    new.persist(file).with_context(|| format!("write {}", file.display()))?;
    Ok(())
}

fn without_patches(mut catalog: Value) -> Result<Value> {
    let models = catalog["models"].as_array_mut().filter(|models| !models.is_empty());
    for model in models.context("Codex knows no models")? {
        model["apply_patch_tool_type"] = Value::Null;
    }
    Ok(catalog)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn the_launcher_hands_all_arguments_on() {
        let folder = tempfile::tempdir().unwrap();
        let launcher = write_launcher(folder.path(), Path::new("/bin/echo")).unwrap();
        // Another test can start a program just now and hold the new file open, so the system would refuse to start it.
        let mut run = std::process::Command::new("sh");
        let output = run.arg(launcher).args(["-c", "a = \"b c\"", "app-server"]).output().unwrap();
        assert_eq!(String::from_utf8(output.stdout).unwrap(), "codex -c a = \"b c\" app-server\n");
    }

    #[test]
    fn the_models_lose_only_their_tool_for_patches() {
        let model = |patch: Value| json!({ "slug": "luna", "tool_mode": "code", "apply_patch_tool_type": patch });
        let catalog = json!({ "models": [model(json!("freeform"))], "other": 1 });
        assert_eq!(without_patches(catalog).unwrap(), json!({ "models": [model(Value::Null)], "other": 1 }));
    }

    #[test]
    fn a_catalog_that_nobody_understands_is_an_error() {
        assert!(without_patches(json!({ "models": [] })).is_err());
        assert!(without_patches(json!({ "slugs": ["luna"] })).is_err());
    }
}
