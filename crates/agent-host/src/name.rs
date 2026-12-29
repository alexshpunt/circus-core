//! The name of an extension, or of the language of a code block, such as `agent-notes`.

use std::fmt;

use anyhow::{Error, bail};
use serde::{Deserialize, Serialize};

/// Small letters, digits and `-`, so it can stand in a command and in SQL as it is.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct Name(String);

impl TryFrom<String> for Name {
    type Error = Error;

    fn try_from(text: String) -> Result<Self, Error> {
        let is_plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
        if !text.starts_with(is_plain) || !text.chars().all(|c| is_plain(c) || c == '-') {
            bail!("a name has only small letters, digits and -, and this one is {text:?}");
        }
        Ok(Self(text))
    }
}

impl fmt::Display for Name {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}
