//! Codex without its own tools. Its shell has a switch. Its tool that changes files has none: Codex offers it for each
//! model whose entry in the catalog of models names it. So Codex gets its own catalog again, without these names.

use std::{fs, path::Path, process::Stdio};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tempfile::NamedTempFile;

use super::{CALLS_SOCKET, SERVER};
use crate::{
    mcp::{self, Own, Reach},
    platform,
    process::Environment,
};

/// Without its shell, Codex offers other tools only inside its own code mode, except the ones of these servers.
/// Codex does not start the `copies`.
pub fn settings(models: &str, copies: &[Own]) -> Value {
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
    for own in copies {
        // Codex refuses an entry that has only the switch, and it does not read each file of a project.
        settings["mcp_servers"][&own.name] = match &own.reach {
            Reach::Web { url, .. } => json!({ "enabled": false, "url": url }),
            Reach::Command { command, .. } => json!({ "enabled": false, "command": command }),
        };
    }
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
