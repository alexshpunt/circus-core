//! The two programs of this crate: the host, a child of Circus Core, and the keeper of one session.

use std::{
    env,
    fs::{File, TryLockError},
    io,
    path::{self, Path},
    sync::Arc,
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use axum::middleware::from_fn_with_state;
use jiff::ZonedDateTime;
use tokio::{sync::oneshot, time::sleep};

use crate::{
    agents::{AgentSpec, known_agents},
    clowns::{CLOWNS, Clowns},
    codemode,
    extensions::{
        Extensions, Switches, brought,
        commands::{Commands, Reach},
        packages, write_bridge,
    },
    forks::{FORKS, Forks},
    history::Store,
    home::Home,
    instructions::{INSTRUCTIONS, Instructions},
    journal::Journal,
    keeper::{self, Door, Keepers},
    later::{self, Hooks},
    list::List,
    mcp::{Homes, Servers},
    memory::{MEMORY, Memory},
    pi::Recordings,
    platform,
    programs::{self, Programs, System},
    registered::Places,
    routines::{ROUTINES, Routines},
    schema::Schema,
    server::{self, Host, at_home, extensions::Scopes, history, listeners, recall::Recaller, runs::Runner},
    summaries::SettingsFile,
    tasks::{Linear, TASKS, Tasks},
    waiting::waiting,
    work::{Topic, Work},
};

const USAGE: &str = "usage: host <socket> <folder> <Circus Core> | keep <folder> <session> | later <socket> <agent>";
/// What the file of the work has in it.
const TOPICS: &[Topic] = &[CLOWNS, FORKS, INSTRUCTIONS, MEMORY, ROUTINES, TASKS];
const LOOK_AGAIN: Duration = Duration::from_millis(50);
/// In the home of the user, with a folder for each clown.
const CLOWN_HOMES: &str = ".circus/clowns";
/// How long the end of the host waits for a slow disk.
const LAST_LINES_LIMIT: Duration = Duration::from_secs(5);

/// Runs until the program is over. Call it first: it changes how this process uses memory.
pub fn main(arguments: Vec<String>) -> Result<()> {
    platform::share_one_heap();
    let arguments: Vec<_> = arguments.iter().map(String::as_str).collect();
    run(&arguments)
}

#[tokio::main]
async fn run(arguments: &[&str]) -> Result<()> {
    match arguments {
        ["host", socket, folder, core] => host(Path::new(socket), Path::new(folder), Path::new(core)).await,
        ["keep", folder, session] => keeper::serve(Path::new(folder), session).await,
        ["later", socket, agent] => {
            later::ask(Path::new(socket), agent).await;
            Ok(())
        }
        _ => bail!(USAGE),
    }
}

/// Serves `socket` until Circus Core ends. `folder` has everything that the host remembers. `core` is the program of
/// Circus Core.
async fn host(socket: &Path, folder: &Path, core: &Path) -> Result<()> {
    let mut core_ends = core_ends();
    let _lock = tokio::select! {
        lock = own(folder) => lock?,
        _ = &mut core_ends => return Ok(()),
    };

    let command = core.to_str().context("the path of Circus Core is not UTF-8")?;
    let keepers = Keepers::new(command.to_owned(), core, folder.join("sessions"))?;
    let door = Door::open(keepers.folder())?;
    let journal = Arc::new(Journal::create(&folder.join("journal"))?);
    println!("Journal: {}", journal.path().display());

    let programs = Arc::new(Programs::new(folder, System::here()));
    let extensions = Extensions::open(folder.join(brought::LIST), programs.clone());
    let bridge = write_bridge(folder)?;
    let hooks = Arc::new(Hooks::open(command, socket, folder)?);
    let recordings = folder.join("recordings");
    // An agent runs in the folder of its project.
    let whole_folder = path::absolute(folder)?;
    let homes = Homes::here().context("find the home of the user")?;
    let servers = Arc::new(Servers::new(&whole_folder, programs.codemode(), homes, journal.clone()));
    let places = codemode::Places {
        program: programs.codemode(),
        calls: socket.to_owned(),
        opencode_plugin: codemode::write_opencode_plugin(folder)?,
        codex_models: whole_folder.join("codex-models.json"),
        codex_launcher: codemode::write_codex_launcher(&whole_folder, &programs.codemode())?,
        servers: servers.clone(),
    };
    let work = Arc::new(Work::new(folder.join("work.sqlite"), TOPICS, journal.clone()));
    tokio::spawn(work.clone().keep_safe());
    let homes = env::home_dir().context("find the home of the user")?.join(CLOWN_HOMES);
    let clowns = Arc::new(Clowns::new(work.clone(), homes));
    let routines = Arc::new(Routines::new(work.clone(), Arc::new(ZonedDateTime::now)));

    let settings = Arc::new(SettingsFile::open(&folder.join("settings.json"))?);
    tokio::spawn(packages::keep(Switches::new(extensions.clone(), settings.clone())));
    if !settings.get().extensions_off.iter().any(|name| name == programs::NAME) {
        let known = extensions.clone();
        tokio::spawn(programs.clone().keep_installed(move || known.read_again()));
    }
    // An agent keeps its own copy of a server that does not work here, so the states must be known before the settings open.
    servers.check_all().unwrap_or_else(|error| eprintln!("Cannot check the MCP servers: {error:#}"));
    let former = servers.clone();
    tokio::spawn(async move { former.clean().await });
    let reach = Reach { core: core.to_owned(), host: socket.to_owned() };
    let commands = Arc::new(Commands::open(folder, settings.clone(), reach)?);
    let store = Arc::new(Store::open(&folder.join("history.sqlite"))?);
    let memory = Memory::new(work.clone());
    let changes = settings.follow();
    let recaller = Arc::new(Recaller::new(commands.clone(), memory.clone(), hooks.clone()));
    let registered = Arc::new(Places::new(
        known_agents(None).into_iter().map(|agent| agent.id).collect(),
        &env::home_dir().context("find the home of the user")?,
        &whole_folder,
        settings.clone(),
    ));
    let list = Arc::new(List::new(folder.join("list.sqlite")));
    let forks = Arc::new(Forks::new(work.clone(), list.clone()));
    let instructions = Arc::new(
        Instructions::new(
            work.clone(),
            settings.clone(),
            list.clone(),
            store.clone(),
            Some(keepers.clone()),
            clowns.clone(),
        )
        .with_extensions(Switches::new(extensions.clone(), settings.clone())),
    );
    let scopes = Scopes {
        extensions: extensions.clone(),
        settings: settings.clone(),
        instructions: instructions.clone(),
        list: list.clone(),
        keepers: keepers.clone(),
    };
    let listeners = Arc::new(listeners::Extensions::new(commands.clone(), store.clone(), scopes.clone()));
    let linear = Linear::new(programs.linear());
    let tasks =
        Arc::new(Tasks::new(work.clone(), list.clone(), store.clone(), Some(keepers.clone()), clowns.clone(), linear));
    let home = Arc::new(Home::new(instructions.clone(), keepers.clone()));
    let of_agents = (
        extensions.clone(),
        clowns.clone(),
        routines.clone(),
        recaller.clone(),
        tasks.clone(),
        recordings.clone(),
        instructions.clone(),
        home.clone(),
    );
    let extend = move |agent: AgentSpec| {
        let (extensions, clowns, routines, recaller, tasks, recordings, instructions, home) = &of_agents;
        let agent = agent.extended_by(extensions.clone(), &bridge).instructed_in(&whole_folder);
        agent
            .recording_to(recordings.clone())
            .with_codemode(&places)
            .adapted_by(programs.clone())
            .with_clowns(clowns.clone())
            .with_instructions(instructions.clone())
            .with_forks(forks.clone())
            .with_routines(routines.clone())
            .with_recall(recaller.clone())
            .with_hooks(hooks.clone())
            .with_listeners(listeners.clone())
            .with_tasks(tasks.clone())
            .with_home(home.clone())
    };
    tokio::spawn(tasks.clone().follow());
    tokio::spawn(tasks.clone().follow_linear());
    let of_product = known_agents(Some(keepers.clone())).into_iter().map(&extend).collect();
    let own_keepers = keepers.clone();
    let host = Host::new(of_product, extensions, journal.clone(), Arc::new(Schema::pinned()), store.clone(), settings);
    let host =
        Arc::new(host.with_registered(registered, move |agent| {
            extend(AgentSpec::of_registered(agent, Some(own_keepers.clone())))
        }));
    host.empty_old_pictures(list.clone());
    store.clear_unused_soon();
    store.index_soon();
    let answers = host.clone();
    tokio::spawn(async move { answers.answer_door(door).await });
    let listens = host.clone();
    tokio::spawn(async move { listens.follow_helpers().await });
    let watches = host.clone();
    tokio::spawn(async move { watches.follow_shells().await });

    tokio::spawn(recaller.clone().keep_meanings(changes));

    let runner = Runner::new(host.clone(), clowns.clone(), routines.clone(), keepers.clone());
    tokio::spawn(runner.clone().keep_time());

    // Circus Core takes a connection as the sign that the host is ready, so this comes last.
    let listener = platform::listen(socket).with_context(|| format!("listen on {}", socket.display()))?;
    let chats = || history::Shared { host: host.clone(), list: list.clone(), clowns: clowns.clone() };
    let of_agents = server::tasks::router(tasks.clone()).merge(history::router(chats())).merge(server::memory::router(
        chats(),
        memory.clone(),
        recaller.clone(),
        folder,
    ));
    let asks_home = Arc::new(at_home::Shared { home, host: host.clone() });
    let router = server::router(host.clone())
        .merge(server::afar::router(chats(), of_agents.clone()))
        .merge(of_agents.layer(from_fn_with_state(asks_home, at_home::ask_home)))
        .merge(server::clowns::router(clowns.clone(), keepers.clone(), runner.clone()))
        .merge(server::clowns::makers(tasks.clone(), list.clone(), keepers.clone(), runner.clone()))
        .merge(server::routines::router(clowns.clone(), routines, runner.clone(), keepers))
        .merge(server::commands::router(commands, scopes.clone()))
        .merge(server::extensions::router(scopes))
        .merge(server::list::router(list.clone(), journal.clone(), store.clone()))
        .merge(server::instructions::router(
            host.clone(),
            list.clone(),
            clowns.clone(),
            instructions,
            memory.clone(),
            tasks.clone(),
        ))
        .merge(server::mcp::router(servers.clone()))
        .merge(server::recordings::router(Recordings::new(recordings.clone()), store));
    tokio::select! {
        result = axum::serve(listener, server::service(router)) => result?,
        _ = core_ends => {}
    }
    // Else the end of the agents looks like a failure of the runs.
    runner.leave_all();
    host.leave_all().await;
    waiting(move || {
        if !journal.flush(LAST_LINES_LIMIT) {
            eprintln!("The disk is too slow for the last lines of the journal");
        }
    })
    .await;
    Ok(())
}

/// Two hosts must not share the journal and the sessions. After a restart of Circus Core, the host of the former core
/// can still say goodbye to its agents, so the next one waits for it.
async fn own(folder: &Path) -> Result<File> {
    let context = || format!("take {}", folder.display());
    platform::create_private_folder(folder).with_context(context)?;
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

/// Circus Core holds the other end of the input and never writes to it. The input ends with the core, also when the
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
