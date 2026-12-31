//! The list of MCP servers. A script stands in for codemode, the only client of the servers.
#![cfg(target_os = "linux")]

mod common;

use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, sync::Arc, time::Duration};

use agent_host::{
    journal::Journal,
    mcp::{Homes, Servers, Shown, State},
};
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

use common::hosts::{Folder, PATIENCE};

const FAKE: &str = include_str!("common/fake-codemode.mjs");

struct Circus {
    folder: Folder,
    servers: Arc<Servers>,
}

impl Circus {
    fn start(name: &str) -> Self {
        let folder = Folder::new(name);
        let program = folder.0.join("codemode.mjs");
        fs::write(&program, FAKE).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let servers = Self::host(&folder);
        Self { folder, servers }
    }

    fn host(folder: &Folder) -> Arc<Servers> {
        let journal = Arc::new(Journal::create(&folder.0.join("journal")).unwrap());
        let homes = Homes::in_home(&folder.0);
        Arc::new(Servers::new(&folder.0, folder.0.join("codemode.mjs"), homes, journal))
    }

    fn file(&self, name: &str) -> PathBuf {
        self.folder.0.join(name)
    }

    fn add(&self, name: &str, address: &str, secrets: &str) -> anyhow::Result<String> {
        let draft = json!({ "name": name, "address": address, "secrets": secrets });
        self.servers.add(serde_json::from_value(draft).unwrap())
    }

    fn change(&self, id: &str, change: Value) {
        self.servers.change(id, serde_json::from_value(change).unwrap()).unwrap();
    }

    fn shown(&self, id: &str) -> Shown {
        self.servers.all().unwrap().into_iter().find(|server| server.id == id).unwrap()
    }

    async fn wait_for(&self, id: &str, state: State) -> Shown {
        until(&format!("the state {state:?}"), || self.shown(id).state == state).await;
        self.shown(id)
    }

    fn asked(&self) -> Vec<String> {
        let text = fs::read_to_string(self.file("asked")).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }

    fn list(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.servers.file()).unwrap()).unwrap()
    }
}

