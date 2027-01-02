//! Gets an agent of the registry onto this machine. Each version has a folder of its own, so the chats of the former one
//! work on.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::{
    Registration,
    registry::{Binary, Offer, Package, Way},
};
use crate::{extensions::packages, platform, process::agent_environment};

/// The agent as it will run. `folder` is for all versions of this agent.
pub async fn prepare(offer: &Offer, folder: &Path) -> Result<Registration> {
    let of_offer = |command, env, version| Registration {
        name: offer.name.clone(),
        command,
        env,
        icon: offer.icon.clone(),
        version,
    };
    if offer.program.is_some() {
        return Ok(of_offer(offer.command.clone(), BTreeMap::new(), None));
    }
    let version = offer.version.clone().context("the registry tells no version")?;
    let place = folder.join(plain(&version)?);
    let way = offer.way.as_ref().context("Circus cannot install this agent here. Install it from its site first")?;
    // A former try can have left a part. A whole version is the one in use, and a running chat needs it.
    let (command, env) = match way {
        Way::Npm(package) => (from_npm(package, &place).await?, package.env.clone()),
        Way::Archive { binary, .. } => (from_archive(binary, &place).await?, binary.env.clone()),
        Way::Uv(package) => (from_uv(package)?, package.env.clone()),
    };
    Ok(of_offer(command, env, Some(version)))
}

/// The version as the name of a folder.
fn plain(version: &str) -> Result<&str> {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '_');
    if version.starts_with('.') || version.is_empty() || !version.chars().all(is_plain) {
        bail!("the version {version:?} is not a plain one");
    }
    Ok(version)
}

async fn from_npm(package: &Package, place: &Path) -> Result<Vec<String>> {
    let name = name_of(&package.package);
    fs::create_dir_all(place).with_context(|| format!("write {}", place.display()))?;
    let mut npm = platform::command("npm");
    npm.args(["install", "--no-audit", "--no-fund", "--prefix"]).arg(place).arg(&package.package);
    npm.current_dir(place).env_clear().envs(agent_environment());
    if let Some(folder) = platform::folder_of_npm() {
        npm.env("PATH", with_folder(&folder)?);
    }
    packages::run(&mut npm).await.with_context(|| format!("run npm install {}", package.package))?;

    let folder = place.join("node_modules").join(name);
    let list: Value = serde_json::from_slice(&fs::read(folder.join("package.json"))?)?;
    let script = folder.join(script_of(name, &list["bin"]).with_context(|| format!("{name} has no program"))?);
    let program = script.to_str().context("the path of the program is not UTF-8")?.to_owned();
    // npm makes its links only for shells, and Windows starts no script without one.
    let start = if is_for_node(&script)? { vec!["node".to_owned(), program] } else { vec![program] };
    Ok(start.into_iter().chain(package.args.iter().cloned()).collect())
}

fn with_folder(folder: &Path) -> Result<std::ffi::OsString> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    Ok(std::env::join_paths([folder.to_owned()].into_iter().chain(std::env::split_paths(&path)))?)
}

/// `@scope/agent` of `@scope/agent@1.2.3`.
fn name_of(package: &str) -> &str {
    match package.rfind('@') {
        Some(at) if at > 0 => &package[..at],
        _ => package,
    }
}

/// npx takes the program with the name of the package, or the only one.
fn script_of<'a>(package: &str, programs: &'a Value) -> Option<&'a str> {
    let short = package.rsplit('/').next()?;
    let only = || programs.as_object()?.values().next();
    programs.as_str().or_else(|| programs.get(short).or_else(only)?.as_str())
}

fn is_for_node(script: &Path) -> Result<bool> {
    if script.extension().is_some_and(|ending| ["js", "mjs", "cjs"].iter().any(|one| ending == *one)) {
        return Ok(true);
    }
    let start = fs::read(script).with_context(|| format!("read {}", script.display()))?;
    let line = start.split(|byte| *byte == b'\n').next().unwrap_or_default();
    Ok(line.starts_with(b"#!") && String::from_utf8_lossy(line).contains("node"))
}

async fn from_archive(binary: &Binary, place: &Path) -> Result<Vec<String>> {
    let program = place.join(inside(&binary.cmd)?);
    let command = || {
        let program = program.to_str().context("the path of the program is not UTF-8")?.to_owned();
        Ok([program].into_iter().chain(binary.args.iter().cloned()).collect())
    };
    if program.is_file() {
        return command();
    }
    let new = place.with_extension("new");
    packages::remove(&new)?;
    let result = unpack(binary, &new).await;
    let result = result.and_then(|()| {
        packages::remove(place)?;
        Ok(fs::rename(new.join("files"), place)?)
    });
    packages::remove(&new)?;
    result?;
    platform::make_program(&program).with_context(|| format!("the download has no {}", binary.cmd))?;
    command()
}

