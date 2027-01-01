//! The requests to Linear. They go through `circus linear`, so the account is the one that the user selected.

use std::{
    env,
    fmt::{self, Display, Formatter},
    io::Write,
    path::PathBuf,
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::{sync::Mutex, time::timeout};

use crate::{platform, process::agent_environment};

const LIMIT: Duration = Duration::from_secs(120);
/// With this code Linear says no to all requests of the next minutes, and not to this one.
const RATE_LIMITED: &str = "RATELIMITED";

pub struct Linear {
    /// The program behind `circus linear`.
    command: PathBuf,
    /// One round at a time.
    pub(super) round: Mutex<()>,
}

/// Whose Linear it is.
#[derive(Clone, Debug)]
pub struct Account {
    /// The user can select an account for the repository in this folder.
    pub folder: PathBuf,
    /// Linear answers only if the account belongs to it. A change needs it.
    pub workspace: Option<String>,
}

pub struct Answer<T> {
    pub workspace: String,
    pub data: T,
}

/// Linear read the request and does not accept it. Every other error can go away by itself.
#[derive(Debug)]
pub struct Declined(pub String);

impl Display for Declined {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Declined {}

#[derive(Deserialize)]
struct Output {
    graphql: Option<GraphQl>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct GraphQl {
    ok: bool,
    #[serde(default)]
    workspace: String,
    data: Option<Value>,
    #[serde(default)]
    errors: Vec<Problem>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct Problem {
    message: String,
    #[serde(default)]
    extensions: Value,
}

impl Linear {
    pub fn new(command: PathBuf) -> Self {
        Self { command, round: Mutex::new(()) }
    }

    pub async fn ask<T: DeserializeOwned>(
        &self,
        account: &Account,
        query: &str,
        variables: Value,
    ) -> Result<Answer<T>> {
        if !self.command.is_file() {
            bail!("`circus linear` is not installed yet");
        }
        let mut request = tempfile::NamedTempFile::new().context("write the request")?;
        write!(request, "{}", json!({ "query": query, "variables": variables })).context("write the request")?;
        // On Windows it is a script for Node.js.
        let mut command = if self.command.extension().is_some_and(|ending| ending == "mjs") {
            let mut node = platform::command("node");
            node.arg(&self.command);
            node
        } else {
            platform::command(&self.command)
        };
        command.args(["api", "graphql", "--input-file"]).arg(request.path());
        if let Some(workspace) = &account.workspace {
            command.args(["--workspace", workspace]);
        }
        // The folder can be gone since the user connected the project.
        let home = env::home_dir().context("find the home of the user")?;
        let folder = if account.folder.is_dir() { &account.folder } else { &home };
        command.current_dir(folder).env_clear().envs(agent_environment()).kill_on_drop(true);
        let output = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
        let output = output.context("start `circus linear`")?.wait_with_output();
        let output = timeout(LIMIT, output).await.context("Linear did not answer in time")??;
        let Ok(answer) = serde_json::from_slice::<Output>(&output.stdout) else {
            let text = [&output.stdout[..], &output.stderr[..]].concat();
            bail!("`circus linear` failed: {}", String::from_utf8_lossy(&text).trim());
        };
        let Some(answer) = answer.graphql else {
            bail!("`circus linear` failed: {}", answer.error.unwrap_or_default());
        };
        match answer {
            GraphQl { ok: true, workspace, data: Some(data), .. } => {
                Ok(Answer { workspace, data: serde_json::from_value(data).context("read the answer of Linear")? })
            }
            GraphQl { errors, error, .. } => Err(failure(errors, error)),
        }
    }
}

fn failure(problems: Vec<Problem>, error: Option<String>) -> anyhow::Error {
    let is_for_all = problems.is_empty() || problems.iter().any(|problem| problem.extensions["code"] == RATE_LIMITED);
    let texts: Vec<_> = problems.into_iter().map(|problem| problem.message).collect();
    if is_for_all {
        return anyhow!("Linear: {}", texts.into_iter().chain(error).collect::<Vec<_>>().join(". "));
    }
    Declined(texts.join(". ")).into()
}
