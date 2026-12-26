//! One line about each finished block of work, written by a small model that the user chooses.

mod material;
mod models;
mod settings;

use std::{env, process::Stdio, time::Duration};

use anyhow::{Context, Result, ensure};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

pub use settings::{Choice, Settings, SettingsFile, Summaries};

use crate::{history::Work, process::agent_environment};

pub const DEFAULT_PROMPT: &str = "\
You write the heading of a finished block of work of a coding agent. You get the last request of the user and the \
steps of the agent.

Say what was done and what came out of it. Name the concrete thing, such as a file, a feature or a cause, and not \
the tools. If the work failed, say so. If there are only thoughts, name what the agent considered or decided, and \
never what is missing.

Use the language of the request, the past tense and at most 12 words. No period at the end, no quotes, no Markdown. \
Answer only with the heading.";

/// Parts of the command of an agent that stand for the choice of the user.
const MODEL: &str = "{model}";
const EFFORT: &str = "{effort}";
const PROMPT: &str = "{prompt}";
const LIMIT: Duration = Duration::from_secs(120);
/// A model that did not follow the prompt could write a page.
const MAX_LINE: usize = 200;

impl Summaries {
    /// The choice for an agent, if its work gets lines.
    pub fn choice(&self, agent: &str) -> Option<&Choice> {
        self.agents.get(agent).filter(|_| self.enabled)
    }

    fn prompt<'a>(&'a self, choice: &'a Choice) -> &'a str {
        let own = choice.prompt.as_deref().or(self.prompt.as_deref());
        own.unwrap_or(DEFAULT_PROMPT)
    }
}

/// Asks the model once, in a process of its own that keeps no session. `command` is [`crate::agents::AgentSpec::ask_once`].
pub async fn write_line(
    command: &[String],
    summaries: &Summaries,
    choice: &Choice,
    work: &Work,
) -> Result<String> {
    let prompt = summaries.prompt(choice);
    let material = material::material(work);
    // Not every agent takes a prompt for the system.
    let has_prompt = command.iter().any(|part| part.contains(PROMPT));
    let input = if has_prompt {
        material
    } else {
        format!("{prompt}\n\n{material}")
    };
    let command: Vec<_> = command
        .iter()
        .map(|part| {
            part.replace(MODEL, &choice.model)
                .replace(EFFORT, &choice.effort)
                .replace(PROMPT, prompt)
        })
        .collect();

    let output = timeout(LIMIT, run(&command, &input))
        .await
        .with_context(|| format!("no line after {} s", LIMIT.as_secs()))??;
    let line = output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .context("the model wrote nothing")?;
    Ok(line.chars().take(MAX_LINE).collect())
}

async fn run(command: &[String], input: &str) -> Result<String> {
    let (program, arguments) = command
        .split_first()
        .expect("only an agent with a command writes lines");
    let mut child = Command::new(program)
        .args(arguments)
        .env_clear()
        .envs(agent_environment())
        // The rules of a project are not for this.
        .current_dir(env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("run {program}"))?;
    let mut stdin = child.stdin.take().expect("the input is a pipe");
    // A process that ended without reading tells the reason in its error output.
    let _ = stdin.write_all(input.as_bytes()).await;
    drop(stdin);

    let output = child.wait_with_output().await?;
    let errors = String::from_utf8_lossy(&output.stderr);
    ensure!(
        output.status.success(),
        "{program} failed: {}",
        errors.trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
