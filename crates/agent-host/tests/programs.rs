//! Which programs `circus` has for the agents, and which ones the agents hear about.
// Circus has programs only for these systems.
#![cfg(any(all(any(target_os = "linux", windows), target_arch = "x86_64"), target_os = "macos"))]

mod common;

#[cfg(unix)]
use std::{env, os::unix::fs::PermissionsExt, path::PathBuf, sync::Arc, time::Duration};
use std::{fs, path::Path, process::Command};

use agent_host::programs::{Programs, System};
#[cfg(unix)]
use tokio::time::timeout;

use common::hosts::Folder;

#[cfg(windows)]
const ENDING: &str = ".mjs";
#[cfg(unix)]
const ENDING: &str = "";

/// Stands in for the real installer, which needs the network. It fails for the browser.
#[cfg(unix)]
const NODE: &str = r#"#!/bin/sh
[ "$3" = browser ] && { echo "no space" >&2; exit 1; }
mkdir -p "$2/bin" && printf '#!/bin/sh\n' > "$2/bin/$3" && chmod +x "$2/bin/$3"
"#;

fn add(file: &Path, script: &str) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, script).unwrap();
    #[cfg(unix)]
    fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
}

fn text(folder: &Path, system: System) -> String {
    let extension = Programs::new(folder, system).extension();
    extension.map(|extension| extension.instructions.join("\n")).unwrap_or_default()
}

#[test]
fn the_text_names_only_programs_that_are_there_and_work_on_this_system() {
    let folder = Folder::new("programs-text");
    assert_eq!(text(&folder.0, System::WindowsOrWsl), "");

    let command = |name| folder.0.join("programs/bin").join(format!("{name}{ENDING}"));
    add(&command("desktop"), "");
    assert_eq!(text(&folder.0, System::Other), "");
    assert!(text(&folder.0, System::WindowsOrWsl).contains("circus desktop"));
    assert!(!text(&folder.0, System::WindowsOrWsl).contains("circus linear"));

    add(&command("linear"), "");
    assert!(text(&folder.0, System::Other).contains("circus linear"));
}

#[cfg(unix)]
#[tokio::test]
async fn one_failed_install_leaves_its_reason_and_does_not_stop_the_others() {
    let folder = Folder::new("programs-install");
    let own = folder.0.join("own");
    add(&own.join("node"), NODE);
    let path = format!("{}:{}", own.display(), env::var("PATH").unwrap());
    // SAFETY: nextest gives each test a process of its own, and no other thread reads the environment now.
    unsafe { env::set_var("PATH", path) };
    let bin: PathBuf = folder.0.join("programs/bin");
    let programs = Arc::new(Programs::new(&folder.0, System::WindowsOrWsl));

    // It tries the browser again later, so it does not end.
    assert!(timeout(Duration::from_secs(5), programs.keep_installed(|| {})).await.is_err());
    for name in ["desktop", "github", "linear", "websearch"] {
        assert!(bin.join(name).is_file(), "{name}");
    }
    assert_eq!(bin.join("codemode").is_file(), cfg!(target_os = "linux"));
    assert_eq!(fs::read_to_string(bin.join("browser.failed")).unwrap(), "no space");
}

/// The user has `claude` only where its installer puts it, and the first install fails.
#[cfg(unix)]
#[tokio::test]
async fn an_agent_gets_its_adapter_only_when_it_is_there_and_the_user_has_none() {
    let folder = Folder::new("programs-adapter");
    let (own, home) = (folder.0.join("own"), folder.0.join("home"));
    add(&own.join("node"), &NODE.replace("[ \"$3\" = browser ]", "mkdir \"$2/failed\" 2>/dev/null"));
    // SAFETY: nextest gives each test a process of its own, and no other thread reads the environment now.
    unsafe {
        env::set_var("PATH", format!("{}:/usr/bin:/bin", own.display()));
        env::set_var("HOME", &home);
    }
    let programs = Programs::new(&folder.0, System::Other);
    let command = |parts: &[&str]| parts.iter().map(|part| (*part).to_owned()).collect::<Vec<_>>();
    let claude = command(&["claude-agent-acp", "--some"]);

    assert_eq!(programs.command_of_agent(&command(&["pi", "--mode", "rpc"])).await.unwrap()[0], "pi");
    let error = programs.command_of_agent(&claude).await.unwrap_err();
    assert_eq!(error.to_string(), "Claude Code is not installed on this machine");

    add(&home.join(".local/bin/claude"), "#!/bin/sh\n");
    let error = programs.command_of_agent(&claude).await.unwrap_err();
    assert_eq!(format!("{error:#}"), "install claude-agent-acp for Claude Code: no space");
    let adapter = folder.0.join("programs/bin/claude-agent-acp");
    assert_eq!(programs.command_of_agent(&claude).await.unwrap(), [adapter.to_str().unwrap(), "--some"]);
    assert!(folder.0.join("programs/adapters/claude-agent-acp/package-lock.json").is_file());

    add(&own.join("claude-agent-acp"), "#!/bin/sh\n");
    assert_eq!(programs.command_of_agent(&claude).await.unwrap(), claude);
}

#[test]
fn the_tests_of_the_installer_pass() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/install.test.mjs");
    let output = Command::new("node").args(["--test", script]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
}
