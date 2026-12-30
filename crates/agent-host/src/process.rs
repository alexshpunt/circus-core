//! A child process that exchanges one JSON text per line. It knows nothing about the protocol.

use std::{collections::HashMap, env, path::Path, process::Stdio, sync::Mutex, time::Duration};

use anyhow::{Context, Result};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin},
    sync::{OwnedSemaphorePermit, mpsc, watch},
    time::{sleep, timeout},
};

use crate::{entries::Entries, keeper::Typed, platform};

/// How long a process may finish its work after its input closes.
const EXIT_LIMIT: Duration = Duration::from_secs(5);
/// How long the last lines may follow the exit. A child of the process can hold the pipes open for longer.
const LAST_LINES_LIMIT: Duration = Duration::from_secs(1);
/// Variables of the program that started the host. With them an agent thinks that it runs inside another agent, or
/// that the terminal of that program is its own.
const FOREIGN: [&str; 5] = ["HERDR", "PI_", "CLAUDE", "CODEX_THREAD", "HC_TERMINAL"];

pub type Environment = HashMap<String, String>;

pub enum Output {
    Line(String),
    /// The answer of Pi to `get_entries` of a long session. The line has an empty list in the place of the entries.
    /// Only for a process with a keeper.
    LongAnswer {
        line: String,
        entries: Entries,
    },
    ErrorLine(String),
    /// Only for a process with a terminal of its own.
    Typed(Typed),
    /// What the line before took of the memory for the lines of all agents. Whoever reads the lines gives it back
    /// after its work on them. Only for a process with a keeper.
    Room(OwnedSemaphorePermit),
    /// The process is gone. Nothing follows.
    Exited(String),
}

pub struct LineProcess {
    /// Empty after the host closed the input to stop the process.
    input: Mutex<Option<mpsc::UnboundedSender<String>>>,
    alive: watch::Receiver<bool>,
}

impl LineProcess {
    /// Starts the command and sends everything that it prints to `output`.
    pub fn spawn_in(
        environment: &Environment,
        command: &[String],
        folder: Option<&Path>,
        output: mpsc::UnboundedSender<Output>,
    ) -> Result<Self> {
        let (program, arguments) = command.split_first().context("an agent has a command")?;
        let mut command = platform::command(program);
        command
            .args(arguments)
            .env_clear()
            .envs(environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(folder) = folder {
            command.current_dir(folder);
        }
        let mut child = command.spawn().with_context(|| format!("run {program}"))?;

        let stdin = child.stdin.take().expect("the input is a pipe");
        let stdout = child.stdout.take().expect("the output is a pipe");
        let stderr = child.stderr.take().expect("the error output is a pipe");

        let (input, lines) = mpsc::unbounded_channel();
        let (alive_sender, alive) = watch::channel(true);
        let (closed_sender, closed) = watch::channel(false);

        tokio::spawn(async move {
            write_lines(stdin, lines).await;
            let _ = closed_sender.send(true);
        });
        let printed = tokio::spawn(read_lines(stdout, output.clone(), Output::Line));
        let errors = tokio::spawn(read_lines(stderr, output.clone(), Output::ErrorLine));
        tokio::spawn(async move {
            let note = wait_for_exit(child, closed).await;
            // The readers of a pipe that stays open are not needed any more.
            let _ = timeout(LAST_LINES_LIMIT, async { tokio::join!(printed, errors) }).await;
            let _ = output.send(Output::Exited(note));
            let _ = alive_sender.send(false);
        });

        Ok(Self { input: Mutex::new(Some(input)), alive })
    }

    pub fn is_alive(&self) -> bool {
        *self.alive.borrow()
    }

    /// Puts one line in the queue to the process. Lines keep their order.
    pub fn write_line(&self, line: String) -> Result<()> {
        self.input
            .lock()
            .expect("no code panics while it holds the input")
            .as_ref()
            .and_then(|input| input.send(line).ok())
            .context("the process is stopping")
    }

    /// Closes the input and returns when the process is gone.
    pub async fn stop(&self) {
        self.close_input();
        // An error means that the task which waits for the exit is gone, and so is the process.
        let _ = self.alive.clone().wait_for(|alive| !alive).await;
    }

    pub fn close_input(&self) {
        self.input.lock().expect("no code panics while it holds the input").take();
    }
}

/// A limit of time that a test can make shorter with this variable.
pub fn limit(variable: &str, usual: Duration) -> Duration {
    env::var(variable).ok().and_then(|ms| ms.parse().ok()).map_or(usual, Duration::from_millis)
}

/// The environment of the host as an agent may see it.
pub fn agent_environment() -> Environment {
    env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(name, _)| !FOREIGN.iter().any(|start| name.starts_with(start)))
        .collect()
}

async fn write_lines(mut stdin: ChildStdin, mut lines: mpsc::UnboundedReceiver<String>) {
    while let Some(line) = lines.recv().await {
        // A process that does not read any more is on its way out, and its exit gets a note.
        if stdin.write_all(line.as_bytes()).await.is_err()
            || stdin.write_all(b"\n").await.is_err()
            || stdin.flush().await.is_err()
        {
            return;
        }
    }
}

async fn read_lines(source: impl AsyncRead + Unpin, output: mpsc::UnboundedSender<Output>, wrap: fn(String) -> Output) {
    let mut lines = BufReader::new(source).lines();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                let _ = output.send(wrap(line));
            }
            Ok(None) => return,
            Err(error) => {
                let _ = output.send(Output::ErrorLine(format!("Read failed: {error}")));
                return;
            }
        }
    }
}

async fn wait_for_exit(mut child: Child, mut closed: watch::Receiver<bool>) -> String {
    let overdue = async {
        let _ = closed.wait_for(|closed| *closed).await;
        sleep(EXIT_LIMIT).await;
    };
    let status = tokio::select! {
        status = child.wait() => status,
        () = overdue => {
            // A failed kill means that the process is already gone, and the wait below returns.
            let _ = child.start_kill();
            child.wait().await
        }
    };
    match status {
        Ok(status) => format!("Exited: {status}"),
        Err(error) => format!("Exit unknown: {error}"),
    }
}
