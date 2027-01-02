//! The extensions of Circus as the host sees them: whose data it passes on, and which of them the user turned off.
//! The host does not understand the data.

pub mod brought;
pub mod commands;
mod installed;
pub mod packages;

use std::{
    collections::{BTreeMap, HashSet},
    env, fs,
    path::{self, Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::watch;

use self::{
    brought::{Brought, write_files},
    packages::{Installed, Packages},
};
use crate::{
    name::Name,
    programs::Programs,
    stored::write_json,
    summaries::{Settings, SettingsFile},
    tasks,
};

/// Data that extensions stored in a session. The interface adds it to what it has, by the ID of each entry.
pub const ENTRIES: &str = "_app.circus/entries";
/// Data from the window half of an extension to its half in the agent.
pub const SEND: &str = "_app.circus/session/send";

const BRIDGE: &str = include_str!("bridge.js");
/// The part of the bridge that tells what fills the context.
const CONTEXT: &str = include_str!("circus-context.js");
/// The part of the bridge that asks the host for the records of the memory.
const RECORDS: &str = include_str!("circus-records.js");
/// The part of the bridge that asks the providers for their limits.
const LIMITS: &str = include_str!("circus-limits.js");

/// Without it, agents look for the work of others in the session files of their own kind, and find nothing.
const HISTORY: &str =
    "Circus keeps the history of all chats of your user with agents of all kinds. When you need what you or \
another agent found, decided or did before, search it first. Your own session files have only a part of it.

- `circus history search port 5432` finds the messages and steps with all these words, so take few and exact ones. `--own` \
searches only your own chat, also what a compaction took out of your context.
- `circus history show <id>` shows a result whole, with the steps around it.";

const MEMORY: &str =
    "Circus keeps a memory for the agents: decisions with their reasons, facts and lessons. Each project has its own, which \
only the agents in this project read, and the global memory is for all agents. What you store there stays when your chat ends.

- `circus memory search payment retry` finds records of your project about a subject. Search when you begin a task, before you store \
something, and when you need a decision or a fact: a record is shorter and more certain than the history of a chat. \
`circus memory show m12` shows a record whole.
- `circus memory add` stores what another chat of your project needs and cannot see in the code, with its source. Correct a \
record that is wrong with `circus memory edit`. Before the first change, run `circus memory add --help`.";

const INSTRUCTIONS: &str =
    "Your user can give instructions to all agents in Circus: one text for all projects, and one for each project. You have \
those that count for your chat already.

- When your user wants a rule for the agents of this project, or of all projects, change these instructions: \
`circus instructions show` prints them with their versions, and `circus instructions edit` changes them. The change counts at \
once for all agents, and your user sees it in the chat with an Undo. So change only what your user wants.
- A file such as `AGENTS.md` belongs to the repository, and its rules are for everybody who works there.";

/// The built-in commands that agents do not find without a text about them.
const TOLD: [(&str, &str); 3] = [("instructions", INSTRUCTIONS), ("memory", MEMORY), ("history", HISTORY)];

/// The part `circus` of a `package.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extension {
    pub name: Name,
    /// The types of the stored entries that it reads. The entries of all extensions of a session can take 100 MB.
    #[serde(default)]
    pub entries: Vec<String>,
    /// The lines of a text that goes to the instructions of each agent while the extension is on.
    #[serde(default)]
    pub instructions: Vec<String>,
    /// What it needs on each machine. The instructions can name the folder of a package, such as `{studio}`.
    #[serde(default)]
    pub packages: BTreeMap<Name, packages::Package>,
}

#[derive(Deserialize)]
struct Package {
    circus: Extension,
}

/// The connection of an interface. It lives as long as one of its copies.
#[derive(Clone, Debug, Default)]
pub struct Interface(Arc<()>);

/// The interface whose extensions the host has.
#[derive(Debug, Default)]
struct Holder {
    interface: Weak<()>,
    version: u64,
}

impl Holder {
    /// Two apps of different versions can be open. The older one must not take back what the newer one brought. An
    /// interface can go back to an earlier version of itself.
    fn gives_way_to(&self, interface: &Interface, version: u64) -> bool {
        let is_gone = self.interface.strong_count() == 0;
        is_gone || self.interface.as_ptr() == Arc::as_ptr(&interface.0) || version >= self.version
    }
}

/// The extensions that the user has now. All copies change together.
#[derive(Clone, Debug, Default)]
pub struct Extensions {
    known: Arc<watch::Sender<Vec<Extension>>>,
    /// Empty if nothing can change.
    sources: Option<Sources>,
    /// Several windows can bring their extensions at the same time, and each one replaces files.
    holder: Arc<Mutex<Holder>>,
}

/// Where the host finds the extensions.
#[derive(Clone, Debug)]
struct Sources {
    /// The ones that the interface brings with it. An agent can start while no window is open, so they are in a file.
    brought: PathBuf,
    /// Pi keeps its settings there.
    home: PathBuf,
    packages: Packages,
    /// The host itself tells the agents about these.
    programs: Option<Arc<Programs>>,
}

/// Whether an extension is on, and what the agent has to know while it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Switch {
    pub name: String,
    pub on: bool,
    pub instructions: String,
}

