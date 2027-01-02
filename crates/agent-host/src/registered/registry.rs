//! The public registry of the agents that speak ACP, and the agents outside of it that Circus knows by their commands.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::{extensions::packages, platform};

const REGISTRY: &str = "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";
/// After this time, the next look at the list loads it again.
const FRESH: Duration = Duration::from_secs(60 * 60);
const KNOWN: &str = include_str!("known.json");

#[derive(Deserialize)]
struct Registry {
    agents: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    id: String,
    name: String,
    version: String,
    description: String,
    #[serde(default)]
    authors: Vec<String>,
    website: Option<String>,
    repository: Option<String>,
    icon: Option<String>,
    distribution: Distribution,
}

/// How to get the agent. An entry can have several ways.
#[derive(Clone, Debug, Default, Deserialize)]
struct Distribution {
    npx: Option<Package>,
    uvx: Option<Package>,
    #[serde(default)]
    binary: HashMap<String, Binary>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Package {
    pub package: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Binary {
    pub archive: String,
    /// The program in the archive.
    pub cmd: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub sha256: Option<packages::Sha256>,
}

/// What [`known.json`](KNOWN) adds to the registry.
#[derive(Deserialize)]
struct Known {
    /// Entries of the registry for agents that Circus already has.
    hidden: HashSet<String>,
    /// The command of an agent of the registry, for a user who already has the program.
    commands: HashMap<String, Vec<String>>,
    /// Agents that are not in the registry. The user installs them from their site.
    others: Vec<Other>,
}

#[derive(Deserialize)]
struct Other {
    id: String,
    name: String,
    vendor: String,
    description: String,
    website: String,
    command: Vec<String>,
}

/// An agent that the user can add.
#[derive(Clone, Debug, Serialize)]
pub struct Offer {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub description: String,
    pub website: Option<String>,
    pub icon: Option<String>,
    /// The one that an install gives now.
    pub version: Option<String>,
    /// The program of the user. It is used as it is, and Circus installs nothing.
    pub program: Option<PathBuf>,
    /// How Circus can install the agent here. Without it and without a program, the user gets the agent from its site.
    pub way: Option<Way>,
    /// The command of the program of the user.
    #[serde(skip)]
    pub command: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Way {
    Npm(#[serde(skip)] Package),
    /// A download from the vendor. `checked` tells whether the registry has its hash.
    Archive {
        checked: bool,
        #[serde(skip)]
        binary: Binary,
    },
    Uv(#[serde(skip)] Package),
}

/// `product` has the agents that Circus has without the registry. `folder` keeps a copy of the registry.
pub async fn offers(folder: &Path, product: &HashSet<String>) -> Result<Vec<Offer>> {
    let registry = load(folder).await?;
    let known: Known = serde_json::from_str(KNOWN).expect("the file of this program is valid");
    Ok(merge(registry, known, product, |name| platform::find_program(name)))
}

fn merge(
    registry: Registry,
    known: Known,
    product: &HashSet<String>,
    find: impl Fn(&str) -> Option<PathBuf>,
) -> Vec<Offer> {
    let Known { hidden, mut commands, others } = known;
    let listed: HashSet<_> = registry.agents.iter().map(|entry| entry.id.clone()).collect();
    let of_registry = registry.agents.into_iter().map(|entry| {
        let command = commands.remove(&entry.id).unwrap_or_default();
        Offer {
            way: way(entry.distribution),
            program: command.first().and_then(|name| find(name)),
            command,
            vendor: entry.authors.join(", "),
            website: entry.website.or(entry.repository),
            version: Some(entry.version),
            id: entry.id,
            name: entry.name,
            description: entry.description,
            icon: entry.icon,
        }
    });
    // One of these can come into the registry later.
    let of_others = others.into_iter().filter(|other| !listed.contains(&other.id)).map(|other| Offer {
        program: other.command.first().and_then(|name| find(name)),
        id: other.id,
        name: other.name,
        vendor: other.vendor,
        description: other.description,
        website: Some(other.website),
        icon: None,
        version: None,
        way: None,
        command: other.command,
    });
    let all = of_registry.chain(of_others);
    let mut offers: Vec<_> = all.filter(|offer| !hidden.contains(&offer.id) && !product.contains(&offer.id)).collect();
    offers.sort_by_key(|offer| offer.name.to_lowercase());
    offers
}

/// A program of the vendor needs nothing else on the machine, so it comes first.
fn way(mut distribution: Distribution) -> Option<Way> {
    let binary = platforms().iter().find_map(|name| distribution.binary.remove(name));
    if let Some(binary) = binary {
        return Some(Way::Archive { checked: binary.sha256.is_some(), binary });
    }
    distribution.npx.map(Way::Npm).or(distribution.uvx.map(Way::Uv))
}

/// The names of this system in the registry, the best one first.
fn platforms() -> Vec<String> {
    let system = if cfg!(target_os = "macos") { "darwin" } else { std::env::consts::OS };
    let usual = format!("{system}-{}", std::env::consts::ARCH);
    vec![usual.clone(), format!("{usual}-musl")]
}

/// The copy on this machine if it is fresh, or if the registry does not answer.
async fn load(folder: &Path) -> Result<Registry> {
    let copy = folder.join("registry.json");
    let age = fs::metadata(&copy).and_then(|facts| facts.modified());
    let is_fresh = age.is_ok_and(|time| SystemTime::now().duration_since(time).is_ok_and(|age| age < FRESH));
    if !is_fresh && let Err(error) = download(&copy).await {
        if !copy.exists() {
            return Err(error.context("load the list of agents"));
        }
        eprintln!("The list of agents is an old one: {error:#}");
    }
    read(&copy)
}

async fn download(copy: &Path) -> Result<()> {
    fs::create_dir_all(copy.parent().expect("the copy is in a folder"))?;
    let new = copy.with_extension("new");
    packages::download(REGISTRY, &new).await?;
    let registry = read(&new)?;
    if registry.agents.is_empty() {
        bail!("the list is empty");
    }
    fs::rename(&new, copy).with_context(|| format!("write {}", copy.display()))
}

fn read(file: &Path) -> Result<Registry> {
    let text = fs::read(file).with_context(|| format!("read {}", file.display()))?;
    serde_json::from_slice(&text).context("read the list of agents")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn offers_only_what_circus_does_not_have() {
        let platform = platforms().remove(0);
        let entry = |id: &str, distribution: serde_json::Value| {
            json!({ "id": id, "name": id, "version": "1.0", "description": "", "authors": ["A", "B"], "license": "MIT",
                "repository": "https://example.com", "distribution": distribution })
        };
        let binary = json!({ platform: { "archive": "https://example.com/a.zip", "cmd": "./a" } });
        let registry = json!({ "agents": [
            entry("goose", json!({ "binary": binary, "npx": { "package": "goose" } })),
            entry("cline", json!({ "npx": { "package": "cline@1.0", "args": ["--acp"] } })),
            entry("crush", json!({ "binary": { "plan9-mips": { "archive": "x", "cmd": "x" } } })),
            entry("claude-acp", json!({ "npx": { "package": "x" } })),
            entry("opencode", json!({ "npx": { "package": "x" } })),
        ]});
        let known = serde_json::from_str(KNOWN).unwrap();
        let product = HashSet::from(["opencode".to_owned()]);
        let has_cline = |name: &str| (name == "cline").then(|| PathBuf::from("/bin/cline"));
        let offers = merge(serde_json::from_value(registry).unwrap(), known, &product, has_cline);
        let find = |id: &str| offers.iter().filter(|offer| offer.id == id).collect::<Vec<_>>();

        assert!(find("claude-acp").is_empty() && find("opencode").is_empty());
        assert!(matches!(find("goose")[0].way, Some(Way::Archive { checked: false, .. })));
        assert_eq!(find("goose")[0].vendor, "A, B");
        assert_eq!(find("cline")[0].program.as_deref(), Some(Path::new("/bin/cline")));
        assert_eq!(find("crush").len(), 1, "the entry of the registry replaces the one of Circus");
        assert_eq!(find("crush")[0].way, None);
        assert_eq!(find("openhands")[0].way, None);
    }

    #[test]
    fn a_known_agent_has_a_plain_name_and_a_command() {
        let known: Known = serde_json::from_str(KNOWN).unwrap();
        for other in known.others {
            assert!(crate::name::Name::try_from(other.id.clone()).is_ok() && !other.command.is_empty(), "{}", other.id);
        }
        assert!(known.commands.values().all(|command| !command.is_empty()));
    }
}
