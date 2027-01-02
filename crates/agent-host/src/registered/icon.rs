//! The marks of agents. The interface gets each one as a data URL, so it needs neither the network nor a file.

use std::{fs, path::Path};

use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};

use crate::extensions::packages;

const DATA: &str = "data:";
const SVG: &str = "data:image/svg+xml;base64,";
/// Each window gets all marks with the list of the agents.
const MAX_BYTES: u64 = 64 * 1024;

/// `icon` is the path of an SVG file, or a data URL already.
pub fn read(icon: &str) -> Result<String> {
    if icon.starts_with(DATA) {
        return Ok(icon.to_owned());
    }
    let path = Path::new(icon);
    let context = || format!("read the icon {icon}");
    if !path.is_absolute() {
        bail!("the icon {icon} is no full path of an SVG file");
    }
    if fs::metadata(path).with_context(context)?.len() > MAX_BYTES {
        bail!("the icon {icon} has more than 64 KB");
    }
    let bytes = fs::read(path).with_context(context)?;
    if !String::from_utf8_lossy(&bytes).contains("<svg") {
        bail!("the icon {icon} is no SVG");
    }
    Ok(format!("{SVG}{}", STANDARD.encode(bytes)))
}

/// Takes the mark of an agent from the registry.
pub async fn download(url: &str) -> Result<String> {
    let folder = tempfile::tempdir()?;
    let file = folder.path().join("icon.svg");
    packages::download(url, &file).await?;
    read(&file.to_string_lossy())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mark_becomes_a_data_url() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("mark.svg");
        fs::write(&file, "<svg/>").unwrap();
        assert_eq!(read(file.to_str().unwrap()).unwrap(), format!("{SVG}PHN2Zy8+"));
        assert_eq!(read("data:image/png;base64,AA").unwrap(), "data:image/png;base64,AA");
        fs::write(&file, "no picture").unwrap();
        for icon in [file.to_str().unwrap(), "mark.svg", "https://example.com/mark.svg"] {
            assert!(read(icon).is_err(), "{icon}");
        }
    }
}
