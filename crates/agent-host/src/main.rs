use std::{
    env,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use circus_host::{
    agents::{AgentSpec, Protocol, known_agents},
    extensions::{Extension, write_bridge},
    history::Store,
    journal::Journal,
    keeper::{self, Door, Keepers},
    schema::Schema,
    server::{self, Host},
    summaries::SettingsFile,
};
use tokio::net::TcpListener;

const DEFAULT_ADDRESS: &str = "127.0.0.1:41786";
const DEFAULT_JOURNAL_FOLDER: &str = ".local/journal";
const DEFAULT_HISTORY: &str = ".local/history.sqlite";
const DEFAULT_SETTINGS: &str = ".local/settings.json";
const USAGE: &str = "usage: circus-host [keep <folder> <session>]";

fn main() -> Result<()> {
    share_one_heap();
    run()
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
async fn run() -> Result<()> {
    let arguments: Vec<_> = env::args().skip(1).collect();
    let arguments: Vec<_> = arguments.iter().map(String::as_str).collect();
    match arguments[..] {
        [] => host().await,
        ["keep", folder, session] => keeper::serve(Path::new(folder), session).await,
        _ => bail!(USAGE),
    }
}

async fn host() -> Result<()> {
    let address = env::var("CIRCUS_HOST_ADDRESS").unwrap_or_else(|_| DEFAULT_ADDRESS.to_owned());
    let folder =
        env::var_os("CIRCUS_JOURNAL").map_or_else(|| DEFAULT_JOURNAL_FOLDER.into(), PathBuf::from);
    let history =
        env::var_os("CIRCUS_HISTORY").map_or_else(|| DEFAULT_HISTORY.into(), PathBuf::from);
    let settings =
        env::var_os("CIRCUS_SETTINGS").map_or_else(|| DEFAULT_SETTINGS.into(), PathBuf::from);

    let extensions: Vec<_> = env::var_os("CIRCUS_EXTENSIONS")
        .iter()
        .flat_map(env::split_paths)
        .filter_map(|folder| read_extension(&folder))
        .collect();

    // A second host ends here, before it takes the journal and the sessions of the one that runs.
    let listener = TcpListener::bind(&address)
        .await
        .with_context(|| format!("listen on {address}"))?;

    let sessions = env::var_os("CIRCUS_SESSIONS").map(PathBuf::from);
    let keepers = env::var("CIRCUS_CORE")
        .ok()
        .map(|core| Keepers::of_user(core, sessions))
        .transpose()?;
    let door = keepers
        .as_ref()
        .map(|keepers| Door::open(keepers.folder()))
        .transpose()?;
    let journal = Arc::new(Journal::create(&folder)?);
    println!("Journal: {}", journal.path().display());

    let bridge = write_bridge(history.parent().unwrap_or(Path::new(".")))?;
    let extend = |agent: AgentSpec| match agent.protocol {
        Protocol::PiRpc => agent.extended_by(extensions.clone(), &bridge),
        _ => agent,
    };

    let host = Arc::new(Host::new(
        known_agents(keepers).into_iter().map(extend).collect(),
        journal,
        Arc::new(Schema::pinned()),
        Arc::new(Store::open(&history)?),
        Arc::new(SettingsFile::open(&settings)?),
    ));
    println!("Address: http://{address}/");

    if let Some(door) = door {
        let host = host.clone();
        tokio::spawn(async move { host.answer_door(door).await });
    }

    tokio::select! {
        result = axum::serve(listener, server::router(host.clone())) => result?,
        result = tokio::signal::ctrl_c() => result?,
    }
    host.leave_all().await;
    Ok(())
}

/// A broken extension must not stop the agents. The window reads the same file and shows the problem.
fn read_extension(folder: &Path) -> Option<Extension> {
    Extension::read(folder)
        .inspect_err(|error| eprintln!("An extension failed: {error:#}"))
        .ok()
}
