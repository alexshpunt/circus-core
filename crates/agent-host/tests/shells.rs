//! The terminals that the user starts, with a fake Herdr Core.

mod common;

use std::{fs, net::SocketAddr, sync::Arc, time::Duration};

use agent_host::{
    agents::{AgentSpec, Protocol},
    extensions::Extensions,
    journal::Journal,
    schema::Schema,
    server::Host,
    summaries::SettingsFile,
};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

use common::{
    ask, empty_history, exchange,
    hosts::{Folder, Hosts, PATIENCE, until},
    records, serve,
};

struct Window<'a> {
    hosts: &'a Hosts,
    folder: &'a Folder,
    journal: Arc<Journal>,
    address: SocketAddr,
}

impl<'a> Window<'a> {
    async fn open(hosts: &'a Hosts, folder: &'a Folder) -> Self {
        fs::create_dir_all(hosts.terminals()).unwrap();
        fs::write(folder.0.join("core"), hosts.terminals().to_str().unwrap()).unwrap();
        let journal = Arc::new(Journal::create(&folder.0.join("journal")).unwrap());
        let settings = Arc::new(SettingsFile::open(&folder.0.join("settings.json")).unwrap());
        let schema = Arc::new(Schema::pinned());
        let agents = vec![hosts.agent(), AgentSpec { id: "codex".to_owned(), ..hosts.agent() }];
        let host =
            Arc::new(Host::new(agents, Extensions::default(), journal.clone(), schema, empty_history(), settings));
        let (listens, watches) = (host.clone(), host.clone());
        tokio::spawn(async move { listens.follow_helpers().await });
        tokio::spawn(async move { watches.follow_shells().await });
        Self { hosts, folder, journal, address: serve(host).await }
    }

    async fn start(&self, chat: &str) -> Value {
        self.start_as(Uuid::now_v7(), chat).await
    }

    async fn start_as(&self, id: Uuid, chat: &str) -> Value {
        let wanted = json!({ "id": id, "chat": chat, "folder": self.folder.0 }).to_string();
        serde_json::from_str(&ask(self.address, "POST", "/shells", &wanted).await).unwrap()
    }

    /// The chat and the number of each terminal of this test. The fake Core tells every host about all of them.
    async fn listed(&self) -> Vec<(String, u64)> {
        // Right after the start of the host there is no list yet.
        let listed: Option<Vec<Value>> = serde_json::from_str(&ask(self.address, "GET", "/shells", "").await).unwrap();
        let own =
            listed.iter().flatten().filter(|shell| self.hosts.terminals().join(shell["id"].as_str().unwrap()).exists());
        own.map(|shell| (shell["chat"].as_str().unwrap().to_owned(), shell["number"].as_u64().unwrap())).collect()
    }

    /// The program in the terminal ends by itself some seconds after its start.
    fn end(&self, shell: &Value, exit_code: Value, seconds: i64) {
        let started: Timestamp = shell["started_at"].as_str().unwrap().parse().unwrap();
        let ended = started + SignedDuration::from_secs(seconds);
        let address = self.hosts.terminals().join(shell["id"].as_str().unwrap());
        self.hosts.tell(&json!({ "method": "event", "params": { "terminal": address, "type": "finished", "data": {
            "reason": "exited", "exit_code": exit_code, "finished_ms": ended.as_millisecond(),
        } } }));
    }

    /// Waits for the list. The core tells about an end a moment later.
    async fn shows(&self, shells: &[(&str, u64)]) {
        let wanted: Vec<_> = shells.iter().map(|(chat, number)| ((*chat).to_owned(), *number)).collect();
        let looks = async {
            while self.listed().await != wanted {
                sleep(Duration::from_millis(10)).await;
            }
        };
        let come = timeout(PATIENCE, looks).await;
        assert!(come.is_ok(), "{:?} is not {wanted:?}", self.listed().await);
    }

    async fn stop(&self, shell: &Value) -> String {
        let path = format!("/shells/{}", shell["id"].as_str().unwrap());
        let answer = exchange(self.address, "DELETE", &path, "", "").await;
        answer.lines().next().unwrap().to_owned()
    }

    /// How often the windows heard that the list is another one.
    fn notes(&self) -> usize {
        let is_note = |record: &&Value| record["message"]["method"] == "_circus/shells_changed";
        records(&self.journal).iter().filter(is_note).count()
    }

