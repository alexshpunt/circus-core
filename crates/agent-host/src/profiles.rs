//! The kinds of helpers that the user described. The host only keeps them in its settings, and the built-in extension
//! [Helpers](../src/extensions/commands/built-in/helpers/core.ts) starts helpers by them.

use serde::{Deserialize, Serialize};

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
