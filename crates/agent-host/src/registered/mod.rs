//! The agents that the user adds to the ones of the product: by hand, from the [registry](registry) or with an extension.
//! The host starts each of them as an ACP agent and learns the version of ACP from the agent itself.

mod hello;
mod icon;
mod install;
mod registry;

use std::{
    collections::{BTreeMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

pub use self::{
    hello::{Hello, ask},
    registry::{Offer, Way},
};
use crate::{extensions::commands, name::Name, platform, stored::write_json, summaries::SettingsFile};

/// The agents of the user in the home folder. The user can edit the file by hand.
const FILE: &str = ".circus/agents.json";
/// In the arguments of an agent of an extension: the folder of this extension.
const FOLDER: &str = "{folder}";

/// An agent as the user or an extension describes it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registration {
    pub name: String,
    /// The program and its arguments. It must speak ACP over its input and output.
    pub command: Vec<String>,
    /// Variables for the process of the agent, on top of the ones of Circus.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// The path of an SVG file or a data URL. The interface draws only the shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// The version that Circus installed from the registry. Without it, the program is one of the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

impl Registration {
    /// An update must not lose a key that the user set.
    fn keep_variables(&mut self, former: Option<Self>) {
        self.env.extend(former.unwrap_or_default().env);
    }

    fn check(&self) -> Result<()> {
        if self.name.trim().is_empty() {
            bail!("the agent has no name");
        }
        if self.command.first().is_none_or(|program| program.trim().is_empty()) {
            bail!("{} has no command", self.name);
        }
        Ok(())
    }
}

/// An agent with the place that describes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Registered {
    pub id: String,
    #[serde(flatten)]
    pub registration: Registration,
    /// The name of the extension that brings it. Without it, the agent is in the file of the user.
    pub extension: Option<String>,
    /// The file with its last login, see [`KnownLogin`](crate::acp_v1::KnownLogin).
    #[serde(skip)]
    pub login: PathBuf,
}

/// An agent that the host cannot offer. It does not touch the others.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Problem {
    /// The file with the description.
    pub file: PathBuf,
    pub id: Option<String>,
    pub message: String,
}

#[derive(Debug, Default, Serialize)]
pub struct Found {
    pub agents: Vec<Registered>,
    pub problems: Vec<Problem>,
}

/// All places with agents that are not of the product.
pub struct Places {
    /// The names that are taken.
    product: HashSet<String>,
    file: PathBuf,
    extensions: PathBuf,
    /// For the programs from the registry and for its copy.
    folder: PathBuf,
    settings: Arc<SettingsFile>,
    /// Two installs of one agent would write the same files, and two changes of the file would lose one of them.
    changing: Mutex<()>,
}

type Entries = BTreeMap<String, serde_json::Value>;

impl Places {
    pub fn new(product: HashSet<String>, home: &Path, folder: &Path, settings: Arc<SettingsFile>) -> Self {
        Self {
            product,
            file: home.join(FILE),
            extensions: home.join(commands::FOLDER),
            folder: folder.join("agents"),
            settings,
            changing: Mutex::default(),
        }
    }

    /// Reads the files again. The agents of the user come first, so an extension cannot take the name of one.
    pub fn find(&self) -> Found {
        let mut found = Found::default();
        match read_entries(&self.file) {
            Ok(entries) => self.add_all(&mut found, &self.file, None, entries),
            Err(error) => {
                found.problems.push(Problem { file: self.file.clone(), id: None, message: format!("{error:#}") })
            }
        }
        let off = self.settings.get().extensions_off;
        for source in commands::agents_in(&self.extensions) {
            if off.contains(&source.extension) {
                continue;
            }
            self.add_all(&mut found, &source.file, Some((&source.extension, &source.folder)), source.agents);
        }
        found
    }

    fn add_all(&self, found: &mut Found, file: &Path, extension: Option<(&str, &Path)>, entries: Entries) {
        for (id, entry) in entries {
            match self.read(found, &id, entry) {
                Ok(mut registration) => {
                    if let Some((_, folder)) = extension {
                        let folder = folder.to_string_lossy();
                        for part in registration.command.iter_mut().chain(&mut registration.icon) {
                            *part = part.replace(FOLDER, &folder);
                        }
                    }
                    if let Some(icon) = registration.icon.take() {
                        match icon::read(&icon) {
                            Ok(icon) => registration.icon = Some(icon),
                            // The agent works without its mark.
                            Err(error) => found.problems.push(Problem {
                                file: file.to_owned(),
                                id: Some(id.clone()),
                                message: format!("{error:#}"),
                            }),
                        }
                    }
                    let extension = extension.map(|(name, _)| name.to_owned());
                    let login = self.login_of(&id);
                    found.agents.push(Registered { id, registration, extension, login });
                }
                Err(error) => {
                    found.problems.push(Problem { file: file.to_owned(), id: Some(id), message: format!("{error:#}") })
                }
            }
        }
    }

