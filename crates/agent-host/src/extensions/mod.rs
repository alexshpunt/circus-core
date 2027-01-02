//! The extensions of Circus as the host sees them: whose data it passes on, and which of them the user turned off.
//! The host does not understand the data.

pub mod brought;
pub mod commands;
mod installed;
pub mod packages;
pub mod projects;
pub mod skills;

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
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
    projects::{Around, Found, Place},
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

/// The folder for the packages of all extensions, in the folder of the host.
const PACKAGES: &str = "packages";

const BRIDGE: &str = include_str!("bridge.js");
/// The part of the bridge that tells what fills the context.
const CONTEXT: &str = include_str!("circus-context.js");
/// The part of the bridge that asks the host for the records of the memory.
const RECORDS: &str = include_str!("circus-records.js");
/// The part of the bridge that asks the providers for their limits.
const LIMITS: &str = include_str!("circus-limits.js");

/// Without it, agents look for the work of others in the session files of their own kind, and find nothing.
const HISTORY: &str = "Circus keeps the history of all chats of your user with agents of all kinds. When you need what you or \
another agent found, decided or did before, or what a compaction took out of your context, search it first: \
`circus history search port 5432`. Your own session files have only a part of it. `circus --skill history` tells more.";

const MEMORY: &str = "Circus keeps a memory for the agents: decisions with their reasons, facts and lessons, for each project and for all of them. \
Search it when you begin a task and when you need a decision or a fact: `circus memory search payment retry`. Store there what \
another chat of your project needs and cannot see in the code. Before your first change, read `circus --skill memory`.";

const INSTRUCTIONS: &str = "Your user can give instructions to all agents in Circus, and more to those of one project. You have those that count for \
your chat already. When your user wants a rule for the agents of this project or of all projects, change these instructions \
and not a file such as `AGENTS.md`, which is for everybody who works in the repository: read `circus --skill instructions`.";

/// The built-in commands that agents do not find without a text about them.
const TOLD: [(&str, &str); 3] = [("instructions", INSTRUCTIONS), ("memory", MEMORY), ("history", HISTORY)];

/// The part `circus` of a `package.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extension {
    pub name: Name,
    /// The name that the user sees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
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
    /// The user has a folder with extensions there, and Pi keeps its settings there.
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

/// An extension of a project that the user trusts, with the one word about it that counts for a chat.
struct Trusted {
    found: Found,
    on: bool,
}

/// The known extensions with the choice of the user.
#[derive(Clone)]
pub struct Switches {
    extensions: Extensions,
    settings: Arc<SettingsFile>,
    /// The projects around one session, as they are now. Without them, only what counts for all projects is there.
    around: Option<Arc<dyn Fn() -> Around + Send + Sync>>,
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
    /// The ones that the interface left in the file `brought`, those in the folder of the user and among the packages of
    /// Pi, and the programs of the host.
    pub fn open(brought: PathBuf, programs: Arc<Programs>) -> Self {
        let Some(home) = env::home_dir() else { return Self::default() };
        Self::from_places(home, brought, Some(programs))
    }

    pub fn open_in(home: PathBuf, brought: PathBuf) -> Self {
        Self::from_places(home, brought, None)
    }

    fn from_places(home: PathBuf, brought: PathBuf, programs: Option<Arc<Programs>>) -> Self {
        let packages = Packages::new(brought.with_file_name(PACKAGES));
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
            let id = extension.name.to_string();
            let packages = names.map(|name| (name.clone(), packages.tell(&id, name))).collect();
            Told { name: extension.name.clone(), packages }
        };
        self.known.borrow().iter().map(tell).collect()
    }

    /// Whether an extension for all projects has this name. One of a project cannot stand in its place.
    pub fn takes(&self, name: &Name) -> bool {
        let is_known = self.known.borrow().iter().any(|extension| extension.name == *name);
        is_known || commands::is_built_in(name) || self.sources.as_ref().is_some_and(|sources| sources.has_folder(name))
    }

    /// The packages of an extension of a project that the user trusts.
    pub fn packages_of(&self, found: &Found) -> BTreeMap<Name, Installed> {
        let (Some(packages), Ok(extension)) = (self.packages(), Extension::read(&found.folder)) else {
            return BTreeMap::new();
        };
        let id = found.id();
        extension.packages.keys().map(|name| (name.clone(), packages.tell(&id, name))).collect()
    }

    fn packages(&self) -> Option<&Packages> {
        self.sources.as_ref().map(|sources| &sources.packages)
    }
}

impl Sources {
    /// The user can have an extension that has only commands. It needs no `package.json`, so nothing else knows it.
    fn has_folder(&self, name: &Name) -> bool {
        self.home.join(commands::FOLDER).join(name.to_string()).is_dir()
    }

