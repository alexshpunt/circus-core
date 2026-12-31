//! The commands of codemode for one server. It prints one JSON object on each line.

use std::{env, path::PathBuf, process::Stdio};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    process::Child,
};

use crate::{platform, process::agent_environment};

/// The variable with the path of the list, also for the program inside an agent.
pub const SERVERS_FILE: &str = "CODEMODE_MCP_SERVERS";
/// The reason stands in one line of the settings.
const LONGEST_REASON: usize = 500;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// It can do more than read.
    #[serde(default)]
    pub changes: bool,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Outcome {
    Ready {
        tools: Vec<Tool>,
        #[serde(default)]
        login: bool,
        account: Option<String>,
    },
    Login {
        reason: Option<String>,
    },
    Failed {
        reason: String,
    },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Line {
    Page { url: String },
    Outcome(Outcome),
}

pub struct Program {
    path: PathBuf,
    servers: PathBuf,
}

/// Asks the program to end, with everything that it started. It must leave no half login, so it is not killed.
struct Group(Child);

impl Drop for Group {
    fn drop(&mut self) {
        // Without an ID the program is over, and another one can have it.
        if let Some(id) = self.0.id() {
            platform::end_group(id);
        }
    }
}

impl Program {
    pub fn new(path: PathBuf, servers: PathBuf) -> Self {
        Self { path, servers }
    }

    pub async fn check(&self, id: &str) -> Result<Outcome> {
        self.ask("check", id, |_| {}).await?.context("codemode did not tell the state of the server")
    }

    /// Waits for the user. `show` gets the page for the browser.
    pub async fn login(&self, id: &str, show: impl Fn(String)) -> Result<Outcome> {
        self.ask("login", id, show).await?.context("codemode did not tell the end of the login")
    }

    pub async fn logout(&self, id: &str) -> Result<()> {
        self.ask("logout", id, |_| {}).await.map(|_| ())
    }

    async fn ask(&self, what: &str, id: &str, show: impl Fn(String)) -> Result<Option<Outcome>> {
        if !platform::is_program(&self.path) {
            bail!("codemode is not installed yet");
        }
        let mut command = platform::command(&self.path);
        // The servers need the same programs as in a chat.
        command.args(["mcp-servers", what, id]).env_clear().envs(agent_environment()).env(SERVERS_FILE, &self.servers);
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        if let Some(home) = env::home_dir() {
            command.current_dir(home);
        }
        let mut group = Group(platform::separate(&mut command).spawn().context("run codemode")?);
        let stdout = group.0.stdout.take().expect("the output is a pipe");
        let mut stderr = group.0.stderr.take().expect("the error output is a pipe");
        let read = async {
            let mut outcome = None;
            let mut lines = BufReader::new(stdout).lines();
            while let Some(line) = lines.next_line().await? {
                // The error of the parser could repeat a secret.
                match serde_json::from_str(&line).ok() {
                    Some(Line::Page { url }) => show(url),
                    Some(Line::Outcome(told)) => outcome = Some(told),
                    // The answer to a logout.
                    None => {}
                }
            }
            anyhow::Ok(outcome)
        };
        let mut errors = Vec::new();
        let (outcome, told) = tokio::join!(read, stderr.read_to_end(&mut errors));
        told?;
        let status = group.0.wait().await?;
        if !status.success() {
            let errors = String::from_utf8_lossy(&errors);
            let errors: String = errors.trim().chars().take(LONGEST_REASON).collect();
            bail!("codemode ended with {status}: {errors}");
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_of_the_program() {
        let read = |line: &str| match serde_json::from_str(line).unwrap() {
            Line::Outcome(outcome) => outcome,
            Line::Page { url } => panic!("a page: {url}"),
        };
        let tool = Tool { name: "search".to_owned(), description: String::new(), changes: false };
        let ready = r#"{"state":"ready","tools":[{"name":"search"}],"login":true,"account":null}"#;
        assert_eq!(read(ready), Outcome::Ready { tools: vec![tool], login: true, account: None });
        assert_eq!(read(r#"{"state":"login"}"#), Outcome::Login { reason: None });
    }
}
