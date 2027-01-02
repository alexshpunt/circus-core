//! The keeper itself: one agent, its transcript, its terminal and at most one host.

use std::{
    env, fs, io, mem,
    path::{Path, PathBuf},
    pin::pin,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde_json::Value;
use tokio::{
    fs::File,
    io::AsyncWriteExt,
    sync::mpsc,
    time::{Instant, timeout},
};

use super::{
    Frame, LOST, Order, Pipe, Report, STOPPED, SocketLines, Typed, control_line,
    door::Knock,
    files::{SessionFiles, Start},
    keep_command,
    recovery::Recovery,
    split,
    transcript::Transcript,
    watch::{Seen, Watch},
};
use crate::{
    platform::{self, Listener, Stop, Writer},
    process::{Environment, LineProcess, Output, limit},
    terminal::{self, Key},
};

/// A host that does not read for so long is frozen, and its connection ends.
const WRITE_LIMIT: Duration = Duration::from_secs(10);
/// How long an agent that ended waits for a host that asks why.
const LAST_LOOK: Duration = Duration::from_secs(10);
/// How long a called host needs at most to open the session.
const HOST_LIMIT: Duration = Duration::from_secs(30);
/// How long the agent may finish its work when the core ends the terminal.
const STOP_LIMIT: Duration = Duration::from_secs(2);
/// A signal goes to the agent and to the keeper. The exit of the agent, or the end of its turn, can be here first.
const SIGNAL_DELAY: Duration = Duration::from_millis(200);
/// The core gives these to each terminal. With them, what the agent starts belongs to its chat.
const OWN_TERMINAL: [&str; 3] = ["HC_TERMINAL_ID", "HC_TERMINAL_SOCKET", "HC_SCOPE"];

/// The file where hosts connect. It goes away with this value.
struct SocketFile(PathBuf);

impl Drop for SocketFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct Keeper {
    folder: PathBuf,
    files: SessionFiles,
    start: Start,
    /// Empty without a terminal.
    recovery: Option<Recovery>,
    /// The core can start this program again.
    is_recoverable: bool,
    socket: SocketFile,
    /// Empty if the agent did not start.
    process: Option<LineProcess>,
    output: mpsc::UnboundedSender<Output>,
    /// The agent starts for the first host. Without one it cannot open its session, so it would only take memory.
    waits_for_host: bool,
    transcript: Transcript,
    /// What the last checkpoint said about the forgotten lines.
    state: Option<Value>,
    host: Option<Host>,
    /// How many hosts connected until now.
    hosts: usize,
    /// A host ended the session.
    is_closed: bool,
    watch: Watch,
}

struct Host {
    number: usize,
    writer: Writer,
    /// How many output lines of this connection the transcript does not have any more.
    forgotten: usize,
}

/// A line of a host and the number of the host. The keeper ignores what a replaced host still sent. The last words of
/// a host that is gone count: it can have taken a message.
type Received = (usize, Option<Frame<Order>>);

enum End {
    /// The agent ended, and so does its terminal.
    Agent(String),
    /// The core ends the program of the terminal, and can start it again.
    Terminal,
}

/// Runs the agent of the session until it ends. Hosts connect to the socket of the session in `folder`.
pub async fn serve(folder: &Path, session: &str) -> Result<()> {
    // First of all, because the terminal shows every key until then.
    platform::take_every_key();
    let mut keys = terminal::read_keys();

    let files = SessionFiles::new(folder, session);
    let mut start = files.start()?;
    // The file of a new session has no terminal yet.
    let is_woken = start.terminal.is_some();
    start.terminal = env::var("HC_TERMINAL_ID").ok();
    let socket = files.socket();
    if platform::connect(&socket).await.is_ok() {
        if let Some(recovery) = Recovery::new(&start) {
            recovery.forget().await;
        }
        bail!("The session {session} has a keeper already");
    }
    files.write_start(&start)?;

    let mut listener = platform::listen(&socket).with_context(|| format!("listen on {}", socket.display()))?;

    let (sender, mut output) = mpsc::unbounded_channel();
    let mut keeper = Keeper::open(folder, files, start, is_woken, SocketFile(socket), sender)?;
    if !keeper.waits_for_host {
        keeper.start_agent();
    }
    keeper.allow_recovery();

    let end = keeper.run(&mut listener, &mut output, &mut keys).await?;
    match end {
        End::Agent(note) => keeper.end(&mut listener, note).await,
        End::Terminal => keeper.stop(&mut output).await,
    }
    Ok(())
}

impl Keeper {
    fn open(
        folder: &Path,
        files: SessionFiles,
        start: Start,
        is_woken: bool,
        socket: SocketFile,
        output: mpsc::UnboundedSender<Output>,
    ) -> Result<Self> {
        Ok(Self {
            folder: folder.to_owned(),
            watch: Watch::new(&start, &files, is_woken)?,
            transcript: Transcript::create(files.transcript()).context("create the transcript")?,
            files,
            recovery: Recovery::new(&start),
            is_recoverable: false,
            waits_for_host: is_woken && !start.program.protocol.opens_session(),
            start,
            socket,
            process: None,
            output,
            state: None,
            host: None,
            hosts: 0,
            is_closed: false,
        })
    }

    /// If this fails, the output says why.
    fn start_agent(&mut self) {
        self.waits_for_host = false;
        let mut environment: Environment = self.start.environment.clone();
        for name in OWN_TERMINAL {
            environment.extend(env::var(name).map(|value| (name.to_owned(), value)));
        }
        let program = &self.start.program;
        let started = LineProcess::spawn_in(&environment, &program.command, Some(&program.folder), self.output.clone());
        match started {
            Ok(process) => {
                for question in self.watch.questions() {
                    // The exit of a process that is gone already says why.
                    let _ = process.write_line(question);
                }
                self.process = Some(process);
            }
            Err(error) => {
                let _ = self.output.send(Output::Exited(format!("{error:#}")));
            }
        }
    }

    async fn run(
        &mut self,
        listener: &mut Listener,
        output: &mut mpsc::UnboundedReceiver<Output>,
        keys: &mut mpsc::UnboundedReceiver<Vec<u8>>,
    ) -> Result<End> {
        let mut stop = Stop::listen()?;
        let mut stopped = pin!(stop.wait());
        let (host_sender, mut from_hosts) = mpsc::unbounded_channel();

        self.call_host_for_mail().await;
        loop {
            tokio::select! {
                // The core ends the agent too. What it says from then on is for `stop`.
                biased;
                () = &mut stopped => return Ok(End::Terminal),
                connection = listener.accept() => {
                    let (lines, writer) = split(connection?.0);
                    self.attach(lines, writer, &host_sender).await;
                }
                Some(received) = from_hosts.recv() => self.receive(received).await?,
                Some(typed) = keys.recv() => self.type_in(&typed).await?,
                () = self.watch.next_change() => {}
                printed = output.recv() => match printed {
                    Some(Output::Line(line)) => {
                        let seen = self.watch.read_output(&line);
                        // The core wakes the agent for this turn only if the last state is work.
                        if seen.is_cut && timeout(SIGNAL_DELAY, &mut stopped).await.is_ok() {
                            return Ok(End::Terminal);
                        }
                        self.print(&line, seen).await?;
                    }
                    Some(Output::ErrorLine(line)) => self.pass_on(Pipe::Error, &line).await?,
                    Some(Output::Typed(_) | Output::Room(_) | Output::LongAnswer { .. }) => {}
                    Some(Output::Exited(note)) => {
                        if timeout(SIGNAL_DELAY, &mut stopped).await.is_ok() {
                            return Ok(End::Terminal);
                        }
                        return Ok(End::Agent(note));
                    }
                    None => return Ok(End::Agent("Exited".to_owned())),
                },
            }
        }
    }

    /// The session has no agent any more. The core removes the terminal when this program ends.
    async fn end(mut self, listener: &mut Listener, note: String) {
        if self.hosts == 0
            && let Ok(Ok((connection, _))) = timeout(LAST_LOOK, listener.accept()).await
        {
            let (lines, writer) = split(connection);
            // Nothing that this host says can reach the agent.
            let (ignored, _) = mpsc::unbounded_channel();
            self.attach(lines, writer, &ignored).await;
        }
        if let Err(error) = self.leave_files() {
            terminal::note(&format!("Some files of the session are wrong: {error:#}"));
        }
        let recovery = self.recovery.take();
        self.tell_end(note).await;
        if let Some(recovery) = recovery {
            recovery.forget().await;
        }
    }

    /// With a message that did not reach the agent, the next host opens the session again.
    fn leave_files(&mut self) -> Result<()> {
        if self.is_closed || !self.has_mail() {
            return Ok(self.files.remove()?);
        }
        // This terminal is on its way out, so nobody may try to wake it.
        self.start.terminal = None;
        self.files.write_start(&self.start)
    }

    /// If the core can start this program again, the files stay.
    async fn stop(mut self, output: &mut mpsc::UnboundedReceiver<Output>) {
        if let Some(process) = &self.process {
            process.close_input();
            let watch = &mut self.watch;
            let gone = async {
                while let Some(output) = output.recv().await {
                    match output {
                        Output::Exited(_) => return,
                        // The core has to know of a turn that began in this moment, because it wakes the agent for it. The
                        // end of the turn comes only from the stop of the agent, so the turn still counts as work.
                        Output::Line(line) if !watch.screen.is_working() => {
                            let seen = watch.read_output(&line);
                            watch.show(seen);
                        }
                        _ => {}
                    }
                }
            };
            // The end of this program kills what is left.
            let _ = timeout(STOP_LIMIT, gone).await;
        }
        if !self.is_recoverable
            && let Err(error) = self.leave_files()
        {
            terminal::note(&format!("Some files of the session are wrong: {error:#}"));
        }
        self.tell_end(STOPPED.to_owned()).await;
    }

    async fn tell_end(self, note: String) {
        // The host can open the session again at once, with a new keeper that needs these names.
        drop(self.socket);
        drop(self.transcript);
        if let Some(mut host) = self.host {
            host.tell(&control_line(&Report::Exited { note })).await;
            platform::finish(&host.writer).await;
        }
        self.watch.finish().await;
    }

    /// Shows the host everything since the last checkpoint. It replaces the host before it.
    async fn attach(&mut self, lines: SocketLines, writer: Writer, received: &mpsc::UnboundedSender<Received>) {
        if self.waits_for_host {
            self.start_agent();
        }
        self.hosts += 1;
        let mut host = Host { number: self.hosts, writer, forgotten: 0 };
        if host.show(self.state.clone(), &self.transcript).await.is_err() {
            return;
        }
        tokio::spawn(read_host(lines, self.hosts, received.clone()));
        if let Some(mut former) = self.host.replace(host) {
            // Without this word, it looks for the end of the terminal. It can hang, and the new host must not wait.
            let note = LOST.to_owned();
            tokio::spawn(async move { former.tell(&control_line(&Report::Exited { note })).await });
        }

        let watch = &mut self.watch;
        let mut waiting = Vec::new();
        if watch.interrupts && watch.screen.is_working() {
            waiting.push(Typed::Interrupt);
        }
        watch.interrupts = false;
        waiting.extend(watch.mail.letters().iter().cloned().map(Typed::Message));
        for typed in waiting {
            self.tell(&control_line(&Report::Typed { typed })).await;
        }
        self.show_delivery();
    }

    async fn print(&mut self, line: &str, seen: Seen) -> io::Result<()> {
        let is_for_host = self.watch.show(seen);
        if let Some(letter) = self.watch.answered_letter() {
            // The host does this too, but it can be gone when the answer comes.
            self.watch.mail.taken(&letter, &self.files)?;
            self.show_delivery();
        }
        self.learn();
        if is_for_host {
            self.pass_on(Pipe::Output, line).await?;
        }
        Ok(())
    }

    async fn pass_on(&mut self, pipe: Pipe, line: &str) -> io::Result<()> {
        let line = self.transcript.append(pipe, line)?;
        self.tell(&line).await;
        Ok(())
    }

    async fn receive(&mut self, (number, frame): Received) -> io::Result<()> {
        let current = self.host.as_ref();
        if current.is_some_and(|host| host.number != number) {
            return Ok(());
        }
        match frame {
            None => {
                self.host = None;
                if mem::take(&mut self.watch.calls_again) {
                    self.call_host_for_mail().await;
                }
                self.show_delivery();
            }
            Some(Frame::Record(record)) => {
                self.transcript.append(Pipe::Input, &record.line)?;
                self.watch.read_input(&record.line);
                self.learn();
                if let Some(process) = &self.process {
                    // A process that is on its way out gets no lines. Its exit follows.
                    let _ = process.write_line(record.line);
                }
            }
            Some(Frame::Control(Order::Checkpoint { lines, state })) => {
                let Some(host) = &mut self.host else {
                    return Ok(());
                };
                let more = lines.saturating_sub(host.forgotten).min(self.transcript.output_lines());
                host.forgotten += more;
                self.transcript.forget(more)?;
                self.state = Some(state);
            }
            Some(Frame::Control(Order::Rename { session })) => {
                // The agent works on under its old name if this fails. Its end would be worse.
                if let Err(error) = self.rename(&session) {
                    terminal::note(&format!("The keeper of {session} has another name: {error}"));
                }
            }
            Some(Frame::Control(Order::Taken { id })) => {
                self.watch.mail.taken(&id, &self.files)?;
                self.show_delivery();
            }
            Some(Frame::Control(Order::UserWrites)) => self.watch.screen.user_writes(),
            Some(Frame::Control(Order::Close)) => {
                self.is_closed = true;
                if let Some(process) = &self.process {
                    process.close_input();
                }
            }
        }
        Ok(())
    }

    /// Takes keys of the terminal. A message and an interrupt go to the host, as if the user did them in the window.
    async fn type_in(&mut self, keys: &[u8]) -> io::Result<()> {
        let watch = &mut self.watch;
        let typed = watch.input.read(keys);
        watch.screen.show_draft(watch.input.draft());

        for key in typed {
            let watch = &mut self.watch;
            let typed = match key {
                Key::Send { text, from_core } => Typed::Message(watch.mail.add(text, from_core, &self.files)?),
                Key::Interrupt if watch.screen.is_working() => Typed::Interrupt,
                Key::Interrupt => continue,
            };
            let interrupts = typed == Typed::Interrupt;
            self.tell(&control_line(&Report::Typed { typed })).await;
            if self.host.is_none() {
                self.call_host(interrupts).await;
            } else {
                self.watch.calls_again |= !interrupts;
            }
            self.show_delivery();
        }
        Ok(())
    }

    /// A keeper before this one can have left messages.
    async fn call_host_for_mail(&mut self) {
        if self.has_mail() {
            self.call_host(false).await;
            self.show_delivery();
        }
    }

    fn has_mail(&self) -> bool {
        !self.watch.mail.letters().is_empty()
    }

    /// Without a host that runs, the messages wait for the next one, and an interrupt does nothing.
    async fn call_host(&mut self, interrupts: bool) {
        let knock = Knock::new(self.files.session(), &self.start);
        let answers = knock.knock(&self.folder).await.is_ok();
        let watch = &mut self.watch;
        watch.host_comes_until = answers.then(|| Instant::now() + HOST_LIMIT);
        watch.interrupts |= answers && interrupts;
    }

    /// The agent counts as working while a message is on its way to it.
    fn show_delivery(&mut self) {
        let watch = &mut self.watch;
        if self.host.is_some() {
            watch.host_comes_until = None;
        }
        let has_host = self.host.is_some() || watch.host_comes_until.is_some();
        let delivers = has_host && !watch.mail.letters().is_empty();
        watch.screen.set_delivers(delivers);
    }

    fn rename(&mut self, session: &str) -> io::Result<()> {
        self.files.rename(session)?;
        self.transcript.rename(self.files.transcript())?;
        let socket = self.files.socket();
        fs::rename(&self.socket.0, &socket)?;
        // The old name is gone, so nothing may remove it later.
        self.socket.0 = socket;
        if self.is_recoverable {
            self.prepare_recovery();
        }
        Ok(())
    }

    /// Keeps what the last line changed and the next keeper needs.
    fn learn(&mut self) {
        self.allow_recovery();
        let title = self.watch.screen.title();
        if self.start.title.as_deref() == title {
            return;
        }
        self.start.title = title.map(str::to_owned);
        if let Err(error) = self.files.write_start(&self.start) {
            terminal::note(&format!("The title is not stored: {error:#}"));
        }
    }

    /// Lets the core start this keeper again, once a new agent can open the session.
    fn allow_recovery(&mut self) {
        if !self.is_recoverable && self.watch.can_open_again() {
            self.is_recoverable = true;
            self.prepare_recovery();
        }
    }

    /// Gives the core the command for the time after a sleep, a restart or a crash.
    fn prepare_recovery(&mut self) {
        let command = keep_command(&self.folder, self.files.session());
        if let Some(recovery) = &mut self.recovery {
            recovery.prepare(command);
        }
    }

    async fn tell(&mut self, line: &str) {
        let Some(host) = &mut self.host else { return };
        if !host.tell(line).await {
            self.host = None;
        }
    }
}

impl Host {
    async fn show(&mut self, state: Option<Value>, transcript: &Transcript) -> io::Result<()> {
        let attached = control_line(&Report::Attached { state });
        let live = control_line(&Report::Live);
        let mut past = File::open(transcript.path()).await?;

        let writer = &mut self.writer;
        writer.write_all(attached.as_bytes()).await?;
        tokio::io::copy(&mut past, writer).await?;
        writer.write_all(live.as_bytes()).await
    }

    /// Returns `false` if the host is gone.
    async fn tell(&mut self, line: &str) -> bool {
        let written = timeout(limit("HC_KEEPER_WRITE_MS", WRITE_LIMIT), self.writer.write_all(line.as_bytes())).await;
        matches!(written, Ok(Ok(())))
    }
}

/// Sends an empty frame after the last one.
async fn read_host(mut lines: SocketLines, number: usize, received: mpsc::UnboundedSender<Received>) {
    while let Ok(Some(line)) = lines.next_line().await {
        if let Some(frame) = Frame::parse(&line) {
            let _ = received.send((number, Some(frame)));
        }
    }
    let _ = received.send((number, None));
}
