//! The two programs of this crate: the host, a child of Herdr Core, and the keeper of one session.

use std::{
    env,
    fs::{self, DirBuilder, File, TryLockError},
    io,
    os::unix::fs::DirBuilderExt,
    path::Path,
    sync::Arc,
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use tokio::{net::UnixListener, sync::oneshot, time::sleep};

use crate::{
    agents::{AgentSpec, known_agents},
    extensions::{
        Extensions, Switches,
        commands::{Commands, Reach},
        packages, write_bridge,
    },
    history::Store,
    journal::Journal,
    keeper::{self, Door, Keepers},
    list::List,
    pi::Recordings,
    programs::{self, Programs, System},
    schema::Schema,
    server::{self, Host},
    summaries::SettingsFile,
    waiting::waiting,
};

const USAGE: &str = "usage: host <socket> <folder> <Herdr Core> | keep <folder> <session>";
const PRIVATE: u32 = 0o700;
const LOOK_AGAIN: Duration = Duration::from_millis(50);
/// How long the end of the host waits for a slow disk.
const LAST_LINES_LIMIT: Duration = Duration::from_secs(5);

/// Runs until the program is over. Call it first: it changes how this process uses memory.
pub fn main(arguments: Vec<String>) -> Result<()> {
    share_one_heap();
    let arguments: Vec<_> = arguments.iter().map(String::as_str).collect();
    if let ["host", _, folder, _] = arguments[..] {
        offer_programs(Path::new(folder));
    }
    run(&arguments)
}

/// Everything that the host starts finds the programs of Circus.
fn offer_programs(folder: &Path) {
    let path = env::var("PATH").unwrap_or_default();
    // SAFETY: no other thread runs yet.
    unsafe { env::set_var("PATH", programs::add_to_path(&path, folder)) };
}

/// By default, glibc gives each thread a heap of its own. A chat needs much memory for a moment when it opens,
/// each time on another thread, and most of it stays in the heap of that thread. With one heap the next chat uses it
/// again.
fn share_one_heap() {
    #[cfg(target_env = "gnu")]
    // SAFETY: `mallopt` only sets a number, and no other thread runs yet.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 1);
    }
}

#[tokio::main]
async fn run(arguments: &[&str]) -> Result<()> {
    match arguments {
        ["host", socket, folder, core] => host(Path::new(socket), Path::new(folder), Path::new(core)).await,
        ["keep", folder, session] => keeper::serve(Path::new(folder), session).await,
        _ => bail!(USAGE),
    }
}

/// Serves `socket` until Herdr Core ends. `folder` has everything that the host remembers. `core` is the program of
/// Herdr Core.
async fn host(socket: &Path, folder: &Path, core: &Path) -> Result<()> {
    let mut core_ends = core_ends();
    let _lock = tokio::select! {
        lock = own(folder) => lock?,
        _ = &mut core_ends => return Ok(()),
    };

    let command = core.to_str().context("the path of Herdr Core is not UTF-8")?;
    let keepers = Keepers::new(command.to_owned(), core, folder.join("sessions"))?;
    let door = Door::open(keepers.folder())?;
    let journal = Arc::new(Journal::create(&folder.join("journal"))?);
    println!("Journal: {}", journal.path().display());

    let path = env::var("PATH").unwrap_or_default();
    let programs = Arc::new(Programs::new(folder, &path, System::here()));
    let extensions = Extensions::open(folder.join("extensions.json"), programs.clone());
    let bridge = write_bridge(folder)?;
    let recordings = folder.join("recordings");
    let extend = |agent: AgentSpec| agent.extended_by(extensions.clone(), &bridge).recording_to(recordings.clone());

    let settings = Arc::new(SettingsFile::open(&folder.join("settings.json"))?);
    tokio::spawn(packages::keep(Switches::new(extensions.clone(), settings.clone())));
    if !settings.get().extensions_off.iter().any(|name| name == programs::NAME) {
        let known = extensions.clone();
        tokio::spawn(programs.keep_installed(move || known.read_again()));
    }
    let reach = Reach { core: core.to_owned(), host: socket.to_owned() };
    let commands = Arc::new(Commands::open(folder, settings.clone(), reach)?);

    let store = Arc::new(Store::open(&folder.join("history.sqlite"))?);
    let host = Arc::new(Host::new(
        known_agents(Some(keepers)).into_iter().map(extend).collect(),
        extensions,
        journal.clone(),
        Arc::new(Schema::pinned()),
        store.clone(),
        settings,
    ));
    let answers = host.clone();
    tokio::spawn(async move { answers.answer_door(door).await });
    let listens = host.clone();
    tokio::spawn(async move { listens.follow_helpers().await });
    let watches = host.clone();
    tokio::spawn(async move { watches.follow_shells().await });

    // Herdr Core takes a connection as the sign that the host is ready, so this comes last.
    let listener = listen(socket).with_context(|| format!("listen on {}", socket.display()))?;
    let router = server::router(host.clone())
        .merge(server::commands::router(commands))
        .merge(server::list::router(List::new(folder.join("list.sqlite")), journal.clone()))
        .merge(server::recordings::router(Recordings::new(recordings.clone()), store));
    tokio::select! {
        result = axum::serve(listener, server::service(router)) => result?,
        _ = core_ends => {}
    }
    host.leave_all().await;
    waiting(move || {
        if !journal.flush(LAST_LINES_LIMIT) {
            eprintln!("The disk is too slow for the last lines of the journal");
        }
    })
    .await;
    Ok(())
}

/// Two hosts must not share the journal and the sessions. After a restart of Herdr Core, the host of the former core
/// can still say goodbye to its agents, so the next one waits for it.
async fn own(folder: &Path) -> Result<File> {
    let context = || format!("take {}", folder.display());
    DirBuilder::new().recursive(true).mode(PRIVATE).create(folder).with_context(context)?;
    let lock = File::create(folder.join("lock")).with_context(context)?;
    let mut waits = false;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(TryLockError::WouldBlock) if !waits => {
                eprintln!("Another host has {}. This one waits for its end", folder.display());
                waits = true;
            }
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(error)) => return Err(error).with_context(context),
        }
        sleep(LOOK_AGAIN).await;
    }
}

/// A host that was killed left its socket. Only the owner of the folder comes here.
fn listen(socket: &Path) -> io::Result<UnixListener> {
    match fs::remove_file(socket) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => UnixListener::bind(socket),
    }
}

/// Herdr Core holds the other end of the input and never writes to it. The input ends with the core, also when the
/// core is killed.
fn core_ends() -> oneshot::Receiver<()> {
    let (sender, ends) = oneshot::channel();
    // A thread of its own, because the runtime would wait for a blocked read at its end.
    thread::spawn(move || {
        let _ = io::copy(&mut io::stdin(), &mut io::sink());
        let _ = sender.send(());
    });
    ends
}
