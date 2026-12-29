//! Which program an agent runs, and which ones it hears about.
// Circus has programs only for this system.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

mod common;

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};

use agent_host::programs::{Programs, System, add_to_path};
use tokio::time::timeout;

use common::hosts::Folder;

const BROWSER: &str = "agent-browser";
const DESKTOP: &str = "desktop-axi";
/// Installs a program that says "circus", as the real installer puts one: into the folder of its last argument.
const NODE: &str = r#"mkdir -p "$2/$4" && printf '#!/bin/sh\necho circus\n' > "$2/$4/$3" && chmod +x "$2/$4/$3""#;

struct Machine {
    folder: Folder,
}

impl Machine {
    fn new(name: &str) -> Self {
        let folder = Folder::new(name);
        let machine = Self { folder };
        machine.add("node", NODE);
        machine
    }

    fn own(&self) -> PathBuf {
        self.folder.0.join("own")
    }

    /// The user has this program.
    fn add(&self, name: &str, script: &str) {
        fs::create_dir_all(self.own()).unwrap();
        let file = self.own().join(name);
        fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn path(&self) -> String {
        format!("{}:/usr/bin:/bin", self.own().display())
    }

    fn programs(&self, system: System) -> Arc<Programs> {
        Arc::new(Programs::new(&self.folder.0, &self.path(), system))
    }

    /// What a command in the shell of an agent prints.
    fn run(&self, program: &str) -> String {
        let path = add_to_path(&self.path(), &self.folder.0);
        let output = Command::new("/bin/sh").args(["-c", program]).env("PATH", path).output().unwrap();
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }
}

fn text(programs: &Programs) -> String {
    programs.extension().map(|extension| extension.instructions.join("\n")).unwrap_or_default()
}

async fn install(programs: &Arc<Programs>) {
    let install = programs.clone().keep_installed(|| {});
    timeout(Duration::from_secs(30), install).await.expect("the fake installer is fast");
}

#[tokio::test]
async fn an_agent_runs_the_program_of_the_user_and_ours_only_without_one() {
    let machine = Machine::new("programs-own");
    machine.add(BROWSER, "echo mine");
    let programs = machine.programs(System::Wsl);
    install(&programs).await;
    assert_eq!(machine.run(BROWSER), "mine");
    assert_eq!(machine.run(DESKTOP), "circus");
    assert!(text(&programs).contains(BROWSER) && text(&programs).contains(DESKTOP));

    // The user installs the other one too, after ours.
    machine.add(DESKTOP, "echo mine");
    assert_eq!(machine.run(DESKTOP), "mine");
}

#[tokio::test]
async fn ours_stands_in_for_a_program_of_the_user_that_does_not_start_until_it_does() {
    let machine = Machine::new("programs-broken");
    machine.add(BROWSER, "exit 1");
    install(&machine.programs(System::Other)).await;
    assert_eq!(machine.run(BROWSER), "circus");

    machine.add(BROWSER, "echo mine");
    // The next start of the host.
    install(&machine.programs(System::Other)).await;
    assert_eq!(machine.run(BROWSER), "mine");
}

#[test]
fn the_text_names_only_programs_that_are_there_and_work_on_this_system() {
    let machine = Machine::new("programs-text");
    assert_eq!(machine.programs(System::Wsl).extension(), None);

    machine.add(DESKTOP, "");
    assert_eq!(machine.programs(System::Other).extension(), None);
    assert!(!text(&machine.programs(System::Wsl)).contains(BROWSER));

    machine.add(BROWSER, "");
    assert!(!text(&machine.programs(System::Other)).contains(DESKTOP));
    assert!(text(&machine.programs(System::Wsl)).contains(DESKTOP));
}

#[test]
fn the_folders_come_into_the_path_only_once() {
    let folder = Path::new("/state");
    let path = add_to_path("/usr/bin:/bin", folder);
    assert_eq!(path, "/state/programs/first:/usr/bin:/bin:/state/programs/last");
    assert_eq!(add_to_path(&path, folder), path);
}

#[test]
fn the_installer_takes_only_the_expected_file() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/install.test.mjs");
    let output = Command::new("node").args(["--test", script]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
}
