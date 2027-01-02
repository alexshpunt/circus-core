//! The commands of Circus Core that the host and the keepers need.

use std::{collections::HashMap, path::Path, process::Stdio, time::Duration};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::{
    io::AsyncWriteExt,
    process::{Child, Command},
};

use crate::{list::Chat, platform, terminal::Stop};

const LABEL: &str = "circus";
const OUTPUT_LINES: &str = "1000";
/// An agent without work sleeps after this time.
const REST: Duration = Duration::from_mins(10);
/// The core takes no time for never.
const NEVER: Duration = Duration::ZERO;

/// The command line of Circus Core.
#[derive(Clone, Debug)]
pub struct Core(String);

impl Core {
    pub fn new(command: String) -> Self {
        Self(command)
    }

    pub fn command(&self) -> &str {
        &self.0
    }

    /// Starts the command in a terminal of its own. The terminal goes away when the command ends by itself. After
    /// [`Self::recover_with`], it can sleep and restart.
    pub async fn run(&self, label: &str, folder: &Path, command: &[String]) -> Result<()> {
        let mut run = self.start(&["run", "--bg", "--no-parent", "--no-notify", "--rm"]);
        run.args(["--label", &format!("{LABEL}={label}"), "--cwd"]).arg(folder).arg("--").args(command);
        answer(run).await?;
        Ok(())
    }

    /// Starts the shell of the user with the label. The core brings it back after a crash and after a restart of the
    /// machine, with the same `environment`, which has the variables on top of those of the core.
    pub async fn run_shell(
        &self,
        (name, value): (&str, &str),
        folder: &Path,
        environment: &HashMap<&str, String>,
    ) -> Result<()> {
        // The command `run` takes no variables.
        let wanted = json!({
            "labels": { name: value }, "cwd": folder, "env": environment,
            "no_parent": true, "no_notify": true, "keep": true,
        });
        let started = self.ask("terminal.run", &wanted).await?;
        let address = started["address"].as_str().context("the new terminal has no address")?;
        // An agent that the user starts in it does not tell its background work.
        self.sleep_after(address, NEVER).await
    }

    /// Runs the command once in a terminal with the label. The terminal stays with the output.
    pub async fn run_once(&self, (name, value): (&str, &str), folder: &Path, command: &[String]) -> Result<()> {
        let mut run = self.start(&["run", "--bg", "--no-parent", "--no-notify"]);
        run.args(["--label", &format!("{name}={value}"), "--cwd"]).arg(folder).arg("--").args(command);
        answer(run).await?;
        Ok(())
    }

    /// Runs the recovery command of a terminal that sleeps. One that is awake stays as it is.
    pub async fn wake(&self, terminal: &str, label: &str) -> Result<()> {
        self.check(terminal, label).await?;
        answer(self.start(&["wake", terminal])).await?;
        Ok(())
    }

    /// Ends the program, also one that sleeps, and removes its terminal.
    pub async fn kill(&self, terminal: &str, label: &str) -> Result<()> {
        self.check(terminal, label).await?;
        answer(self.start(&["kill", terminal])).await?;
        Ok(())
    }

    /// Ends the program for the agent that follows it. That agent asked for the end, so it hears nothing of it.
    pub async fn kill_for(&self, owner: &str, terminal: &str, label: &str) -> Result<()> {
        if find(self.get(terminal), label).await?.is_none() {
            return Ok(());
        }
        self.ask("terminal.kill", &json!({ "terminal": terminal, "caller": owner })).await?;
        Ok(())
    }

    /// Whether the program in the terminal ended or sleeps. One that the core starts again after a crash did not.
    pub async fn has_ended(&self, terminal: &str, label: &str) -> Result<bool> {
        let mut get = self.get(terminal);
        // A core that ended does not come back for this question.
        get.env("HC_NO_AUTOSTART", "1");
        Ok(find(get, label).await?.is_none_or(|found| matches!(found["state"].as_str(), Some("finished" | "asleep"))))
    }

    /// Removes a terminal whose program ended.
    pub async fn remove(&self, terminal: &str) -> Result<()> {
        answer(self.start(&["rm", terminal])).await?;
        Ok(())
    }

    /// Starts the core if it does not run. Each command does that.
    pub async fn start_core(&self) -> Result<()> {
        answer(self.start(&["ls", "--json"])).await?;
        Ok(())
    }

    /// Ends the command of an agent or the shell of the user. Its terminal stays with the output.
    pub async fn end_command(&self, terminal: &str) -> Result<()> {
        answer(self.start(&["kill", terminal])).await?;
        Ok(())
    }

    /// The screen of the terminal and the last lines above it, as plain text.
    pub async fn read(&self, terminal: &str) -> Result<String> {
        let text = answer(self.start(&["read", terminal, "--lines", OUTPUT_LINES])).await?;
        Ok(String::from_utf8_lossy(&text).trim_end().to_owned())
    }

