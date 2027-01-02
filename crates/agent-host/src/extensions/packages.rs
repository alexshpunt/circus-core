//! The packages that an extension needs on the machine, such as programs with their guides for the agents.

use std::{
    collections::HashMap,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Error, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256 as Sha256Hash};
use tokio::{process::Command, time::sleep};

use super::{Extension, Switches};
use crate::{name::Name, platform};

/// The link to the version in use. Its path stays the same, so an agent that learned it also gets the next version.
const CURRENT: &str = "current";
/// The computer can be offline for a while.
const TRY_AGAIN: Duration = Duration::from_secs(60);

/// An archive for `tar` with one folder at its top.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Package {
    pub url: String,
    pub sha256: Sha256,
}

/// 64 small hexadecimal digits, so it can be the name of a folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct Sha256(String);

impl TryFrom<String> for Sha256 {
    type Error = Error;

    fn try_from(text: String) -> Result<Self, Error> {
        if text.len() != 64 || !text.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')) {
            bail!("a SHA-256 has 64 small hexadecimal digits, and this one is {text:?}");
        }
        Ok(Self(text))
    }
}

/// The packages on this machine: `<extension>/<package>/<SHA-256>`. An extension of a project has its ID there, see
/// [`super::projects::Found::id`].
#[derive(Clone, Debug)]
pub struct Packages {
    folder: PathBuf,
    /// Why the last try failed, by the folder of the package.
    problems: Arc<Mutex<HashMap<PathBuf, String>>>,
}

/// What an interface can know of a package. Without both, it is on its way.
#[derive(Debug, Serialize)]
pub struct Installed {
    folder: Option<PathBuf>,
    problem: Option<String>,
}

impl Packages {
    pub fn new(folder: PathBuf) -> Self {
        Self { folder, problems: Arc::default() }
    }

    pub fn tell(&self, extension: &str, package: &Name) -> Installed {
        let place = self.place(extension, package);
        let problems = self.problems.lock().expect("no code panics while it has the problems");
        Installed { folder: self.folder_of(extension, package), problem: problems.get(&place).cloned() }
    }

    /// The folder of the version in use, if it is there.
    pub fn folder_of(&self, extension: &str, package: &Name) -> Option<PathBuf> {
        let current = self.place(extension, package).join(CURRENT);
        current.is_dir().then_some(current)
    }

    /// The instructions with the folder of each package in place of its name, such as `{studio}`. An agent cannot use
    /// them before the packages are there, so they are empty until then.
    pub fn complete(&self, id: &str, extension: &Extension) -> String {
        let mut text = extension.instructions.join("\n");
        for package in extension.packages.keys() {
            let Some(folder) = self.folder_of(id, package) else { return String::new() };
            text = text.replace(&format!("{{{package}}}"), &folder.to_string_lossy());
        }
        text
    }

    fn place(&self, extension: &str, package: &Name) -> PathBuf {
        self.folder.join(extension).join(package.to_string())
    }

    /// Whether something is new on the machine.
    async fn install(&self, extension: &str, name: &Name, package: &Package) -> bool {
        let place = self.place(extension, name);
        let result = install(&place, package).await;
        let mut problems = self.problems.lock().expect("no code panics while it has the problems");
        match result {
            Ok(is_new) => {
                problems.remove(&place);
                is_new
            }
            Err(error) => {
                eprintln!("The package {name} of the extension {extension} is missing: {error:#}");
                problems.insert(place, format!("{error:#}"));
                false
            }
        }
    }
}

/// Keeps the packages of all extensions that are on, and of those in projects that the user trusts. It works until the host ends.
pub async fn keep(switches: Switches) {
    let (mut settings, mut known) = switches.follow();
    loop {
        settings.mark_unchanged();
        known.mark_unchanged();
        let is_complete = install_all(&switches).await;
        let changed = tokio::select! {
            changed = settings.changed() => changed,
            changed = known.changed() => changed,
            () = sleep(TRY_AGAIN), if !is_complete => Ok(()),
        };
        if changed.is_err() {
            return;
        }
    }
}

/// Whether all of them are there.
async fn install_all(switches: &Switches) -> bool {
    let extensions = &switches.extensions;
    let Some(packages) = extensions.packages() else { return true };
    let mut is_complete = true;
    for (id, extension) in switches.wanting_packages() {
        for (name, package) in &extension.packages {
            if packages.install(&id, name, package).await {
                // The agents get their instructions now.
                extensions.known.send_modify(|_| ());
            }
            is_complete &= packages.tell(&id, name).problem.is_none();
        }
    }
    is_complete
}

async fn install(place: &Path, package: &Package) -> Result<bool> {
    let current = place.join(CURRENT);
    let Sha256(version) = &package.sha256;
    let former = platform::folder_behind(&current);
    let folder = place.join(version);
    if former.as_ref() == Some(version) && folder.is_dir() {
        return Ok(false);
    }
    let context = || format!("write {}", place.display());
    fs::create_dir_all(place).with_context(context)?;
    if !folder.is_dir() {
        let new = place.join("new");
        remove(&new).with_context(context)?;
        let result = fetch(package, &new, &folder).await;
        remove(&new).with_context(context)?;
        result?;
    }
    platform::point_to_folder(version, &current).with_context(context)?;

    // A program of the former version can still run.
    let kept = [Some(current), Some(folder), former.map(|former| place.join(former))];
    for entry in fs::read_dir(place).with_context(context)? {
        let path = entry.with_context(context)?.path();
        if !kept.contains(&Some(path.clone())) {
            remove(&path).with_context(context)?;
        }
    }
    Ok(true)
}

/// Makes `folder` in one step from what it did in `new`.
async fn fetch(package: &Package, new: &Path, folder: &Path) -> Result<()> {
    let files = new.join("files");
    let archive = new.join("archive");
    fs::create_dir_all(&files).with_context(|| format!("write {}", files.display()))?;
    let Package { url, sha256 } = package;
    download(url, &archive).await?;
    check(&archive, sha256).with_context(|| format!("check {url}"))?;
    let mut tar = platform::system_command("tar");
    tar.arg("-xf").arg(&archive).arg("-C").arg(&files).args(["--strip-components", "1", "--no-same-owner"]);
    run(&mut tar).await.with_context(|| format!("unpack {url}"))?;
    fs::rename(&files, folder).with_context(|| format!("write {}", folder.display()))
}

pub async fn download(url: &str, file: &Path) -> Result<()> {
    let mut curl = platform::system_command("curl");
    curl.args(["-fsSL", "--retry", "2", "--connect-timeout", "10", "--speed-limit", "1000", "--speed-time", "30"]);
    curl.arg("-o").arg(file).arg("--url").arg(url);
    run(&mut curl).await.with_context(|| format!("download {url}"))?;
    Ok(())
}

pub fn check(file: &Path, Sha256(wanted): &Sha256) -> Result<()> {
    if hash(file).with_context(|| format!("read {}", file.display()))? != *wanted {
        bail!("the download has another SHA-256");
    }
    Ok(())
}

fn hash(file: &Path) -> io::Result<String> {
    let mut hash = Sha256Hash::new();
    io::copy(&mut File::open(file)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

pub async fn run(command: &mut Command) -> Result<String> {
    let program = command.as_std().get_program().to_string_lossy().into_owned();
    let output = command.stdin(Stdio::null()).kill_on_drop(true).output();
    let output = output.await.with_context(|| format!("start {program}"))?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Removes a file, a link or a folder, if it is there.
pub fn remove(path: &Path) -> io::Result<()> {
    let removed = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) => Err(error),
    };
    match removed {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}