async fn unpack(binary: &Binary, new: &Path) -> Result<()> {
    let files = new.join("files");
    fs::create_dir_all(&files)?;
    let archive = new.join("archive");
    packages::download(&binary.archive, &archive).await?;
    if let Some(wanted) = &binary.sha256 {
        packages::check(&archive, wanted).with_context(|| format!("check {}", binary.archive))?;
    }
    let name = binary.archive.split(['?', '#']).next().unwrap_or_default().to_lowercase();
    let is_zip = name.ends_with(".zip");
    if is_zip && !cfg!(windows) {
        let mut unzip = platform::system_command("unzip");
        packages::run(unzip.arg("-q").arg(&archive).arg("-d").arg(&files)).await.context("unpack with unzip")?;
    } else if is_zip || name.ends_with(".tgz") || name.contains(".tar") {
        let mut tar = platform::system_command("tar");
        packages::run(tar.arg("-xf").arg(&archive).arg("-C").arg(&files)).await.context("unpack with tar")?;
    } else {
        // The download is the program itself.
        let program = files.join(inside(&binary.cmd)?);
        fs::create_dir_all(program.parent().expect("the program is in a folder"))?;
        fs::rename(&archive, program)?;
    }
    Ok(())
}

/// The path of a program in its archive. It must not lead out of the folder.
fn inside(path: &str) -> Result<PathBuf> {
    let path = Path::new(path);
    if !path.components().all(|part| matches!(part, Component::Normal(_) | Component::CurDir)) {
        bail!("the program {} is not in its archive", path.display());
    }
    Ok(path.components().filter(|part| matches!(part, Component::Normal(_))).collect())
}

/// uv keeps the package in its own store.
fn from_uv(package: &Package) -> Result<Vec<String>> {
    if platform::find_program("uvx").is_none() {
        bail!("it needs uv, a tool for Python programs. Install uv from https://docs.astral.sh/uv and try again");
    }
    let start = ["uvx".to_owned(), package.package.clone()];
    Ok(start.into_iter().chain(package.args.iter().cloned()).collect())
}

/// Removes all other versions of the agent. Windows keeps a program that still runs, and the next time removes it.
pub fn forget_others(folder: &Path, version: Option<&str>) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        if version.is_none_or(|version| entry.file_name() != version) {
            let _ = packages::remove(&entry.path());
        }
    }
}

pub fn remove_folder(folder: &Path) -> Result<()> {
    match fs::remove_dir_all(folder) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(error).with_context(|| format!("remove {}", folder.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn finds_the_program_of_a_package() {
        assert_eq!(name_of("@google/gemini-cli@0.9.1"), "@google/gemini-cli");
        assert_eq!(name_of("@google/gemini-cli"), "@google/gemini-cli");
        assert_eq!(name_of("cline@3.1.0"), "cline");
        assert_eq!(script_of("cline", &json!("main.js")), Some("main.js"));
        assert_eq!(script_of("@x/agent", &json!({ "other": "a.js", "agent": "b.js" })), Some("b.js"));
        assert_eq!(script_of("@google/gemini-cli", &json!({ "gemini": "g.js" })), Some("g.js"));
    }

    #[test]
    fn a_program_and_a_version_stay_in_their_folder() {
        assert_eq!(inside("./bin/agent").unwrap(), Path::new("bin/agent"));
        for path in ["../agent", "/bin/sh", "bin/../../agent"] {
            assert!(inside(path).is_err(), "{path}");
        }
        assert!(plain("1.0.73+180523.e6179a").is_ok());
        for version in ["", "..", "1/../..", ".new"] {
            assert!(plain(version).is_err(), "{version}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unpacks_an_archive_once_and_checks_its_hash() {
        let folder = tempfile::tempdir().unwrap();
        fs::create_dir(folder.path().join("bin")).unwrap();
        fs::write(folder.path().join("bin/agent"), "#!/bin/sh\n").unwrap();
        let archive = folder.path().join("agent.tar.gz");
        let packed = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(folder.path())
            .arg("bin")
            .status();
        assert!(packed.unwrap().success());
        let mut binary = Binary {
            archive: format!("file://{}", archive.display()),
            cmd: "./bin/agent".to_owned(),
            args: vec!["acp".to_owned()],
            env: BTreeMap::new(),
            sha256: Some("0".repeat(64).try_into().unwrap()),
        };
        let place = folder.path().join("versions/1.0");
        fs::create_dir(folder.path().join("versions")).unwrap();
        let error = from_archive(&binary, &place).await.unwrap_err();
        assert!(format!("{error:#}").contains("another SHA-256"), "{error:#}");
        assert!(!place.exists());

        binary.sha256 = None;
        let command = from_archive(&binary, &place).await.unwrap();
        assert_eq!(command, [place.join("bin/agent").to_str().unwrap(), "acp"]);
        assert!(platform::is_program(&place.join("bin/agent")));
        fs::remove_file(&archive).unwrap();
        assert!(from_archive(&binary, &place).await.is_ok(), "a version that is there needs no download");
    }
}
