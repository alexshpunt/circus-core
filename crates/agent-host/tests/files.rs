//! The files of the machine, as an interface asks for them.

mod common;

use std::{fs, net::SocketAddr, path::Path, process::Command, sync::Arc};

use agent_host::{extensions::Extensions, journal::Journal, schema::Schema, server::Host, summaries::SettingsFile};
use serde_json::{Value, json};

use common::{ask, empty_history, exchange, hosts::Folder, serve};

#[tokio::test]
async fn a_folder_tells_what_is_in_it() {
    let (address, folder) = start("files-folder").await;
    let root = folder.0.join("shop");
    fs::create_dir_all(root.join("src/deep")).unwrap();
    fs::write(root.join("src/deep/far.js"), "").unwrap();
    fs::write(root.join("notes.md"), "Hello").unwrap();
    fs::write(root.join(".env"), "").unwrap();
    link(&root.join("src"), &root.join("linked"));
    link(&root.join("nowhere"), &root.join("broken"));

    let entries = json!([
        { "name": ".env", "folder": false },
        { "name": "linked", "folder": true },
        { "name": "notes.md", "folder": false },
        { "name": "src", "folder": true },
    ]);
    let found = look(address, &format!("path={}", root.display())).await;
    assert_eq!(found, json!({ "kind": "folder", "path": root, "entries": entries }));

    let deep = look(address, &format!("path=linked/deep&within={}", root.display())).await;
    assert_eq!(deep["path"], json!(root.join("linked/deep")), "a link keeps its name");
    assert_eq!(deep["entries"], json!([{ "name": "far.js", "folder": false }]));
}

/// Points to a folder. Without a right of its own, Windows lets a user make only a junction.
fn link(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    junction::create(target, link).unwrap();
}

#[tokio::test]
async fn a_search_knows_the_names_of_the_whole_project() {
    let (address, folder) = start("files-names").await;
    let root = folder.0.join("shop");
    for inner in [".git", ".github", "src/deep", "node_modules/left-pad"] {
        fs::create_dir_all(root.join(inner)).unwrap();
    }
    for file in [".git/config", ".github/ci.yml", "src/deep/far.js", "node_modules/left-pad/index.js", "notes.md"] {
        fs::write(root.join(file), "").unwrap();
    }
    fs::write(root.join(".gitignore"), "node_modules\n").unwrap();

    let answer = ask(address, "GET", &format!("/files/names?path={}", root.display()), "").await;
    let expected = json!({ "names": [".github/ci.yml", ".gitignore", "notes.md", "src/deep/far.js"], "cut": false });
    assert_eq!(serde_json::from_str::<Value>(&answer).unwrap(), expected);
}

#[tokio::test]
async fn a_file_comes_whole_or_in_parts_and_shows_a_change() {
    let (address, folder) = start("files-content").await;
    let path = folder.0.join("two words.md");
    fs::write(&path, "0123456789").unwrap();
    let query = format!("path=two%20words.md&within={}", folder.0.display());

    let before = look(address, &query).await;
    assert_eq!((&before["kind"], &before["path"], &before["size"]), (&json!("file"), &json!(path), &json!(10)));
    let content = format!("/files/content?{query}");
    assert_eq!(ask(address, "GET", &content, "").await, "0123456789");

    let part = exchange(address, "GET", &content, "range: bytes=2-4\r\n", "").await;
    assert_eq!(status(&part), "206");
    assert!(part.ends_with("\r\n\r\n234"), "{part}");
    assert!(part.to_lowercase().contains("content-range: bytes 2-4/10"), "{part}");

    // The same size and another time.
    fs::write(&path, "9876543210").unwrap();
    let hour_ago = fs::metadata(&path).unwrap().modified().unwrap() - std::time::Duration::from_secs(3600);
    fs::File::options().write(true).open(&path).unwrap().set_modified(hour_ago).unwrap();
    assert_ne!(look(address, &query).await["modified"], before["modified"]);
}

#[tokio::test]
async fn what_nobody_can_read_is_an_error() {
    let (address, folder) = start("files-errors").await;
    fs::write(folder.0.join("notes.md"), "").unwrap();
    #[cfg(unix)]
    assert!(Command::new("mkfifo").arg(folder.0.join("pipe")).status().unwrap().success());
    // On Windows a pipe is in no folder. The name of a device is a path everywhere.
    let pipe = if cfg!(windows) { r"\\.\NUL" } else { "pipe" };

    for (name, expected) in [("missing.md", "404"), ("notes.md/inside", "404"), (pipe, "400")] {
        for route in ["/files", "/files/content"] {
            let path = format!("{route}?path={name}&within={}", folder.0.display());
            assert_eq!(status(&exchange(address, "GET", &path, "", "").await), expected, "{path}");
        }
    }
    let folder_content = format!("/files/content?path={}", folder.0.display());
    assert_eq!(status(&exchange(address, "GET", &folder_content, "", "").await), "400");
}

#[tokio::test]
async fn a_folder_tells_the_branch_that_is_checked_out_there() {
    let (address, folder) = start("files-branch").await;
    let root = folder.0.join("shop");
    let git = |inside: &Path, arguments: &[&str]| {
        let identity = ["-c", "user.name=Ann", "-c", "user.email=ann@example.com"];
        let output = Command::new("git").arg("-C").arg(inside).args(identity).args(arguments).output().unwrap();
        assert!(output.status.success(), "{arguments:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let branch = async |path: &Path| {
        let answer = ask(address, "GET", &format!("/branch?path={}", path.display()), "").await;
        serde_json::from_str::<Value>(&answer).unwrap()["branch"].clone()
    };

    fs::create_dir_all(root.join("src/deep")).unwrap();
    assert_eq!(branch(&root).await, Value::Null, "no repository");

    git(&root, &["init", "--initial-branch=main"]);
    assert_eq!(branch(&root).await, "main", "before the first commit");
    git(&root, &["commit", "--allow-empty", "--message=Start"]);
    git(&root, &["switch", "--create", "feature/pay"]);
    assert_eq!(branch(&root.join("src/deep")).await, "feature/pay");

    git(&root, &["worktree", "add", "../shop-fix", "-b", "fix"]);
    assert_eq!(branch(&folder.0.join("shop-fix")).await, "fix");
    assert_eq!(branch(&root).await, "feature/pay", "another worktree changes nothing");

    git(&root, &["switch", "--detach"]);
    let commit = git(&root, &["rev-parse", "HEAD"]);
    assert_eq!(branch(&root).await, commit[..7]);
}

/// A host without agents, and a folder for the files.
async fn start(name: &str) -> (SocketAddr, Folder) {
    let folder = Folder::new(name);
    let own = folder.0.join("host");
    let journal = Arc::new(Journal::create(&own.join("journal")).unwrap());
    let settings = Arc::new(SettingsFile::open(&own.join("settings.json")).unwrap());
    let host =
        Host::new(Vec::new(), Extensions::default(), journal, Arc::new(Schema::pinned()), empty_history(), settings);
    (serve(host).await, folder)
}

async fn look(address: SocketAddr, query: &str) -> Value {
    let answer = ask(address, "GET", &format!("/files?{query}"), "").await;
    serde_json::from_str(&answer).unwrap_or_else(|_| panic!("{answer}"))
}

fn status(answer: &str) -> &str {
    answer.split(' ').nth(1).unwrap()
}
