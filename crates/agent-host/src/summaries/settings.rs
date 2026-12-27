//! What the user chose for the lines about the work and for the extensions. The file belongs to the machine, as
//! the history does.

use std::{
    collections::BTreeMap,
    fs,
    num::NonZeroUsize,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use super::models::small_model;

const PART_SIZE: NonZeroUsize = NonZeroUsize::new(10).unwrap();
/// A line needs little thought.
const FIRST_EFFORT: &str = "low";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub summaries: Summaries,
    /// The names of the extensions that the user turned off.
    pub extensions_off: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Summaries {
    pub enabled: bool,
    /// Without it, the host uses its own.
    pub prompt: Option<String>,
    /// A block with more calls gets a line for each part with this number of calls.
    pub part_size: NonZeroUsize,
    pub agents: BTreeMap<String, Choice>,
}

impl Default for Summaries {
    fn default() -> Self {
        Self { enabled: true, prompt: None, part_size: PART_SIZE, agents: BTreeMap::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    pub model: String,
    pub effort: String,
    /// Stands in place of the common prompt.
    #[serde(default)]
    pub prompt: Option<String>,
}

pub struct SettingsFile {
    path: PathBuf,
    current: watch::Sender<Settings>,
}

impl SettingsFile {
    pub fn open(path: &Path) -> Result<Self> {
        let settings = if path.exists() {
            let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
            serde_json::from_str(&text).with_context(|| format!("read {}", path.display()))?
        } else {
            Settings::default()
        };
        Ok(Self { path: path.to_owned(), current: watch::Sender::new(settings) })
    }

    pub fn get(&self) -> Settings {
        self.current.borrow().clone()
    }

    pub fn follow(&self) -> watch::Receiver<Settings> {
        self.current.subscribe()
    }

    pub fn set(&self, settings: Settings) -> Result<()> {
        self.write(&settings)?;
        self.current.send_replace(settings);
        Ok(())
    }

    /// Chooses a small model for an agent when it tells its models for the first time.
    pub fn learn(&self, agent: &str, options: &serde_json::Value) -> Result<()> {
        let mut settings = self.get();
        if settings.summaries.agents.contains_key(agent) {
            return Ok(());
        }
        let Some(model) = small_model(options) else {
            return Ok(());
        };
        let choice = Choice { model, effort: FIRST_EFFORT.to_owned(), prompt: None };
        settings.summaries.agents.insert(agent.to_owned(), choice);
        self.set(settings)
    }

    fn write(&self, settings: &Settings) -> Result<()> {
        let context = || format!("write {}", self.path.display());
        if let Some(folder) = self.path.parent() {
            fs::create_dir_all(folder).with_context(context)?;
        }
        // A crash must not leave half of the file.
        let new = self.path.with_extension("new");
        fs::write(&new, serde_json::to_string_pretty(settings)?).with_context(context)?;
        fs::rename(&new, &self.path).with_context(context)
    }
}
