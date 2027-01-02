//! The side of the host: starts keepers in terminals of Circus Core and talks to them.

use std::{
    collections::{BTreeSet, HashSet},
    mem,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::Value;
use tokio::{
    io::{AsyncWriteExt, BufReader},
    sync::{OwnedSemaphorePermit, Semaphore, broadcast, mpsc, watch},
    time::{Instant, sleep, timeout},
};

use super::{
    Frame, Knock, LOST, Order, PROGRAM, Pipe, Record, Report, STOPPED, Size, View, control_line,
    core::Core,
    files::{SessionFiles, Start, helpers, session_in, started},
    incoming::Incoming,
    keep_command,
    lives::{Holder, Lives},
    record_line,
    shells::{Shell, ShellNotice},
    split,
    terminals::{Command, CommandTerminal, Terminals},
};
use crate::{
    agents::Program,
    codemode::Toolset,
    entries::{Entries, Spooled},
    json_line, list,
    platform::{self, Reader, Writer},
    process::{Output, limit},
};

const START_LIMIT: Duration = Duration::from_secs(20);
const LOOK_AGAIN: Duration = Duration::from_millis(20);
/// How long the core can take to notice that a program ended.
const NOTICE_LIMIT: Duration = Duration::from_secs(2);
/// The lines of all agents that the host works on or that wait for the disk take this much together. A day of many busy
/// agents had no minute with so much.
const ROOM_KILOBYTES: usize = 32 * 1024;
/// Without room, an agent brings only about [`FREE_KILOBYTES`] in each such time. A keeper drops a host after
/// 10 seconds without progress, so this is less.
const NO_ROOM_LIMIT: Duration = Duration::from_secs(5);
/// More than the buffer of a socket holds: Linux wakes a waiting writer only when most of the buffer is empty.
const FREE_KILOBYTES: usize = 256;

/// Notifications that wait for the journal. The core lets few through, so this is enough.
const NOTICES: usize = 64;

/// Starts and finds the keepers of the sessions.
#[derive(Clone, Debug)]
pub struct Keepers {
    pub(super) core: Core,
    /// Has the files of the sessions.
    folder: PathBuf,
    /// The terminals of the helpers that talk with the user.
    with_user: Arc<Mutex<HashSet<String>>>,
    /// Whether the core told its terminals since the start of the host.
    pub(super) knows_relations: Arc<watch::Sender<bool>>,
    pub(super) terminals: Terminals<Command>,
    /// The terminals that the user started.
    pub(super) shells: Terminals<Shell>,
    pub(super) shell_notices: broadcast::Sender<ShellNotice>,
    pub(super) shell_starts: Arc<tokio::sync::Mutex<()>>,
    /// In kilobytes.
    room: Arc<Semaphore>,
    pub(super) lives: Lives,
}

/// The agent of a session with everything that it prints from now on.
pub struct Opened {
    pub process: KeptProcess,
    pub output: mpsc::UnboundedReceiver<Output>,
    /// Empty for an agent that just started.
    pub past: Option<Past>,
}

/// What the agent did while the former host was there or no host at all.
pub struct Past {
    /// What the former host said at its last checkpoint.
    pub state: Option<Value>,
    /// Everything after the checkpoint.
    pub records: Vec<Record>,
}

impl Past {
    /// The JSON messages in both directions.
    pub fn messages(&self) -> impl Iterator<Item = (Pipe, Value)> {
        let printed = self.records.iter().filter(|record| record.pipe != Pipe::Error);
        printed.filter_map(|record| Some((record.pipe, json_line::parse(&record.line).ok()?)))
    }

    pub fn output_lines(&self) -> usize {
        let records = self.records.iter();
        records.filter(|record| record.pipe == Pipe::Output).count()
    }
}

/// The address of a terminal on another computer has the name of the computer in front.
fn is_afar(terminal: &str) -> bool {
    terminal.contains('/')
}

/// A session that an agent started for its own work.
pub struct Helper {
    pub session: Knock,
    pub title: Option<String>,
    /// Nothing if the helper was started outside of a chat, or if its owner is gone.
    pub owner: Option<Knock>,
    /// The user wrote to it, so its owner hears nothing from it.
    pub with_user: bool,
}

/// The chat behind an address of the core.
#[derive(Serialize)]
pub struct Chat {
    pub agent: String,
    pub session: String,
    pub title: Option<String>,
}

/// An agent behind its keeper. It works on when this value drops.
pub struct KeptProcess {
    lines: mpsc::UnboundedSender<String>,
    alive: watch::Receiver<bool>,
    holder: Holder,
}

impl Keepers {
    /// The keepers run `program`, also the ones that start later without this host. `folder` has their files. Only one
    /// host at a time may use a folder: the next one takes the messages of its sessions.
    pub fn new(core: String, program: &Path, folder: PathBuf) -> Result<Self> {
        platform::create_private_folder(&folder).with_context(|| format!("create {}", folder.display()))?;
        platform::point_to_program(program, &folder.join(PROGRAM)).context("point to the program of the keepers")?;
        Ok(Self {
            core: Core::new(core),
            folder,
            with_user: Arc::default(),
            knows_relations: Arc::default(),
            terminals: Terminals::default(),
            shells: Terminals::default(),
            shell_notices: broadcast::Sender::new(NOTICES),
            shell_starts: Arc::default(),
            room: Arc::new(Semaphore::new(ROOM_KILOBYTES)),
            lives: Lives::default(),
        })
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// Connects to the agent of the session. Nothing if it does not work now.
    pub async fn find(&self, session: &str) -> Result<Option<Opened>> {
        match self.connect(session).await {
            Some(connection) => Ok(Some(connection.attach().await?)),
            None => Ok(None),
        }
    }

    /// Wakes the agent of the session, or starts the program if the session has none.
    pub async fn start(&self, session: &str, program: &Program) -> Result<Opened> {
        if !self.wake(session, program).await? {
            self.launch(session, program).await?;
        }
        self.wait_for(session).await?.attach_to_new().await
    }

    /// Ends the agent of the session, also one that sleeps.
    pub async fn close(&self, session: &str) -> Result<()> {
        if let Some(connection) = self.connect(session).await {
            // An agent that ends by itself in this moment is closed too.
            if let Ok(left) = connection.attach().await {
                left.process.stop().await;
            }
            return Ok(());
        }
        let files = self.files(session);
        let Ok(start) = files.start() else {
            return Ok(());
        };
        if let Some(terminal) = &start.terminal {
            // The terminal can be gone already.
            let _ = self.core.kill(terminal, &start.label).await;
        }
        files.remove().context("remove the files of the session")
    }

    /// What the agent of the session got at its start.
    pub fn toolset_of(&self, session: &str) -> Toolset {
        // An agent without the file ends in this moment.
        self.files(session).start().map(|start| start.program.toolset).unwrap_or_default()
    }

    /// Asks the computers whose lists of chats can have a chat of this machine.
    pub async fn ask_computers(&self, question: &Value) -> Result<Value> {
        self.core.ask("agents.ask", question).await
    }

    /// The agent in this terminal.
    pub fn session_in(&self, terminal: &str) -> Option<Knock> {
        let (session, start) = session_in(&self.folder, terminal)?;
        Some(Knock::new(&session, &start))
    }

    /// The agent that this one works for.
    pub fn owner_of(&self, session: &str) -> Option<Knock> {
        let files = self.files(session);
        let terminal = files.owner().filter(|terminal| !terminal.is_empty())?;
        if !is_afar(&terminal) {
            return self.session_in(&terminal);
        }
        let list::Chat { agent, session } = files.owner_chat()?;
        Some(Knock { agent, session, folder: String::new() })
    }

    /// Whether the agent works for one on another computer.
    pub fn has_owner_afar(&self, session: &str) -> bool {
        self.files(session).owner().is_some_and(|terminal| is_afar(&terminal))
    }

    /// Remembers that the agent has helpers on the machine.
    pub fn add_machine(&self, session: &str, machine: &str) -> Result<()> {
        let files = self.files(session);
        let mut machines = files.machines();
        if !machines.iter().any(|known| known == machine) {
            machines.push(machine.to_owned());
            files.write_machines(&machines).context("write where the agent has helpers")?;
        }
        Ok(())
    }

    /// Where the agents of this computer have helpers.
    pub fn machines(&self) -> Result<BTreeSet<String>> {
        Ok(self.sessions()?.iter().flat_map(|session| self.files(session).machines()).collect())
    }

    /// The chat of the agent in this terminal, with the title that it had last.
    pub fn chat_in(&self, terminal: &str) -> Option<Chat> {
        let (session, start) = session_in(&self.folder, terminal)?;
        Some(Chat { agent: start.program.agent, session, title: start.title })
    }

    /// The terminal that the agent of this session had last. Nothing if the session has none.
    pub fn address_of(&self, session: &str) -> Option<String> {
        self.files(session).start().ok()?.terminal
    }

    /// Remembers who started the session. `owner` is a terminal, because the session in it can change.
    pub fn set_owner(&self, session: &str, owner: Option<&str>) -> Result<()> {
        self.files(session).write_owner(owner.unwrap_or_default()).context("write the owner of the helper")
    }

    /// The sessions that can still have an agent.
    pub fn sessions(&self) -> Result<Vec<String>> {
        started(&self.folder).context("read the sessions")
    }

    /// The helpers that work, wait or sleep.
    pub fn helpers(&self) -> Result<Vec<Helper>> {
        let sessions = helpers(&self.folder).context("read the helpers")?;
        let known = sessions.into_iter().filter_map(|session| {
            let files = self.files(&session);
            let start = files.start().ok()?;
            let owner = self.owner_of(&session);
            let with_user = start.terminal.as_ref().is_some_and(|terminal| self.talks_with_user(terminal));
            Some(Helper { session: Knock::new(&session, &start), title: start.title, owner, with_user })
        });
        Ok(known.collect())
    }

    /// Whether the agent of the session has a process. One that the core starts again now has one soon.
    pub async fn is_awake(&self, session: &str) -> Result<bool> {
        let Ok(Start { terminal: Some(terminal), label, .. }) = self.files(session).start() else {
            return Ok(false);
        };
        Ok(!self.core.has_ended(&terminal, &label).await?)
    }

    /// The stops of the helper are for its owner again.
    pub async fn give_back(&self, session: &str) -> Result<()> {
        let terminal = self.files(session).start()?.terminal.context("the helper has no terminal")?;
        self.core.give_back(&terminal).await
    }

    /// Returns whether this is new.
    pub(super) fn set_with_user(&self, terminal: &str, with_user: bool) -> bool {
        let mut talks = self.with_user.lock().unwrap();
        if with_user { talks.insert(terminal.to_owned()) } else { talks.remove(terminal) }
    }

    pub(super) fn talks_with_user(&self, terminal: &str) -> bool {
        self.with_user.lock().unwrap().contains(terminal)
    }

    /// The terminals of the commands that agents run.
    pub fn terminals(&self) -> &Terminals<Command> {
        &self.terminals
    }

    /// Ends the command in this terminal of an agent.
    pub async fn end_command(&self, terminal: &CommandTerminal) -> Result<()> {
        self.core.end_command(&terminal.address).await
    }

    /// What the terminal of a command or of the user shows. Nothing if the core has no such terminal any more.
    pub async fn terminal_output(&self, id: &str) -> Result<Option<String>> {
        match self.find_terminal(id).await? {
            Some(address) => Ok(Some(self.core.read(&address).await?)),
            None => Ok(None),
        }
    }

    /// Lets a window see such a terminal and type in it. Nothing if the core has no such terminal any more.
    pub async fn attach(&self, id: &str, size: Size) -> Result<Option<View>> {
        match self.find_terminal(id).await? {
            Some(address) => Ok(Some(View::open(&self.core, &address, size).await?)),
            None => Ok(None),
        }
    }

    async fn find_terminal(&self, id: &str) -> Result<Option<String>> {
        // Right after the start of the host no terminal is known, and none of them is gone.
        self.relations_known().await?;
        let command = self.terminals.find(id).map(|terminal| terminal.address);
        Ok(command.or_else(|| Some(self.shells.find(id)?.address)))
    }

    /// The terminal of an open session. The keeper can still be on the way to it or to the name of the session.
    pub async fn terminal_of(&self, session: &str) -> Result<String> {
        let end = Instant::now() + START_LIMIT;
        while Instant::now() < end {
            if let Ok(Start { terminal: Some(terminal), .. }) = self.files(session).start() {
                return Ok(terminal);
            }
            sleep(LOOK_AGAIN).await;
        }
        bail!("{session} has no terminal")
    }

    async fn connect(&self, session: &str) -> Option<Connection> {
        let files = self.files(session);
        let (lines, writer) = split(platform::connect(&files.socket()).await.ok()?);
        // The session can get another name later, so the files count now.
        let terminal = files.start().ok().and_then(|start| Some((start.terminal?, start.label)));
        let end = SilentEnd { core: self.core.clone(), terminal };
        let lines = Incoming::new(lines.into_inner(), self.folder.clone());
        let holder = Holder::default();
        holder.set(Some(session));
        Some(Connection { lines, writer, end, room: self.room.clone(), keepers: self.clone(), holder })
    }

    async fn wait_for(&self, session: &str) -> Result<Connection> {
        let end = Instant::now() + START_LIMIT;
        while Instant::now() < end {
            if let Some(connection) = self.connect(session).await {
                return Ok(connection);
            }
            sleep(LOOK_AGAIN).await;
        }
        bail!("The keeper of {session} did not start in {} s", START_LIMIT.as_secs())
    }

    /// Returns `false` if no terminal waits for the session.
    async fn wake(&self, session: &str, program: &Program) -> Result<bool> {
        let files = self.files(session);
        let Ok(Start { terminal: Some(terminal), label, title, .. }) = files.start() else {
            return Ok(false);
        };
        // The environment can be days old.
        let start = Start { title, ..self.start_of(label, program, Some(terminal.clone())) };
        files.write_start(&start)?;
        // An error means that the terminal is gone, and the session gets a new one.
        Ok(self.core.wake(&terminal, &start.label).await.is_ok())
    }

    async fn launch(&self, session: &str, program: &Program) -> Result<()> {
        let start = self.start_of(session.to_owned(), program, None);
        self.files(session).write_start(&start)?;
        let command = keep_command(&self.folder, session);
        self.core.run(session, &program.folder, &command).await
    }

    fn start_of(&self, label: String, program: &Program, terminal: Option<String>) -> Start {
        Start {
            program: program.clone(),
            core: self.core.command().to_owned(),
            environment: program.environment(),
            label,
            terminal,
            title: None,
        }
    }

    pub(super) fn files(&self, session: &str) -> SessionFiles {
        SessionFiles::new(&self.folder, session)
    }
}

/// A connection from which nothing is read yet.
struct Connection {
    lines: Incoming<BufReader<Reader>>,
    writer: Writer,
    end: SilentEnd,
    room: Arc<Semaphore>,
    keepers: Keepers,
    holder: Holder,
}

/// Finds out why a connection ended without a last word of the keeper.
struct SilentEnd {
    core: Core,
    /// The address and the label.
    terminal: Option<(String, String)>,
}

impl SilentEnd {
    /// The core kills a keeper that takes too long to end. The interface opens a lost session again, but not one whose
    /// terminal was ended or put to sleep.
    async fn note(&self) -> String {
        if let Some((terminal, label)) = &self.terminal {
            // The core notices the end a moment after the connection does.
            let end = Instant::now() + NOTICE_LIMIT;
            while Instant::now() < end {
                match self.core.has_ended(terminal, label).await {
                    Ok(true) => return STOPPED.to_owned(),
                    Ok(false) => sleep(LOOK_AGAIN).await,
                    // Without the core nobody ended the terminal.
                    Err(_) => break,
                }
            }
        }
        LOST.to_owned()
    }
}

impl Connection {
    /// Finds the agent at work.
    async fn attach(mut self) -> Result<Opened> {
        let past = self.read_past().await?;
        Ok(self.follow(Some(past)))
    }

    /// What an agent said since this host started it is no past.
    async fn attach_to_new(mut self) -> Result<Opened> {
        let past = self.read_past().await?;
        let mut opened = self.follow(None);
        let (sender, output) = mpsc::unbounded_channel();
        for record in past.records {
            send_printed(record, None, &sender);
        }
        let mut live = mem::replace(&mut opened.output, output);
        tokio::spawn(async move {
            while let Some(printed) = live.recv().await {
                let _ = sender.send(printed);
            }
        });
        Ok(opened)
    }

    async fn read_past(&mut self) -> Result<Past> {
        let mut past = Past { state: None, records: Vec::new() };
        // The answers of the past are for the host that asked, so their entries are not needed.
        while let Some(line) = self.lines.next().await? {
            match Frame::parse(&line.text) {
                Some(Frame::Control(Report::Attached { state })) => past.state = state,
                Some(Frame::Control(Report::Live)) => return Ok(past),
                Some(Frame::Control(Report::Exited { note })) => bail!(note),
                Some(Frame::Record(record)) => past.records.push(record),
                // Nothing is typed before the end of the past.
                Some(Frame::Control(Report::Typed { .. })) | None => {}
            }
        }
        bail!("the keeper ended the connection")
    }

    /// Starts to read and write.
    fn follow(self, past: Option<Past>) -> Opened {
        let (sender, output) = mpsc::unbounded_channel();
        let (queue, queued) = mpsc::unbounded_channel();
        let (alive_sender, alive) = watch::channel(true);

        let holder = self.holder.clone();
        let share = Share { room: self.room, free_kilobytes: 0 };
        tokio::spawn(write(self.writer, queued, alive.clone()));
        tokio::spawn(async move {
            let note = match read_live(self.lines, &sender, share).await {
                Some(note) => note,
                None => self.end.note().await,
            };
            self.keepers.ended(&self.holder);
            let _ = sender.send(Output::Exited(note));
            let _ = alive_sender.send(false);
        });
        let process = KeptProcess { lines: queue, alive, holder };
        Opened { process, output, past }
    }
}

impl KeptProcess {
    pub fn is_alive(&self) -> bool {
        *self.alive.borrow()
    }

    /// Puts one line in the queue to the agent. Lines keep their order.
    pub fn write_line(&self, line: &str) -> Result<()> {
        self.queue(record_line(Pipe::Input, line))
    }

    /// The first `lines` output lines since the connection, with the past, are not needed any more: `state` stands
    /// for them.
    pub fn checkpoint(&self, lines: usize, state: Value) {
        // Without a keeper there is nothing to forget.
        let _ = self.queue(control_line(&Order::Checkpoint { lines, state }));
    }

    /// Lets the next host find the agent by the session that the agent named.
    pub fn rename(&self, session: &str) {
        self.holder.set(Some(session));
        let session = session.to_owned();
        // Without a keeper there is nothing to find.
        let _ = self.queue(control_line(&Order::Rename { session }));
    }

    /// The agent got the message from the terminal.
    pub fn taken(&self, id: &str) {
        let id = id.to_owned();
        // Without a keeper the message waits in its file.
        let _ = self.queue(control_line(&Order::Taken { id }));
    }

    /// The user writes to the agent in a window. Call this before the message itself.
    pub fn user_writes(&self) {
        let _ = self.queue(control_line(&Order::UserWrites));
    }

    /// Ends the agent and returns when it is gone.
    pub async fn stop(&self) {
        self.holder.set(None);
        let _ = self.queue(control_line(&Order::Close));
        // An error means that the connection is gone already.
        let _ = self.alive.clone().wait_for(|alive| !alive).await;
    }

    fn queue(&self, line: String) -> Result<()> {
        self.lines.send(line).ok().context("the process is gone")
    }
}

fn send_printed(Record { pipe, line }: Record, entries: Option<Spooled>, output: &mpsc::UnboundedSender<Output>) {
    let _ = match pipe {
        Pipe::Output => output.send(match entries {
            Some(entries) => Output::LongAnswer { line, entries: Entries::Spooled(entries) },
            None => Output::Line(line),
        }),
        Pipe::Error => output.send(Output::ErrorLine(line)),
        Pipe::Input => return,
    };
}

/// What one agent may bring into the memory of the host.
struct Share {
    room: Arc<Semaphore>,
    /// So much still comes in without room.
    free_kilobytes: usize,
}

impl Share {
    /// Waits for room for a line that takes so many bytes. Returns nothing if the line comes in without it.
    async fn take(&mut self, bytes: usize) -> Option<OwnedSemaphorePermit> {
        // A longer line than the whole room comes in alone.
        let kilobytes = (bytes / 1024 + 1).min(ROOM_KILOBYTES);
        let wanted = kilobytes.try_into().expect("the room is small");
        // The last free line can be longer than the rest. If it waited, the buffer of the socket could stay full.
        let is_free = self.free_kilobytes > 0;
        let wait = if is_free { Duration::ZERO } else { limit("HC_KEEPER_NO_ROOM_MS", NO_ROOM_LIMIT) };
        if let Ok(room) = timeout(wait, self.room.clone().acquire_many_owned(wanted)).await {
            return Some(room.expect("nobody closes the room"));
        }
        if !is_free {
            self.free_kilobytes = FREE_KILOBYTES;
        }
        self.free_kilobytes = self.free_kilobytes.saturating_sub(kilobytes);
        None
    }
}

/// Returns the note about the end, if the keeper told it.
async fn read_live(
    mut lines: Incoming<BufReader<Reader>>,
    output: &mpsc::UnboundedSender<Output>,
    mut share: Share,
) -> Option<String> {
    while let Ok(Some(line)) = lines.next().await {
        match Frame::parse(&line.text) {
            Some(Frame::Control(Report::Exited { note })) => return Some(note),
            Some(Frame::Record(record)) => {
                let in_memory = line.entries.as_ref().map_or(0, Spooled::bytes_in_memory);
                let taken = share.take(record.line.len() + in_memory).await;
                send_printed(record, line.entries, output);
                if let Some(room) = taken {
                    let _ = output.send(Output::Room(room));
                }
            }
            Some(Frame::Control(Report::Typed { typed })) => {
                let _ = output.send(Output::Typed(typed));
            }
            _ => {}
        }
    }
    None
}

/// Ends when the host drops the process or the connection is gone.
async fn write(mut writer: Writer, mut lines: mpsc::UnboundedReceiver<String>, mut alive: watch::Receiver<bool>) {
    loop {
        let gone = async {
            let _ = alive.wait_for(|alive| !alive).await;
        };
        let line = tokio::select! {
            line = lines.recv() => line,
            () = gone => return,
        };
        let Some(line) = line else { return };
        if writer.write_all(line.as_bytes()).await.is_err() {
            return;
        }
    }
}
