//! What the extensions tell the agents about themselves. It reads only files, so it works while no host runs.

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use serde::Deserialize;

use super::{Extension, PACKAGES, brought, commands, installed, packages::Packages, read_brought};
use crate::{name::Name, summaries::SettingsFile};

/// The folder of the texts in the folder of an extension.
pub const FOLDER: &str = "skill";
/// The text that an agent reads first. The other files in the folder are its pages.
pub const FIRST: &str = "SKILL";

/// An extension as an agent reads about it.
#[derive(Clone, Debug)]
pub struct Skill {
    pub name: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub instructions: String,
    /// The Markdown files by their names without the ending, with `\n` as the end of a line. An extension without its own
    /// texts has none.
    pub texts: BTreeMap<String, String>,
    /// Where its files are, if they are files of this machine.
    pub folder: Option<PathBuf>,
    /// The folders of its packages that are there.
    pub packages: BTreeMap<Name, PathBuf>,
}

/// The whole `package.json`.
#[derive(Default, Deserialize)]
struct Package {
    description: Option<String>,
    #[serde(default)]
    circus: Part,
}

#[derive(Default, Deserialize)]
struct Part {
    title: Option<String>,
}

/// The extensions of the user and of the interface. Of two with the same name, the first one counts, as for the commands.
/// `agents` is the folder of the host.
pub fn find(home: &Path, agents: &Path) -> Vec<Skill> {
    let (of_user, _) = commands::find_in_home(home);
    let of_user = of_user.into_iter().map(|source| of_folder(source.name.to_string(), &source.folder));

    let packages = Packages::new(agents.join(PACKAGES));
    let of_interface = read_brought(&agents.join(brought::LIST)).into_iter().map(|extension| {
        let folder = agents.join(brought::FOLDER).join(extension.name.to_string());
        of_extension(extension, &folder, &packages)
    });
    let of_pi = installed::folders(&home.join(".pi/agent"), home).into_iter().filter_map(|folder| {
        let extension = Extension::read(&folder).ok()?;
        Some(of_extension(extension, &folder, &packages))
    });

    let mut names = HashSet::new();
    of_user.chain(of_interface).chain(of_pi).filter(|skill| names.insert(skill.name.clone())).collect()
}

/// An extension in the folder of a project, which the user trusts. `id` names the folder of its packages.
pub fn of_project(name: &Name, id: &str, folder: &Path, agents: &Path) -> Skill {
    match Extension::read(folder) {
        Ok(extension) => of_extension_as(id, extension, folder, &Packages::new(agents.join(PACKAGES))),
        // It has only commands.
        Err(_) => of_folder(name.to_string(), folder),
    }
}

/// Whether the user trusts an extension of any project.
pub fn trusts_some(agents: &Path) -> bool {
    let settings = SettingsFile::open(&agents.join("settings.json"));
    settings.is_ok_and(|file| file.get().extensions_trusted.values().any(|is_trusted| *is_trusted))
}

/// The names of the extensions that the user turned off. Without good settings all are on, as in the host.
pub fn turned_off(agents: &Path) -> Vec<String> {
    SettingsFile::open(&agents.join("settings.json")).map(|file| file.get().extensions_off).unwrap_or_default()
}

fn of_extension(extension: Extension, folder: &Path, packages: &Packages) -> Skill {
    of_extension_as(&extension.name.to_string(), extension, folder, packages)
}

fn of_extension_as(id: &str, extension: Extension, folder: &Path, packages: &Packages) -> Skill {
    let found = extension.packages.keys().filter_map(|name| Some((name.clone(), packages.folder_of(id, name)?)));
    Skill {
        title: extension.title,
        instructions: extension.instructions.join("\n"),
        packages: found.collect(),
        ..of_folder(extension.name.to_string(), folder)
    }
}

fn of_folder(name: String, folder: &Path) -> Skill {
    // The list of the extensions or their commands tell about a broken file.
    let package = fs::read_to_string(folder.join("package.json")).unwrap_or_default();
    let package: Package = serde_json::from_str(&package).unwrap_or_default();
    Skill {
        name,
        title: package.circus.title,
        description: package.description,
        instructions: String::new(),
        texts: read_texts(&folder.join(FOLDER)),
        folder: folder.is_dir().then(|| folder.to_owned()),
        packages: BTreeMap::new(),
    }
}

fn read_texts(folder: &Path) -> BTreeMap<String, String> {
    let files = fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.path());
    let texts = files.filter(|path| path.extension().is_some_and(|ending| ending == "md")).filter_map(|path| {
        let text = fs::read_to_string(&path).ok()?.replace("\r\n", "\n");
        Some((path.file_stem()?.to_str()?.to_owned(), text))
    });
    texts.collect()
}