    /// The first extension with a name wins, as in the window.
    fn read(&self) -> Vec<Extension> {
        let brought = read_brought(&self.brought);
        let installed = installed::find(&self.home.join(commands::FOLDER), &self.home.join(".pi/agent"), &self.home);
        let mut names = HashSet::new();
        let programs = self.programs.as_ref().and_then(|programs| programs.extension());
        // Only the host of the user has programs. Another one has no commands either.
        let told = TOLD.map(|(name, text)| tell_about(name, text));
        let known = self.programs.iter().flat_map(|_| told.clone().into_iter().chain([tasks::extension()]));
        let all = brought.into_iter().chain(installed).chain(programs).chain(known);
        all.filter(|extension| names.insert(extension.name.clone())).collect()
    }
}

/// The extensions in the list that the interface left.
fn read_brought(list: &Path) -> Vec<Extension> {
    let list = fs::read_to_string(list).unwrap_or_default();
    // Without a good file they are missing only until the next window brings them again.
    serde_json::from_str(&list).unwrap_or_default()
}

/// Tells the agents about the built-in command with this name.
fn tell_about(command: &str, text: &str) -> Extension {
    let name = Name::try_from(command.to_owned()).expect("it has only small letters");
    let instructions = text.lines().map(str::to_owned).collect();
    Extension { name, title: None, entries: Vec::new(), instructions, packages: BTreeMap::new() }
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
        Self { extensions, settings, around: None, own: None }
    }

    /// The same switches for one session, whose agent also gets these instructions.
    pub fn telling(&self, name: &str, instructions: Option<String>) -> Self {
        let own = instructions.map(|instructions| Switch { name: name.to_owned(), on: true, instructions });
        Self { own, ..self.clone() }
    }

    /// The same switches for one session, which also gets what its projects have.
    pub fn within(&self, around: impl Fn() -> Around + Send + Sync + 'static) -> Self {
        Self { around: Some(Arc::new(around)), ..self.clone() }
    }

    /// Both can change what [`Self::current`] returns.
    pub fn follow(&self) -> (watch::Receiver<Settings>, watch::Receiver<Vec<Extension>>) {
        (self.settings.follow(), self.extensions.known.subscribe())
    }

    pub fn current(&self) -> Vec<Switch> {
        let Settings { instructions, .. } = self.settings.get();
        // An extension name cannot contain an underscore. Send the off switch too: Pi can outlive its host.
        let common = Switch { name: "user_instructions".to_owned(), on: !instructions.trim().is_empty(), instructions };
        let around = self.around.as_ref().map(|around| around());
        let projects = around.as_ref().map(|around| &*around.projects).unwrap_or_default();
        let extensions = self.extension_switches(projects);
        let of_projects = around.map(|Around { instructions, .. }| Switch {
            name: "project_instructions".to_owned(),
            on: !instructions.is_empty(),
            instructions,
        });
        std::iter::once(common).chain(of_projects).chain(extensions).chain(self.own.clone()).collect()
    }

    fn extension_switches(&self, projects: &[Place]) -> Vec<Switch> {
        let settings = self.settings.get();
        let known = self.extensions.known.borrow().clone();
        let for_all = known.iter().map(|extension| {
            let name = extension.name.to_string();
            let on = settings.is_extension_on(&name, projects);
            Switch { on, instructions: self.instructions_of(&name, extension), name }
        });
        let of_projects = self.trusted_in(projects).into_iter().map(|Trusted { found, on }| {
            // The commands work without the part that this reads, and the window shows what is wrong with it.
            let extension = Extension::read(&found.folder).ok();
            let instructions = extension.map(|extension| self.instructions_of(&found.id(), &extension));
            Switch { name: found.name.to_string(), on, instructions: instructions.unwrap_or_default() }
        });
        let mut switches: Vec<_> = for_all.chain(of_projects).collect();
        // Send the off switch too: a Pi can work on without the host that hears how the user takes the trust away.
        let untrusted =
            self.found_in(projects).filter(|found| settings.extensions_trusted.get(&found.folder) != Some(&true));
        for Found { name, .. } in untrusted {
            let name = name.to_string();
            if !switches.iter().any(|switch| switch.name == name) {
                switches.push(Switch { name, on: false, instructions: String::new() });
            }
        }
        switches
    }

    fn found_in(&self, projects: &[Place]) -> impl Iterator<Item = Found> {
        projects.iter().filter_map(|project| project.folder.as_deref()).flat_map(|folder| projects::find(folder).0)
    }

    /// The extensions in the folders of these projects that the user trusts, the ones of the nearest project first.
    fn trusted_in(&self, projects: &[Place]) -> Vec<Trusted> {
        let settings = self.settings.get();
        let mut names = HashSet::new();
        let trusted =
            self.found_in(projects).filter(|found| settings.extensions_trusted.get(&found.folder) == Some(&true));
        let ours = trusted.filter(|found| !self.extensions.takes(&found.name) && names.insert(found.name.clone()));
        let with_choice = ours.map(|found| {
            // The choice for all projects is about another extension with this name.
            let on = settings.choice_for_extension(&found.name.to_string(), projects).unwrap_or(true);
            Trusted { found, on }
        });
        with_choice.collect()
    }

    /// The extensions of these projects that work in them now, the ones of the nearest project first.
    pub fn on_in(&self, projects: &[Place]) -> Vec<Found> {
        self.trusted_in(projects).into_iter().filter(|trusted| trusted.on).map(|trusted| trusted.found).collect()
    }

    /// The names of the extensions for all projects that are off in these ones.
    pub fn off_in(&self, projects: &[Place]) -> Vec<String> {
        let settings = self.settings.get();
        let chosen = projects.iter().filter_map(|project| settings.extensions_in_projects.get(&project.row));
        let names = chosen.flat_map(|own| own.keys()).chain(&settings.extensions_off);
        let names: BTreeSet<_> = names.filter(|name| !settings.is_extension_on(name, projects)).cloned().collect();
        names.into_iter().collect()
    }

    pub fn wants_limits(&self) -> bool {
        self.settings.get().provider_limits
    }

    /// Each extension that is on, with the name of the folder for its packages. Those of projects count as long as the
    /// user trusts them, because another project can have its own choice.
    fn wanting_packages(&self) -> Vec<(String, Extension)> {
        let settings = self.settings.get();
        let chosen = settings.extensions_in_projects.values();
        let on_somewhere: HashSet<_> = chosen.flatten().filter(|(_, on)| **on).map(|(name, _)| name).collect();
        let mut wanting: Vec<_> =
            self.extensions.known.borrow().iter().map(|one| (one.name.to_string(), one.clone())).collect();
        wanting.retain(|(name, _)| !settings.extensions_off.contains(name) || on_somewhere.contains(name));
        let trusted = settings.extensions_trusted.iter().filter(|(_, is_trusted)| **is_trusted);
        wanting.extend(trusted.filter_map(|(folder, _)| {
            let extension = Extension::read(folder).ok()?;
            let found = Found { name: extension.name.clone(), title: None, folder: folder.clone() };
            Some((found.id(), extension))
        }));
        wanting
    }

    fn instructions_of(&self, id: &str, extension: &Extension) -> String {
        match self.extensions.packages() {
            Some(packages) => packages.complete(id, extension),
            None => extension.instructions.join("\n"),
        }
    }

    /// The instructions of the user, the active extensions and this session. Nothing if they have none.
    pub fn instructions(&self) -> Option<String> {
        joined(self.current())
    }

    /// The ones of the extensions alone that are on in these projects.
    pub fn of_extensions(&self, projects: &[Place]) -> Option<String> {
        joined(self.extension_switches(projects))
    }

    /// What an agent has to know on top of the extensions for all projects, if it knows those already.
    pub fn of_projects(&self, projects: &[Place]) -> Option<String> {
        let for_all = self.extension_switches(&[]);
        let was_on = |name: &str| for_all.iter().any(|switch| switch.on && switch.name == name);
        let (on, off): (Vec<_>, Vec<_>) = self.extension_switches(projects).into_iter().partition(|switch| switch.on);
        let off: Vec<_> = off.into_iter().map(|switch| switch.name).filter(|name| was_on(name)).collect();
        let on = joined(on.into_iter().filter(|switch| !was_on(&switch.name)).collect());
        let off = (!off.is_empty()).then(|| {
            format!("Your user turned these extensions off in this project, so do not use them: {}.", off.join(", "))
        });
        let texts: Vec<_> = off.into_iter().chain(on).collect();
        (!texts.is_empty()).then(|| texts.join("\n\n"))
    }

    /// Whether an extension reads this entry. One that is off can be turned on again, so it counts too.
    pub fn want(&self, entry: &Value) -> bool {
        let (Some(kind), true) = (entry["customType"].as_str(), entry["type"] == "custom") else {
            return false;
        };
        let reads = |extension: &Extension| extension.entries.iter().any(|wanted| wanted == kind);
        if self.extensions.known.borrow().iter().any(reads) {
            return true;
        }
        // The same entry of another project does not disturb, and a session can have thousands of them.
        let settings = self.settings.get();
        let trusted = settings.extensions_trusted.iter().filter(|(_, is_trusted)| **is_trusted);
        trusted.filter_map(|(folder, _)| Extension::read(folder).ok()).any(|extension| reads(&extension))
    }
}