    /// The core tells something about the terminal.
    fn tell(&self, shell: &Value, kind: &str, data: Value) {
        let address = self.hosts.terminals().join(shell["id"].as_str().unwrap());
        self.hosts.tell(&json!({ "method": "event", "params": { "terminal": address, "type": kind, "data": data } }));
    }
}

// The fake Core tells every host about the terminals of all tests, so each test has a chat of its own.
#[tokio::test]
async fn the_user_starts_and_stops_terminals_in_a_chat() {
    let (hosts, folder) = (Hosts::new("shells", Protocol::PiRpc, "fake-pi.mjs"), Folder::new("shells"));
    let window = Window::open(&hosts, &folder).await;

    let first = window.start("shop").await;
    // Two presses at once.
    let (second, third) = tokio::join!(window.start("shop"), window.start("shop"));
    window.start("blog").await;
    let mut numbers = [&first, &second, &third].map(|shell| shell["number"].as_u64().unwrap());
    numbers.sort_unstable();
    assert_eq!(numbers, [1, 2, 3]);
    let id = first["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(window.start_as(id, "shop").await, first);
    assert_eq!((&first["ended_at"], &first["exit_code"]), (&Value::Null, &Value::Null));
    let output = format!("/terminals/{}/output", first["id"].as_str().unwrap());
    assert_eq!(ask(window.address, "GET", &output, "").await, "$");
    let last = window.listed().await;
    assert_eq!((last.len(), &last[3]), (4, &("blog".to_owned(), 1)));

    let told = window.notes();
    assert_eq!(window.stop(&first).await, "HTTP/1.1 204 No Content");
    window.shows(&[("shop", 2), ("shop", 3), ("blog", 1)]).await;
    until("the note", || window.notes() > told).await;
    // The free number goes to the next one, and the others keep theirs.
    assert_eq!(window.start("shop").await["number"], 1);
    let unknown = json!({ "id": "none" });
    assert_eq!(window.stop(&unknown).await, "HTTP/1.1 404 Not Found");
}

#[tokio::test]
async fn a_window_hears_what_a_program_tells_the_user_and_where_it_works() {
    let (hosts, folder) = (Hosts::new("shells-news", Protocol::PiRpc, "fake-pi.mjs"), Folder::new("shells-news"));
    let window = Window::open(&hosts, &folder).await;
    let shell = window.start("news").await;
    assert_eq!(shell["folder"], json!(folder.0));

    let told = window.notes();
    window.tell(&shell, "foreground", json!({ "name": "bash", "argv": ["bash"], "cwd": "/shop/src" }));
    // Nothing is known about the next program. The folder stays.
    window.tell(&shell, "foreground", Value::Null);
    window.tell(&shell, "notification", json!({ "title": null, "body": "Build is done" }));
    window.tell(&shell, "notification", json!({ "title": "Tests", "body": "2 failed" }));
    window.hosts.tell(&json!({ "method": "event", "params": {
        "terminal": "of-nobody", "type": "notification", "data": { "title": null, "body": "Other" },
    } }));

    let news = || -> Vec<Value> {
        let records = records(&window.journal);
        let news = records.iter().map(|record| &record["message"]);
        news.filter(|message| message["method"] == "_circus/shell_notified")
            .map(|news| news["params"].clone())
            .collect()
    };
    until("the news", || news().iter().any(|news| news["title"] == "Tests")).await;
    let news: Vec<_> = news().into_iter().filter(|news| news["id"] == shell["id"]).collect();
    assert_eq!(news.len(), 2);
    assert_eq!((&news[0]["chat"], &news[0]["title"]), (&json!("news"), &Value::Null));
    assert_eq!(news[0]["body"], "Build is done");
    assert!(news[1]["time"].as_str().unwrap().parse::<Timestamp>().unwrap() <= Timestamp::now());

    until("the note about the folder", || window.notes() > told).await;
    let listed: Vec<Value> = serde_json::from_str(&ask(window.address, "GET", "/shells", "").await).unwrap();
    let now = listed.iter().find(|listed| listed["id"] == shell["id"]).unwrap();
    assert_eq!(now["folder"], "/shop/src");
}

#[tokio::test]
async fn a_shell_that_failed_stays_and_one_that_the_user_left_goes() {
    let (hosts, folder) = (Hosts::new("shells-end", Protocol::PiRpc, "fake-pi.mjs"), Folder::new("shells-end"));
    let window = Window::open(&hosts, &folder).await;
    let start = async || window.start("left").await;
    let [left, after_error, broken, crashed] = [start().await, start().await, start().await, start().await];

    window.end(&left, json!(0), 1);
    // The last command of the user failed, and then came `exit`.
    window.end(&after_error, json!(1), 60);
    window.end(&broken, json!(127), 1);
    window.end(&crashed, Value::Null, 60);
    window.shows(&[("left", 3), ("left", 4)]).await;

    assert_eq!(window.stop(&broken).await, "HTTP/1.1 204 No Content");
    window.shows(&[("left", 4)]).await;
}

#[tokio::test]
async fn the_next_host_knows_the_terminals_and_no_agent_does() {
    let (hosts, folder) = (Hosts::new("shells-again", Protocol::PiRpc, "fake-pi.mjs"), Folder::new("shells-again"));
    let started = Window::open(&hosts, &folder).await.start("kept").await;

    let next = Window::open(&hosts, &folder).await;
    until("the first list", || next.notes() > 0).await;
    next.shows(&[("kept", 1)]).await;
    let wanted = json!({ "folder": folder.0, "agent": "fake" }).to_string();
    let helper: Value = serde_json::from_str(&ask(next.address, "POST", "/helpers", &wanted).await).unwrap();
    assert!(helper["session"].is_string());
    let of_agents = records(&next.journal).into_iter().filter(|record| record["agent"] != "");
    let id = started["id"].as_str().unwrap();
    assert!(of_agents.into_iter().all(|record| !record.to_string().contains(id)));
    ask(next.address, "POST", "/agents/fake/stop", "").await;
}

#[tokio::test]
async fn a_program_in_a_terminal_on_wsl_can_open_the_browser() {
    let (hosts, folder) = (Hosts::new("shells-web", Protocol::PiRpc, "fake-pi.mjs"), Folder::new("shells-web"));
    let started = Window::open(&hosts, &folder).await.start("web").await;
    let terminal = fs::read(hosts.terminals().join(started["id"].as_str().unwrap())).unwrap();
    let terminal: Value = serde_json::from_slice(&terminal).unwrap();

    let release = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    let needs_help = release.to_lowercase().contains("microsoft") && std::env::var_os("BROWSER").is_none();
    let script = terminal["env"]["BROWSER"].as_str();
    assert_eq!(script.is_some_and(|script| fs::exists(script).unwrap()), needs_help, "{terminal}");
}

#[tokio::test]
async fn a_start_that_fails_tells_the_reason() {
    let (hosts, folder) = (Hosts::new("shells-fail", Protocol::PiRpc, "fake-pi.mjs"), Folder::new("shells-fail"));
    let window = Window::open(&hosts, &folder).await;
    let missing = folder.0.join("missing");
    let wanted = json!({ "id": Uuid::now_v7(), "chat": "refused", "folder": missing }).to_string();
    let answer = exchange(window.address, "POST", "/shells", "", &wanted).await;
    assert!(
        answer.starts_with("HTTP/1.1 502") && answer.contains("no folder ") && answer.contains("missing"),
        "{answer}"
    );
    assert_eq!(window.listed().await, Vec::new());
    assert_eq!(window.start("refused").await["number"], 1);
}

#[tokio::test]
async fn an_install_is_a_terminal_that_runs_the_shown_command_once() {
    let (hosts, folder) = (Hosts::new("installs", Protocol::PiRpc, "fake-pi.mjs"), Folder::new("installs"));
    let window = Window::open(&hosts, &folder).await;
    // The agent of the tests has no installer.
    let listed: Vec<Value> = serde_json::from_str(&ask(window.address, "GET", "/installs", "").await).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["id"], "codex");

    let wanted = json!({ "id": Uuid::now_v7(), "folder": folder.0 }).to_string();
    let started = ask(window.address, "POST", "/installs/codex", &wanted).await;
    let started: Value = serde_json::from_str(&started).unwrap();
    assert_eq!(window.listed().await, [("install:codex".to_owned(), 1)]);
    let terminal = fs::read(hosts.terminals().join(started["id"].as_str().unwrap())).unwrap();
    let terminal: Value = serde_json::from_slice(&terminal).unwrap();
    assert_eq!(terminal["keep"], false);
    assert_eq!(terminal["program"].as_array().unwrap().last(), Some(&listed[0]["command"]));

    let refused = exchange(window.address, "POST", "/installs/fake", "", &wanted).await;
    assert!(refused.contains("no installer"), "{refused}");
}
