//! Puts the pinned ACP v2 schema together from its files. `protocol/pin.mjs` describes their layout.

use std::{env, fs, path::Path};

use anyhow::{Context, Result};
use serde_json::{Map, Value, json};

const PINNED: &str = "../protocol/acp-v2";

fn main() -> Result<()> {
    println!("cargo::rerun-if-changed={PINNED}");

    let pinned = Path::new(PINNED);
    let schema = json!({
        "methods": read_json(&pinned.join("method-types.json"))?,
        "types": read_types(&pinned.join("types"))?,
    });

    let target = Path::new(&env::var("OUT_DIR")?).join("acp-v2.json");
    fs::write(target, schema.to_string())?;
    Ok(())
}

fn read_types(folder: &Path) -> Result<Map<String, Value>> {
    let mut types = Map::new();
    for path in sorted_entries(folder)? {
        let name = path.file_stem().context("a type has a file name")?;
        let value = if path.is_dir() {
            read_long_union(&path)?
        } else {
            read_json(&path)?
        };
        types.insert(name.to_string_lossy().into_owned(), value);
    }
    Ok(types)
}

fn read_long_union(folder: &Path) -> Result<Value> {
    let type_file = folder.join("type.json");
    let mut union = read_json(&type_file)?;
    let keyword = union["union"]
        .as_str()
        .context("type.json names its union keyword")?
        .to_owned();

    let mut variants = Vec::new();
    for path in sorted_entries(folder)? {
        if path != type_file {
            variants.push(read_json(&path)?);
        }
    }

    let fields = union.as_object_mut().context("type.json is an object")?;
    fields.remove("union");
    fields.insert(keyword, Value::Array(variants));
    Ok(union)
}

fn sorted_entries(folder: &Path) -> Result<Vec<std::path::PathBuf>> {
    let mut paths = fs::read_dir(folder)
        .with_context(|| format!("read {}", folder.display()))?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<Vec<_>>>()?;
    paths.sort();
    Ok(paths)
}

fn read_json(path: &Path) -> Result<Value> {
    let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))
}