    /// The core runs this command to wake or restart the terminal.
    pub async fn recover_with(&self, terminal: &str, command: &[String]) -> Result<()> {
        let mut keep = self.start(&["keep", terminal, "--"]);
        keep.args(command);
        answer(keep).await?;
        Ok(())
    }

    /// The end of the program in the terminal is final from now on.
    pub async fn never_recover(&self, terminal: &str) -> Result<()> {
        answer(self.start(&["keep", terminal, "--off"])).await?;
        Ok(())
    }

    /// Lets the core put the agent in this terminal to sleep when it rests. The core waits for the children of the
    /// terminal, but it does not see the work that the agent runs in its own process.
    pub async fn set_own_work(&self, terminal: &str, has_work: bool) -> Result<()> {
        self.sleep_after(terminal, if has_work { NEVER } else { REST }).await
    }

    async fn sleep_after(&self, terminal: &str, rest: Duration) -> Result<()> {
        let options = json!({ "terminal": terminal, "sleep_after": rest.as_secs() });
        self.ask("terminal.sleep_options", &options).await?;
        Ok(())
    }

    /// Tells the agent that follows the one in this terminal about its stop.
    pub async fn stopped(&self, terminal: &str, stop: &Stop) -> Result<()> {
        let waits_for = if stop.has_own_work { "own_work" } else { "unknown" };
        let stop = json!({ "answer": stop.answer, "waits_for": waits_for });
        self.ask("terminal.stopped", &json!({ "terminal": terminal, "stop": stop })).await?;
        Ok(())
    }

    /// The user talks with the agent in this terminal, so its stops are for the user.
    pub async fn user_writes(&self, terminal: &str) -> Result<()> {
        self.ask("terminal.stopped", &json!({ "terminal": terminal, "with_user": true })).await?;
        Ok(())
    }

    /// The stops of the agent are for its owner again.
    pub async fn give_back(&self, terminal: &str) -> Result<()> {
        self.ask("terminal.stopped", &json!({ "terminal": terminal, "with_user": false })).await?;
        Ok(())
    }

    /// The agent in the terminal `to`, which has this chat, gets the children and the owner of the other one.
    pub async fn hand_over(&self, terminal: &str, to: &str, chat: &Chat) -> Result<()> {
        self.ask("terminal.hand_over", &json!({ "terminal": terminal, "to": to, "chat": chat })).await?;
        Ok(())
    }

    /// Prints all terminals and then each change, one JSON line each, until the core ends.
    pub fn events(&self) -> Result<Child> {
        // A core that ended comes back when somebody needs a terminal, not for a listener.
        let mut events = self.start(&["events", "--json"]);
        events.env("HC_NO_AUTOSTART", "1").stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
        events.spawn().with_context(|| format!("run {}", self.0))
    }

    /// Calls a method that has no command.
    pub(super) async fn ask(&self, method: &str, params: &Value) -> Result<Value> {
        let request = json!({ "id": 1, "method": method, "params": params });
        let mut child = self.connect().spawn().with_context(|| format!("run {}", self.0))?;
        let mut stdin = child.stdin.take().expect("the input is a pipe");
        stdin.write_all(format!("{request}\n").as_bytes()).await?;
        drop(stdin);
        let output = child.wait_with_output().await?;
        let mut answer: Value = serde_json::from_slice(&output.stdout).context("read the answer")?;
        if let Some(error) = answer.get("error") {
            bail!("Circus Core refused {method}: {error}");
        }
        Ok(answer["result"].take())
    }

    /// The API of the core over the input and the output of the command.
    pub(super) fn connect(&self) -> Command {
        let mut connect = self.start(&["connect"]);
        connect.stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true);
        connect
    }

    async fn check(&self, terminal: &str, label: &str) -> Result<()> {
        find(self.get(terminal), label).await?.with_context(|| format!("{terminal} is gone"))?;
        Ok(())
    }

    fn get(&self, terminal: &str) -> Command {
        self.start(&["get", terminal, "--json"])
    }

    fn start(&self, arguments: &[&str]) -> Command {
        let mut command = platform::command(&self.0);
        // What the user types in the terminal of a keeper is not for this command.
        command.args(arguments).stdin(Stdio::null());
        command
    }
}

/// Runs `get`. Nothing if the terminal is gone: the core can give an old address to another program.
async fn find(mut get: Command, label: &str) -> Result<Option<Value>> {
    let output = get.output().await.context("ask for the terminal")?;
    if !output.status.success() {
        let refusal: Value = serde_json::from_slice(&output.stderr).context("read the refusal")?;
        if refusal["error"]["kind"] == "not_found" {
            return Ok(None);
        }
        bail!("Circus Core refused: {}", refusal["error"]);
    }
    let found: Value = serde_json::from_slice(&output.stdout).context("read the terminal")?;
    Ok(Some(found).filter(|found| found["labels"][LABEL] == label))
}

async fn answer(mut command: Command) -> Result<Vec<u8>> {
    let output = command.output().await.with_context(|| format!("run {}", command.as_std().get_program().display()))?;
    if !output.status.success() {
        bail!("Circus Core refused: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(output.stdout)
}
