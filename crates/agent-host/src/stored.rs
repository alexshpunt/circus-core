//! The small files that the host keeps for the interface.

use std::{fs, path::Path};

use anyhow::{Context, Result};
use serde::Serialize;
use uuid::Uuid;

/// Replaces the whole file. A crash does not leave half of it, and two writers do not disturb each other.
pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let context = || format!("write {}", path.display());
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder).with_context(context)?;
    }
    let new = path.with_extension(format!("{}.new", Uuid::now_v7()));
    fs::write(&new, serde_json::to_string_pretty(value)?).with_context(context)?;
    fs::rename(&new, path).with_context(context)
}
