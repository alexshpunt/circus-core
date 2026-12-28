//! The kinds of helpers that the user described. An agent chooses one by its description, so it does not have to know
//! which model is good for what.

use serde::{Deserialize, Serialize};

use crate::summaries::Settings;

/// The extension of the interface that edits the profiles. While it is off, the agents have none.
const EXTENSION: &str = "workflow";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    /// Agents write it, so it also stands for the profile. The case does not count.
    pub name: String,
    /// When to use it.
    #[serde(default)]
    pub description: String,
    #[serde(flatten)]
    pub first: Choice,
    /// Runs if the first choice cannot start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<Choice>,
    /// Go to the helper before its task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    pub agent: String,
    /// Without it, the agent uses its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// The profiles that agents can use now.
pub fn offered(settings: Settings) -> Vec<Profile> {
    let is_off = settings.extensions_off.iter().any(|name| name == EXTENSION);
    if is_off { Vec::new() } else { settings.profiles }
}

pub fn find(settings: Settings, name: &str) -> Result<Profile, String> {
    let mut profiles = offered(settings);
    let wanted = name.trim().to_lowercase();
    if let Some(place) = profiles.iter().position(|profile| profile.name.to_lowercase() == wanted) {
        return Ok(profiles.swap_remove(place));
    }
    let names: Vec<_> = profiles.into_iter().map(|profile| profile.name).collect();
    Err(if names.is_empty() {
        format!("There is no profile {name}. Your user has none")
    } else {
        format!("There is no profile {name}. Choose one of: {}", names.join(", "))
    })
}
