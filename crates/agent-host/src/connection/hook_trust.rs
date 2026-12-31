//! Codex asks for the trust of the user before it runs a hook. The user gives it for ours with the choice of a decision model,
//! see [crate::later].

use std::{collections::HashSet, sync::Mutex, time::Duration};

use anyhow::{Context, Result};
use serde_json::json;

use super::Connection;
use crate::{
    context::codex_home,
    later::{Entry, Hooks},
};

const LIMIT: Duration = Duration::from_secs(5);

/// The sessions whose agent knows the trust. One that opened earlier does not see an entry of another process.
#[derive(Default)]
pub struct HookTrust(Mutex<HashSet<String>>);

impl Connection {
    pub(super) async fn trust_hook(&self, session: &str) {
        let Some(hooks) = self.agent.hooks.as_ref().filter(|_| self.agent.id == "codex") else { return };
        let known = || self.hook_trust.0.lock().expect("no code panics while it holds the sessions");
        if known().contains(session) && hooks.codex.entry().is_some() {
            return;
        }
        match self.trust(hooks, session).await {
            Ok(()) => {
                known().insert(session.to_owned());
            }
            Err(error) => self.log.note(format!("Codex does not run the hook for the records: {error:#}")),
        }
    }

    async fn trust(&self, hooks: &Hooks, session: &str) -> Result<()> {
        // The hook is the same in each folder.
        let folder = codex_home();
        let listed = self.ask("_codex/hooks/list", json!({ "sessionId": session, "cwd": folder }), LIMIT).await?;
        let command = hooks.codex_command();
        let own =
            listed["hooks"].as_array().and_then(|all| all.iter().find(|hook| hook["command"] == command.as_str()));
        let own = own.context("it does not list the hook")?;
        let text =
            |name: &str| own[name].as_str().map(str::to_owned).with_context(|| format!("the hook has no {name}"));
        let entry = Entry { key: text("key")?, hash: text("currentHash")? };
        // First, so that a host that ends here still knows what to remove.
        hooks.codex.keep(&entry)?;
        if own["trustStatus"] != "trusted" {
            let trusted = json!([{ "key": entry.key, "currentHash": entry.hash }]);
            let params = json!({ "sessionId": session, "cwd": folder, "hooks": trusted });
            self.ask("_codex/hooks/trust", params, LIMIT).await?;
        }
        Ok(())
    }
}