/// An extension as an interface asks for it.
#[derive(Debug, Serialize)]
pub struct Told {
    name: Name,
    packages: BTreeMap<Name, Installed>,
}

/// The known extensions with the choice of the user.
#[derive(Clone)]
pub struct Switches {
    extensions: Extensions,
    settings: Arc<SettingsFile>,
    /// The instructions of the projects around one session, as they are now. Empty if there are none.
    projects: Option<Arc<dyn Fn() -> String + Send + Sync>>,
    /// What only the agent of one session has to know. The user cannot turn it off.
    own: Option<Switch>,
}

impl Extension {
    pub fn read(folder: &Path) -> Result<Self> {
        let path = folder.join("package.json");
        let context = || format!("read {}", path.display());
        let text = fs::read_to_string(&path).with_context(context)?;
        let package: Package = serde_json::from_str(&text).with_context(context)?;
        Ok(package.circus)
    }
}

impl From<Vec<Extension>> for Extensions {
    fn from(extensions: Vec<Extension>) -> Self {
        Self { known: Arc::new(watch::Sender::new(extensions)), ..Self::default() }
    }
}

impl Extensions {
    /// The ones that the interface left in the file `brought`, the ones among the packages of Pi, and the programs of
    /// the host.
    pub fn open(brought: PathBuf, programs: Arc<Programs>) -> Self {
        let Some(home) = env::home_dir() else { return Self::default() };
        Self::from_places(home, brought, Some(programs))
    }

    pub fn open_in(home: PathBuf, brought: PathBuf) -> Self {
        Self::from_places(home, brought, None)
    }

    fn from_places(home: PathBuf, brought: PathBuf, programs: Option<Arc<Programs>>) -> Self {
        let packages = Packages::new(brought.with_file_name("packages"));
        let sources = Sources { brought, home, packages, programs };
        let extensions = Self { sources: Some(sources), ..Self::default() };
        extensions.read_again();
        extensions
    }

    /// The host works on for days, and the user installs, changes and removes extensions meanwhile.
    pub fn read_again(&self) {
        let Some(sources) = &self.sources else { return };
        let found = sources.read();
        self.known.send_if_modified(|known| {
            let is_new = *known != found;
            *known = found;
            is_new
        });
    }

    /// Takes the extensions that an interface brings, in place of the ones that are there. Those of a newer interface
    /// stay as long as it is connected.
    pub fn bring(&self, brought: &[Brought], interface: &Interface, version: u64) -> Result<()> {
        let sources = self.sources.as_ref().context("the extensions of this host do not change")?;
        let mut holder = self.holder.lock().expect("no code panics while it replaces the files");
        if !holder.gives_way_to(interface, version) {
            return Ok(());
        }
        write_files(&sources.brought.with_file_name(brought::FOLDER), brought)?;
        let extensions: Vec<_> = brought.iter().map(|brought| &brought.extension).collect();
        write_json(&sources.brought, &extensions)?;
        *holder = Holder { interface: Arc::downgrade(&interface.0), version };
        self.read_again();
        Ok(())
    }

    pub fn tell(&self) -> Vec<Told> {
        let Some(packages) = self.packages() else { return Vec::new() };
        let tell = |extension: &Extension| {
            let names = extension.packages.keys();
            let packages = names.map(|name| (name.clone(), packages.tell(&extension.name, name))).collect();
            Told { name: extension.name.clone(), packages }
        };
        self.known.borrow().iter().map(tell).collect()
    }

    fn packages(&self) -> Option<&Packages> {
        self.sources.as_ref().map(|sources| &sources.packages)
    }
}

impl Sources {
    /// The first extension with a name wins, as in the window.
    fn read(&self) -> Vec<Extension> {
        let brought = fs::read_to_string(&self.brought).unwrap_or_default();
        // Without a good file they are missing only until the next window brings them again.
        let brought: Vec<Extension> = serde_json::from_str(&brought).unwrap_or_default();
        let installed = installed::find(&self.home.join(".pi/agent"), &self.home);
        let mut names = HashSet::new();
        let programs = self.programs.as_ref().and_then(|programs| programs.extension());
        // Only the host of the user has programs. Another one has no commands either.
        let told = TOLD.map(|(name, text)| tell_about(name, text));
        let known = self.programs.iter().flat_map(|_| told.clone().into_iter().chain([tasks::extension()]));
        let all = brought.into_iter().chain(installed).chain(programs).chain(known);
        all.filter(|extension| names.insert(extension.name.clone())).collect()
    }
}