    fn read(&self, found: &Found, id: &str, entry: serde_json::Value) -> Result<Registration> {
        self.check_name(id)?;
        if found.agents.iter().any(|other| other.id == id) {
            bail!("another agent has the name {id} already");
        }
        let registration: Registration = serde_json::from_value(entry)?;
        registration.check()?;
        Ok(registration)
    }

    fn check_name(&self, id: &str) -> Result<()> {
        Name::try_from(id.to_owned())?;
        if self.product.contains(id) {
            bail!("{id} is an agent of Circus. Choose another name");
        }
        Ok(())
    }

    /// Adds an agent or changes it. The program has to answer first, so a wrong command does not get into the list.
    pub async fn save(&self, id: &str, registration: Registration) -> Result<Hello> {
        let _one = self.changing.lock().await;
        self.check_name(id)?;
        registration.check()?;
        let hello = ask(&registration).await?;
        self.change(|entries| {
            entries.insert(id.to_owned(), serde_json::to_value(&registration)?);
            Ok(())
        })?;
        Ok(hello)
    }

    /// Returns whether the agent was in the file of the user.
    pub async fn remove(&self, id: &str) -> Result<bool> {
        let _one = self.changing.lock().await;
        self.check_name(id)?;
        let mut was_there = false;
        self.change(|entries| {
            was_there = entries.remove(id).is_some();
            Ok(())
        })?;
        Ok(was_there)
    }

    /// Removes what Circus installed for the agent. Call it after the last process of the agent ended.
    pub fn clean(&self, id: &str) -> Result<()> {
        self.check_name(id)?;
        let login = self.login_of(id);
        if login.exists() {
            fs::remove_file(login)?;
        }
        install::remove_folder(&self.folder.join(id))
    }

    fn login_of(&self, id: &str) -> PathBuf {
        self.folder.with_file_name("agent-logins").join(id)
    }

    /// What the registry offers, with what is on this machine.
    pub async fn offers(&self) -> Result<Vec<Offer>> {
        registry::offers(&self.folder, &self.product).await
    }

    /// Installs an agent of the registry, or takes the program of the user if there is one, and adds it.
    pub async fn add(&self, id: &str) -> Result<Hello> {
        let offers = self.offers().await?;
        let offer = offers.into_iter().find(|offer| offer.id == id);
        let offer = offer.with_context(|| format!("the registry has no agent {id}"))?;
        let mut registration = {
            let _one = self.changing.lock().await;
            install::prepare(&offer, &self.folder.join(id)).await.with_context(|| format!("install {}", offer.name))?
        };
        registration.icon = match &offer.icon {
            Some(url) => {
                icon::download(url).await.inspect_err(|error| eprintln!("{} has no icon: {error:#}", offer.name)).ok()
            }
            None => None,
        };
        let former = read_entries(&self.file)?.remove(id).and_then(|entry| serde_json::from_value(entry).ok());
        registration.keep_variables(former);
        let version = registration.version.clone();
        let hello = self.save(id, registration).await?;
        install::forget_others(&self.folder.join(id), version.as_deref());
        Ok(hello)
    }

    fn change(&self, edit: impl FnOnce(&mut Entries) -> Result<()>) -> Result<()> {
        let mut entries = read_entries(&self.file)?;
        edit(&mut entries)?;
        if !self.file.exists() {
            // A variable can be a key of the user. The next writes keep the rights.
            let context = || format!("write {}", self.file.display());
            fs::create_dir_all(self.file.parent().expect("the file is in a folder")).with_context(context)?;
            platform::create_private_file(&self.file).with_context(context)?;
        }
        write_json(&self.file, &entries)
    }
}

/// No file is an empty one.
fn read_entries(file: &Path) -> Result<Entries> {
    let context = || format!("read {}", file.display());
    match fs::read_to_string(file) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Entries::new()),
        text => serde_json::from_str(&text.with_context(context)?).with_context(context),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_update_keeps_the_variables_of_the_user() {
        let with = |env: &[(&str, &str)]| Registration {
            env: env.iter().map(|&(name, value)| (name.to_owned(), value.to_owned())).collect(),
            ..Registration::default()
        };
        let mut new = with(&[("QUIET", "1")]);
        new.keep_variables(None);
        new.keep_variables(Some(with(&[("API_KEY", "k")])));
        assert_eq!(new, with(&[("API_KEY", "k"), ("QUIET", "1")]));
    }
}
