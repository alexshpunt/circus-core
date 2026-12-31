//! The small files that the host keeps for the interface.

use std::{fs, path::Path};

use anyhow::{Context, Result};
use serde::Serialize;
use uuid::Uuid;

/// Replaces the whole file. A crash does not leave half of it, and two writers do not disturb each other.
pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder).with_context(|| format!("write {}", path.display()))?;
    }
    replace(path, serde_json::to_string_pretty(value)?.as_bytes())
}

/// Replaces the file, as [write_json]. The rights of a file that was there stay.
pub fn replace(path: &Path, bytes: &[u8]) -> Result<()> {
    let context = || format!("write {}", path.display());
    let new = path.with_extension(format!("{}.new", Uuid::now_v7()));
    fs::write(&new, bytes).with_context(context)?;
    if let Ok(known) = fs::metadata(path) {
        fs::set_permissions(&new, known.permissions()).with_context(context)?;
    }
    fs::rename(&new, path).with_context(context)
}