/// Tells the agents about the built-in command with this name.
fn tell_about(command: &str, text: &str) -> Extension {
    let name = Name::try_from(command.to_owned()).expect("it has only small letters");
    let instructions = text.lines().map(str::to_owned).collect();
    Extension { name, entries: Vec::new(), instructions, packages: BTreeMap::new() }
}

/// Writes the extension that connects Pi to the host. Pi reads it again when it reloads its extensions.
pub fn write_bridge(folder: &Path) -> Result<PathBuf> {
    let path = folder.join("circus-bridge.js");
    let context = || format!("write {}", path.display());
    fs::create_dir_all(folder).with_context(context)?;
    // The bridge loads these parts by their names.
    fs::write(folder.join("circus-context.js"), CONTEXT).with_context(context)?;
    fs::write(folder.join("circus-limits.js"), LIMITS).with_context(context)?;
    fs::write(folder.join("circus-records.js"), RECORDS).with_context(context)?;
    fs::write(&path, BRIDGE).with_context(context)?;
    // Pi runs in the folder of its project.
    path::absolute(&path).with_context(context)
}

/// Nothing if no switch that is on has a text.
fn joined(switches: Vec<Switch>) -> Option<String> {
    let texts = switches.into_iter().filter(|switch| switch.on && !switch.instructions.is_empty());
    let texts: Vec<_> = texts.map(|switch| switch.instructions).collect();
    (!texts.is_empty()).then(|| texts.join("\n\n"))
}

impl Switches {
    pub fn new(extensions: Extensions, settings: Arc<SettingsFile>) -> Self {
        Self { extensions, settings, projects: None, own: None }
    }

    /// The same switches for one session, whose agent also gets these instructions.
    pub fn telling(&self, name: &str, instructions: Option<String>) -> Self {
        let own = instructions.map(|instructions| Switch { name: name.to_owned(), on: true, instructions });
        Self { own, ..self.clone() }
    }

    /// The same switches for one session, whose agent also gets the instructions of its projects.
    pub fn within(&self, projects: impl Fn() -> String + Send + Sync + 'static) -> Self {
        Self { projects: Some(Arc::new(projects)), ..self.clone() }
    }

    /// Both can change what [`Self::current`] returns.
    pub fn follow(&self) -> (watch::Receiver<Settings>, watch::Receiver<Vec<Extension>>) {
        (self.settings.follow(), self.extensions.known.subscribe())
    }

    pub fn current(&self) -> Vec<Switch> {
        let Settings { instructions, .. } = self.settings.get();
        // An extension name cannot contain an underscore. Send the off switch too: Pi can outlive its host.
        let common = Switch { name: "user_instructions".to_owned(), on: !instructions.trim().is_empty(), instructions };
        let projects = self.projects.as_ref().map(|projects| projects()).map(|instructions| Switch {
            name: "project_instructions".to_owned(),
            on: !instructions.is_empty(),
            instructions,
        });
        std::iter::once(common).chain(projects).chain(self.extension_switches()).chain(self.own.clone()).collect()
    }

    fn extension_switches(&self) -> Vec<Switch> {
        let off = self.settings.get().extensions_off;
        let known = self.extensions.known.borrow();
        let switches = known.iter().map(|extension| {
            let name = extension.name.to_string();
            Switch { on: !off.contains(&name), name, instructions: self.instructions_of(extension) }
        });
        switches.collect()
    }

    pub fn wants_limits(&self) -> bool {
        self.settings.get().provider_limits
    }

    fn on(&self) -> Vec<Extension> {
        let off = self.settings.get().extensions_off;
        let mut extensions = self.extensions.known.borrow().clone();
        extensions.retain(|extension| !off.contains(&extension.name.to_string()));
        extensions
    }

    fn instructions_of(&self, extension: &Extension) -> String {
        match self.extensions.packages() {
            Some(packages) => packages.complete(extension),
            None => extension.instructions.join("\n"),
        }
    }

    /// The instructions of the user, the active extensions and this session. Nothing if they have none.
    pub fn instructions(&self) -> Option<String> {
        joined(self.current())
    }

    /// The ones of the active extensions alone.
    pub fn of_extensions(&self) -> Option<String> {
        joined(self.extension_switches())
    }

    /// Whether an extension reads this entry. One that is off can be turned on again, so it counts too.
    pub fn want(&self, entry: &Value) -> bool {
        let Some(kind) = entry["customType"].as_str() else {
            return false;
        };
        let known = self.extensions.known.borrow();
        entry["type"] == "custom" && known.iter().any(|extension| extension.entries.iter().any(|wanted| wanted == kind))
    }
}
