//! Codex runs a hook only after somebody trusts its exact command. The entry for ours stands in the config of the user, so
//! it comes only when the user wants the records, and it goes away with them.

use std::{fs, path::PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::stored;

/// The entry that this host made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub key: String,
    pub hash: String,
}

/// Remembers the entry, also for the next host.
#[derive(Debug)]
pub struct Trust {
    file: PathBuf,
    /// The config of Codex.
    config: PathBuf,
}

impl Trust {
    pub fn new(file: PathBuf, config: PathBuf) -> Self {
        Self { file, config }
    }

    pub fn entry(&self) -> Option<Entry> {
        serde_json::from_str(&fs::read_to_string(&self.file).ok()?).ok()
    }

    pub fn keep(&self, entry: &Entry) -> Result<()> {
        if self.entry().as_ref() == Some(entry) {
            return Ok(());
        }
        fs::write(&self.file, serde_json::to_string(entry)?).with_context(|| format!("write {}", self.file.display()))
    }

    /// Takes the entry out of the config of Codex. All other lines stay as they are.
    pub fn remove(&self) -> Result<()> {
        let Some(entry) = self.entry() else { return Ok(()) };
        let context = || format!("take the trust for the hook of Circus out of {}", self.config.display());
        // The user can keep the file somewhere else and have a link here.
        if let Ok(file) = self.config.canonicalize() {
            let text = fs::read_to_string(&file).with_context(context)?;
            if let Some(rest) = without(&text, &entry) {
                stored::replace(&file, rest.as_bytes()).with_context(context)?;
            }
        }
        fs::remove_file(&self.file).with_context(|| format!("remove {}", self.file.display()))
    }
}

/// Nothing if the entry is not there, or if somebody changed it.
fn without(text: &str, Entry { key, hash }: &Entry) -> Option<String> {
    let start = text.find(&format!("[hooks.state.\"{key}\"]"))?;
    if start > 0 && !text[..start].ends_with('\n') {
        return None;
    }
    let length = text[start + 1..].find("\n[").map_or(text.len() - start, |end| end + 2);
    let table = &text[start..start + length];
    let mut lines = table.lines().map(str::trim).filter(|line| !line.is_empty()).skip(1);
    let is_ours = lines.next()? == format!("trusted_hash = \"{hash}\"") && lines.next().is_none();
    is_ours.then(|| format!("{}{}", &text[..start], &text[start + length..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = "[hooks.state.\"/a:post_tool_use:0:0\"]\ntrusted_hash = \"sha256:1\"\n";

    #[test]
    fn only_our_own_entry_goes_away() {
        let entry = Entry { key: "/a:post_tool_use:0:0".to_owned(), hash: "sha256:1".to_owned() };
        let own = "# mine\nmodel = \"x\"\n\n[hooks.state.\"/b:stop:0:0\"]\ntrusted_hash = \"sha256:1\"\n\n";
        let after = "[tui]\nstatus = [\n  \"model\",\n]\n";
        assert_eq!(without(&format!("{own}{TABLE}\n{after}"), &entry).unwrap(), format!("{own}{after}"));
        assert_eq!(without(&format!("{own}{TABLE}"), &entry).unwrap(), own);
        assert_eq!(without(TABLE, &entry).unwrap(), "");
        for changed in [own.to_owned(), format!("{TABLE}enabled = false\n"), TABLE.replace(":1", ":2")] {
            assert_eq!(without(&changed, &entry), None, "{changed}");
        }
    }
}
