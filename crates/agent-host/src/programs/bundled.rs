//! The agent inside an adapter. The chats run this one and not the program of the user, so its version can differ.

use std::{fs, path::Path};

use serde_json::Value;

use super::{Program, Programs};
use crate::platform;

impl Programs {
    /// The version that the chats of this agent use. `None` for an agent without an adapter, or before its install.
    pub fn bundled_version(&self, agent: &str) -> Option<String> {
        let adapter = Program::adapter_of(agent)?;
        match platform::find_program(adapter.name()) {
            Some(program) => version_beside(&program, adapter),
            None => version_in(&self.folder.join(adapter.package_folder()?), adapter),
        }
    }
}

/// Looks for the package as Node.js does: in `node_modules` of each folder above the program.
fn version_beside(program: &Path, adapter: Program) -> Option<String> {
    // On Windows npm puts a script for cmd beside its node_modules, and on other systems a link into it.
    let of_script = program.parent()?.join("node_modules/@agentclientprotocol").join(adapter.name());
    let program = program.canonicalize().ok()?;
    version_in(&of_script, adapter)
        .or_else(|| program.ancestors().skip(1).find_map(|folder| version_in(folder, adapter)))
}

fn version_in(folder: &Path, adapter: Program) -> Option<String> {
    let (package, field) = match adapter {
        Program::ClaudeAdapter => ("@anthropic-ai/claude-agent-sdk", "claudeCodeVersion"),
        Program::CodexAdapter => ("@openai/codex", "version"),
        _ => return None,
    };
    let text = fs::read(folder.join("node_modules").join(package).join("package.json")).ok()?;
    serde_json::from_slice::<Value>(&text).ok()?[field].as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::programs::System;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn finds_the_agent_inside_of_the_adapter() {
        let folder = TempDir::new().unwrap();
        let modules = folder.path().join("node_modules");
        let program = modules.join("@agentclientprotocol/codex-acp/dist/index.js");
        write(&program, "");
        assert_eq!(version_beside(&program, Program::CodexAdapter), None);

        write(&modules.join("@openai/codex/package.json"), r#"{"version":"0.180.0"}"#);
        assert_eq!(version_beside(&program, Program::CodexAdapter).as_deref(), Some("0.180.0"));

        // The packages of the adapter itself come first, also from the script of npm on Windows.
        let inner = modules.join("@agentclientprotocol/codex-acp/node_modules/@openai/codex/package.json");
        write(&inner, r#"{"version":"0.181.0"}"#);
        let script = folder.path().join("codex-acp.cmd");
        write(&script, "");
        for program in [program, script] {
            assert_eq!(version_beside(&program, Program::CodexAdapter).as_deref(), Some("0.181.0"));
        }
    }

    #[test]
    fn knows_the_agent_of_its_own_adapter() {
        let folder = TempDir::new().unwrap();
        let programs = Programs::new(folder.path(), System::Other);
        if platform::find_program(Program::ClaudeAdapter.name()).is_some() {
            return;
        }
        assert_eq!(programs.bundled_version("claude"), None);
        let own = programs.folder.join(Program::ClaudeAdapter.package_folder().unwrap());
        write(
            &own.join("node_modules/@anthropic-ai/claude-agent-sdk/package.json"),
            r#"{"claudeCodeVersion":"2.1.355"}"#,
        );
        assert_eq!(programs.bundled_version("claude").as_deref(), Some("2.1.355"));
        assert_eq!(programs.bundled_version("pi"), None);
    }
}
