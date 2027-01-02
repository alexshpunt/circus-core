//! Finds the extensions of Circus among the packages of Pi.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::Extension;

/// The part of the settings of Pi that names its packages.
#[derive(Default, Deserialize)]
struct PiSettings {
    #[serde(default)]
    packages: Vec<Package>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Package {
    Source(String),
    Filtered { source: String },
}

/// In the order of the settings of Pi. Two packages can have the same name.
pub fn find(pi: &Path, home: &Path) -> Vec<Extension> {
    // Most packages of Pi have no part for Circus. A broken one must not stop the agents, and the window shows its problem.
    folders(pi, home).iter().filter_map(|folder| Extension::read(folder).ok()).collect()
}

/// The folders of all packages of Pi, in the order of its settings.
pub fn folders(pi: &Path, home: &Path) -> Vec<PathBuf> {
    let settings = std::fs::read_to_string(pi.join("settings.json")).unwrap_or_default();
    // Pi itself tells the user about settings that it cannot read.
    let settings: PiSettings = serde_json::from_str(&settings).unwrap_or_default();
    let sources = settings.packages.into_iter().map(|package| match package {
        Package::Source(source) | Package::Filtered { source } => source,
    });
    sources.map(|source| folder_of(&source, pi, home)).collect()
}

/// Where Pi keeps a package that its settings name.
fn folder_of(source: &str, pi: &Path, home: &Path) -> PathBuf {
    if let Some(package) = source.strip_prefix("npm:") {
        // The first character can be the `@` of a scope.
        let version = package.char_indices().skip(1).find(|(_, c)| *c == '@').map(|(at, _)| at);
        return pi.join("npm/node_modules").join(&package[..version.unwrap_or(package.len())]);
    }
    let address = source.strip_prefix("git:").or_else(|| source.starts_with("https://").then_some(source));
    if let Some(address) = address {
        let address = address.strip_prefix("https://").unwrap_or(address);
        let repository = address.split('@').next().unwrap_or(address);
        return pi.join("git").join(repository.strip_suffix(".git").unwrap_or(repository));
    }
    match source.strip_prefix('~') {
        Some("") => home.to_owned(),
        Some(rest) if rest.starts_with('/') => home.join(&rest[1..]),
        // An absolute path replaces the folder.
        _ => pi.join(source),
    }
}

#[cfg(test)]
mod tests {
    use std::{env, fs};

    use super::*;

    #[test]
    fn each_kind_of_source_leads_to_its_folder() {
        let folder = |source| folder_of(source, Path::new("/pi"), Path::new("/home"));
        for (source, expected) in [
            ("npm:plain", "/pi/npm/node_modules/plain"),
            ("npm:plain@1.2.3", "/pi/npm/node_modules/plain"),
            ("npm:@scope/name", "/pi/npm/node_modules/@scope/name"),
            ("npm:@scope/name@^2", "/pi/npm/node_modules/@scope/name"),
            ("git:example.com/user/repo", "/pi/git/example.com/user/repo"),
            ("git:https://example.com/user/repo.git@v1", "/pi/git/example.com/user/repo"),
            ("https://example.com/user/repo", "/pi/git/example.com/user/repo"),
            ("~/work/repo", "/home/work/repo"),
            ("/work/repo", "/work/repo"),
            ("../repo", "/pi/../repo"),
        ] {
            assert_eq!(folder(source), Path::new(expected), "{source}");
        }
    }

    #[test]
    fn only_packages_with_a_valid_part_for_circus_count() {
        let pi = env::temp_dir().join(format!("circus-installed-{}", uuid::Uuid::now_v7()));
        let package = |folder: &str, text: &str| {
            fs::create_dir_all(pi.join(folder)).unwrap();
            fs::write(pi.join(folder).join("package.json"), text).unwrap();
        };
        package("notes", r#"{"circus":{"name":"notes","entries":["note"]}}"#);
        package("wrong-name", r#"{"circus":{"name":"No Name"}}"#);
        package("wrong-list", r#"{"circus":{"name":"wrong-list","instructions":"Text"}}"#);
        package("plain", r#"{"name":"plain"}"#);
        package("broken", "{");
        let packages =
            r#"{"packages":["plain","broken","gone","wrong-name","wrong-list",{"source":"notes","skills":[]}]}"#;
        fs::write(pi.join("settings.json"), packages).unwrap();

        let found = find(&pi, Path::new("/home"));
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].name.to_string().as_str(), &found[0].entries), ("notes", &vec!["note".to_owned()]));
        assert!(find(&pi.join("gone"), Path::new("/home")).is_empty());
        fs::remove_dir_all(pi).unwrap();
    }
}
