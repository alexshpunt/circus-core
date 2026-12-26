//! The extensions of Circus as the host sees them: whose data it passes on, and which of them the user turned off.
//! The host does not understand the data.

mod installed;

use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::watch;

use crate::summaries::{Settings, SettingsFile};

/// Data that extensions stored in a session. The interface adds it to what it has, by the ID of each entry.
pub const ENTRIES: &str = "_app.circus/entries";
/// Data from the window half of an extension to its half in the agent.
pub const SEND: &str = "_app.circus/session/send";

const BRIDGE: &str = include_str!("bridge.js");

/// The part `circus` of a `package.json`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Extension {
    pub name: String,
    /// The types of the stored entries that it reads. The entries of all extensions of a session can take 100 MB.
    #[serde(default)]
    pub entries: Vec<String>,
    /// The lines of a text that goes to the instructions of each agent while the extension is on.
    #[serde(default)]
    pub instructions: Vec<String>,
}

#[derive(Deserialize)]
struct Package {
    circus: Extension,
}

/// The extensions that the user has now. All copies change together.
#[derive(Clone, Debug, Default)]
pub struct Extensions {
    known: Arc<watch::Sender<Vec<Extension>>>,
    /// Pi keeps its settings there. Empty if nothing can change.
    home: Option<PathBuf>,
}

/// Whether an extension is on, and what the agent has to know while it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Switch {
    pub name: String,
    pub on: bool,
    pub instructions: String,
}

/// The known extensions with the choice of the user.
#[derive(Clone)]
pub struct Switches {
    extensions: Extensions,
    settings: Arc<SettingsFile>,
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
        Self { known: Arc::new(watch::Sender::new(extensions)), home: None }
    }
}

impl Extensions {
    /// The ones among the packages of Pi.
    pub fn installed() -> Self {
        env::home_dir().map(|home| Self::installed_in(&home)).unwrap_or_default()
    }

    pub fn installed_in(home: &Path) -> Self {
        let extensions = Self { home: Some(home.to_owned()), ..Self::default() };
        extensions.read_again();
        extensions
    }

    /// The host works on for days, and the user installs, changes and removes extensions meanwhile.
    pub fn read_again(&self) {
        let Some(home) = &self.home else { return };
        let installed = installed::find(&home.join(".pi/agent"), home);
        self.known.send_if_modified(|known| {
            let is_new = *known != installed;
            *known = installed;
            is_new
        });
    }
}

/// Writes the extension that connects Pi to the host. Pi reads it again when it reloads its extensions.
pub fn write_bridge(folder: &Path) -> Result<PathBuf> {
    let path = folder.join("circus-bridge.js");
    let context = || format!("write {}", path.display());
    fs::create_dir_all(folder).with_context(context)?;
    fs::write(&path, BRIDGE).with_context(context)?;
    // Pi runs in the folder of its project.
    path.canonicalize().with_context(context)
}

impl Switches {
    pub fn new(extensions: Extensions, settings: Arc<SettingsFile>) -> Self {
        Self { extensions, settings }
    }

    /// Both can change what [`Self::current`] returns.
    pub fn follow(&self) -> (watch::Receiver<Settings>, watch::Receiver<Vec<Extension>>) {
        (self.settings.follow(), self.extensions.known.subscribe())
    }

    pub fn current(&self) -> Vec<Switch> {
        let off = self.settings.get().extensions_off;
        let known = self.extensions.known.borrow();
        known
            .iter()
            .map(|extension| Switch {
                name: extension.name.clone(),
                on: !off.contains(&extension.name),
                instructions: extension.instructions.join("\n"),
            })
            .collect()
    }

    /// The instructions of all extensions that are on. Nothing if they have none.
    pub fn instructions(&self) -> Option<String> {
        let switches = self.current().into_iter();
        let texts: Vec<_> = switches
            .filter(|switch| switch.on && !switch.instructions.is_empty())
            .map(|switch| switch.instructions)
            .collect();
        (!texts.is_empty()).then(|| texts.join("\n\n"))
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