async fn until(what: &str, is_so: impl Fn() -> bool) {
    let look = async {
        while !is_so() {
            sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(PATIENCE, look).await.unwrap_or_else(|_| panic!("{what} did not come"));
}

#[tokio::test]
async fn a_new_server_shows_its_tools_and_the_file_has_what_the_user_turns_off() {
    let circus = Circus::start("mcp-new");
    let id = circus.add("db", "npx db", "TOKEN=hunter2").unwrap();
    assert_eq!(circus.shown(&id).state, State::Connecting);
    let shown = circus.wait_for(&id, State::Ready).await;
    assert_eq!(shown.tools.iter().map(|tool| tool.tool.name.as_str()).collect::<Vec<_>>(), ["search", "delete-page"]);

    circus.change(&id, json!({ "tool": { "name": "delete-page", "on": false } }));
    circus.change(&id, json!({ "note": " The shop " }));
    let entry = &circus.list()["servers"][0];
    assert_eq!(entry["tools_off"], json!(["delete-page"]));
    assert_eq!((&entry["note"], &entry["env"]["TOKEN"]), (&json!("The shop"), &json!("hunter2")));
    // Neither change connects again.
    assert_eq!(circus.asked(), [format!("check {id}")]);
    circus.change(&id, json!({ "tool": { "name": "delete-page", "on": true } }));
    assert!(circus.shown(&id).tools.iter().all(|tool| tool.on));

    circus.change(&id, json!({ "on": false }));
    assert_eq!((circus.shown(&id).state, &circus.list()["servers"][0]["on"]), (State::Off, &json!(false)));
}

#[tokio::test]
async fn only_the_user_can_read_the_list() {
    let circus = Circus::start("mcp-private");
    circus.add("db", "npx db", "").unwrap();
    let mode = |path: &std::path::Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(circus.servers.file()), 0o600);
    assert_eq!(mode(circus.servers.file().parent().unwrap()), 0o700);
}

#[tokio::test]
async fn a_wrong_new_server_changes_nothing() {
    let circus = Circus::start("mcp-wrong");
    circus.add("my-db", "npx db", "").unwrap();
    for (name, address, secrets) in [
        ("my_db", "npx other", ""),
        ("2db", "npx other", ""),
        ("Bash", "npx other", ""),
        ("db", "", ""),
        ("db", "npx other", "hunter2"),
    ] {
        circus.add(name, address, secrets).unwrap_err();
    }
    assert_eq!(circus.servers.all().unwrap().len(), 1);
}

#[tokio::test]
async fn a_failure_shows_its_reason_without_the_secret() {
    let circus = Circus::start("mcp-failure");
    let id = circus.add("web", "https://fail.example.com", "Authorization=Bearer hunter2hunter2").unwrap();
    assert_eq!(circus.wait_for(&id, State::Failed).await.reason.unwrap(), "It refused …");
    let broken = circus.add("other", "broken", "").unwrap();
    assert!(circus.wait_for(&broken, State::Failed).await.reason.unwrap().contains("codemode broke"));

    let journal = fs::read_dir(circus.file("journal")).unwrap();
    let texts: String = journal.map(|file| fs::read_to_string(file.unwrap().path()).unwrap()).collect();
    assert!(texts.contains(r#""topic":"mcp""#));
    assert!(!texts.contains("hunter2") && !texts.contains("example.com"));
}

#[tokio::test]
async fn one_login_stays_for_the_next_host_until_the_user_logs_out() {
    let circus = Circus::start("mcp-login");
    let id = circus.add("web", "https://login.example.com", "").unwrap();
    circus.wait_for(&id, State::Login).await;
    circus.servers.login(&id).unwrap();
    until("the page", || circus.shown(&id).url.as_deref() == Some("https://login.example.com")).await;
    assert_eq!(circus.shown(&id).state, State::Waiting);
    fs::write(circus.file("pressed"), "").unwrap();
    assert!(circus.wait_for(&id, State::Ready).await.login);

    let next = Circus { servers: Circus::host(&circus.folder), folder: Folder(circus.folder.0.clone()) };
    next.servers.check_all().unwrap();
    assert!(next.wait_for(&id, State::Ready).await.login);
    next.servers.logout(&id).unwrap();
    assert!(!next.wait_for(&id, State::Login).await.login);
}

#[tokio::test]
async fn a_cancelled_login_ends_the_program_and_its_late_answer_does_not_count() {
    let circus = Circus::start("mcp-cancel");
    let id = circus.add("web", "https://login.example.com", "").unwrap();
    circus.wait_for(&id, State::Login).await;
    circus.servers.login(&id).unwrap();
    until("the page", || circus.shown(&id).url.is_some()).await;
    circus.servers.cancel(&id).unwrap();
    until("the end", || circus.asked().contains(&"end login".to_owned())).await;
    assert_eq!((circus.shown(&id).state, circus.shown(&id).url), (State::Login, None));
}

#[tokio::test]
async fn a_new_question_keeps_the_known_state_until_its_answer() {
    let circus = Circus::start("mcp-quiet");
    let id = circus.add("db", "npx db", "").unwrap();
    circus.wait_for(&id, State::Ready).await;
    fs::write(circus.file("slow"), "").unwrap();
    circus.servers.check_all().unwrap();
    circus.servers.check_all().unwrap();
    until("the question", || circus.asked().len() == 2).await;
    assert_eq!(circus.shown(&id).state, State::Ready);
    // The user asks for it, so this one shows.
    circus.servers.retry(&id).unwrap();
    assert_eq!(circus.shown(&id).state, State::Connecting);
}

#[tokio::test]
async fn a_removed_server_comes_back_with_its_place_or_loses_its_login() {
    let circus = Circus::start("mcp-remove");
    let first = circus.add("first", "https://login.example.com", "").unwrap();
    circus.add("second", "npx second", "").unwrap();
    circus.servers.remove(&first).unwrap();
    assert_eq!(circus.servers.all().unwrap().len(), 1);
    circus.servers.restore(&first).unwrap();
    assert_eq!(circus.servers.all().unwrap()[0].id, first);

    circus.servers.remove(&first).unwrap();
    // The host ends before the time for the undo is over.
    Circus::host(&circus.folder).clean().await;
    assert!(circus.asked().contains(&format!("logout {first}")));
    assert_eq!(circus.list().get("removed"), None);
}

#[tokio::test]
async fn servers_of_the_agents_come_without_a_change_of_their_settings() {
    let circus = Circus::start("mcp-import");
    let claude = r#"{ "mcpServers": { "My Web": { "type": "http", "url": "https://a.example.com/mcp" } } }"#;
    let codex = "# mine\n[mcp_servers.web]\nurl = \"https://a.example.com/mcp/\"\n[mcp_servers.db]\ncommand = \"db\"\n\
        env = { TOKEN = \"hunter2\" }\n";
    fs::create_dir_all(circus.file(".codex")).unwrap();
    fs::write(circus.file(".claude.json"), claude).unwrap();
    fs::write(circus.file(".codex/config.toml"), codex).unwrap();

    let offers = circus.servers.found().unwrap();
    assert_eq!(offers.iter().map(|offer| offer.name.as_str()).collect::<Vec<_>>(), ["My-Web", "db"]);
    assert_eq!(offers[0].agents, ["claude", "codex"]);
    assert!(!serde_json::to_string(&offers).unwrap().contains("hunter2"));

    let keys: Vec<_> = offers.into_iter().map(|offer| offer.key).collect();
    assert_eq!(circus.servers.import(&keys).unwrap().len(), 2);
    assert!(circus.servers.found().unwrap().iter().all(|offer| offer.is_there));
    assert_eq!(circus.servers.import(&keys).unwrap(), Vec::<String>::new());
    assert_eq!(circus.list()["servers"][1]["env"]["TOKEN"], "hunter2");
    assert_eq!(fs::read_to_string(circus.file(".claude.json")).unwrap(), claude);
    assert_eq!(fs::read_to_string(circus.file(".codex/config.toml")).unwrap(), codex);
}

#[tokio::test]
async fn an_agent_keeps_its_own_copy_of_a_server_that_does_not_work_here() {
    let circus = Circus::start("mcp-copies");
    let own = r#"{ "mcpServers": { "Mine": { "command": "db" }, "web": { "url": "https://login.example.com" } } }"#;
    fs::write(circus.file(".claude.json"), own).unwrap();
    let copies = || -> Vec<String> {
        circus.servers.copies("claude", &circus.folder.0).into_iter().map(|own| own.name).collect()
    };
    assert_eq!(copies(), Vec::<String>::new());
    let db = circus.add("db", "db", "").unwrap();
    let web = circus.add("web", "https://login.example.com", "").unwrap();
    circus.wait_for(&db, State::Ready).await;
    circus.wait_for(&web, State::Login).await;
    assert_eq!(copies(), ["Mine"]);
    circus.change(&db, json!({ "on": false }));
    assert_eq!(copies(), Vec::<String>::new());
}

#[tokio::test]
async fn a_list_that_nobody_can_read_is_not_replaced() {
    let circus = Circus::start("mcp-half");
    fs::create_dir_all(circus.servers.file().parent().unwrap()).unwrap();
    fs::write(circus.servers.file(), "{ \"hunter2").unwrap();
    let error = circus.add("db", "npx db", "").unwrap_err();
    assert!(!format!("{error:#}").contains("hunter2"));
    assert_eq!(fs::read_to_string(circus.servers.file()).unwrap(), "{ \"hunter2");
}
