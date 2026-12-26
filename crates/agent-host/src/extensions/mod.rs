//! The extensions of Circus as the host sees them: whose data it passes on, and which of them the user turned off.
//! The host does not understand the data.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::watch;

use crate::summaries::{Settings, SettingsFile};

/// Data that extensions stored in a session. The interface adds it to what it has, by the ID of each entry.
pub const ENTRIES: &str = "_app.circus/entries";
/// Data from the window half of an extension to its half in the agent.
pub const SEND: &str = "_app.circus/session/send";

const BRIDGE: &str = include_str!("bridge.js");

/// The part `circus` of a `package.json`.
#[derive(Clone, Debug, Deserialize)]
pub struct Extension {
    pub name: String,
    /// The types of the stored entries that it reads. The entries of all extensions of a session can take 100 MB.
    #[serde(default)]
    pub entries: Vec<String>,
}

#[derive(Deserialize)]
struct Package {
    circus: Extension,
}

/// Whether an extension is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Switch {
    pub name: String,
    pub on: bool,
}

/// The known extensions with the choice of the user.
#[derive(Clone)]
pub struct Switches {
    extensions: Arc<[Extension]>,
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
    pub fn new(extensions: Vec<Extension>, settings: Arc<SettingsFile>) -> Self {
        Self {
            extensions: extensions.into(),
            settings,
        }
    }

    pub fn follow(&self) -> watch::Receiver<Settings> {
        self.settings.follow()
    }

    pub fn current(&self) -> Vec<Switch> {
        let off = self.settings.get().extensions_off;
        self.extensions
            .iter()
            .map(|Extension { name, .. }| Switch {
                name: name.clone(),
                on: !off.contains(name),
            })
            .collect()
    }

    /// Whether an extension reads this entry. One that is off can be turned on again, so it counts too.
    pub fn want(&self, entry: &Value) -> bool {
        let Some(kind) = entry["customType"].as_str() else {
            return false;
        };
        entry["type"] == "custom"
            && self
                .extensions
                .iter()
                .any(|extension| extension.entries.iter().any(|wanted| wanted == kind))
    }
}
