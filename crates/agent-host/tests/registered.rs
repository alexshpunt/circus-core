//! Agents that the user or an extension adds, from their description to a chat.

mod common;

use std::{
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};

use agent_host::{
    agents::{AgentSpec, Protocol},
    extensions::Extensions,
    journal::Journal,
    keeper::Keepers,
    registered::{Places, Registered},
    schema::Schema,
    server::Host,
    summaries::SettingsFile,
};
use serde_json::{Value, json};

use common::{Run, ask, empty_history, exchange, fake_agent, hosts::Hosts, records, serve, update};

const OLD_AGENT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake-old-agent.mjs");

/// A host with the agent `fake` of the product and the home of a user.
struct Home {
    folder: PathBuf,
    address: SocketAddr,
    journal: Arc<Journal>,
}

impl Home {
    async fn open(name: &str) -> Self {
        Self::open_with(name, None).await
    }

    async fn open_with(name: &str, keepers: Option<Keepers>) -> Self {
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(folder.join(".circus")).unwrap();
        let journal = Arc::new(Journal::create(&folder.join("journal")).unwrap());
        let settings = Arc::new(SettingsFile::open(&folder.join("settings.json")).unwrap());
        let product = [fake_agent(Protocol::AcpV1, "fake-opencode.mjs")];
        let names = product.iter().map(|agent| agent.id.clone()).collect();
        let places = Places::new(names, &folder, &folder.join("host"), settings.clone());
        let schema = Arc::new(Schema::pinned());
        let host = Host::new(product.into(), Extensions::default(), journal.clone(), schema, empty_history(), settings);
        let host =
            host.with_registered(Arc::new(places), move |agent| AgentSpec::of_registered(agent, keepers.clone()));
        Self { address: serve(host).await, folder, journal }
    }

    fn describe(&self, agents: &Value) {
        fs::write(self.folder.join(".circus/agents.json"), agents.to_string()).unwrap();
    }

    async fn agents(&self) -> Vec<String> {
        let agents: Value = serde_json::from_str(&ask(self.address, "GET", "/agents", "").await).unwrap();
        agents.as_array().unwrap().iter().map(|agent| agent["id"].as_str().unwrap().to_owned()).collect()
    }

    async fn problems(&self) -> Vec<(Option<String>, String)> {
        let found: Value = serde_json::from_str(&ask(self.address, "GET", "/registered", "").await).unwrap();
        let problems = found["problems"].as_array().unwrap().iter();
        let text = |value: &Value| value.as_str().map(str::to_owned);
        problems.map(|problem| (text(&problem["id"]), text(&problem["message"]).unwrap())).collect()
    }

    /// Opens a session and returns the answer.
    async fn open_session(&self, agent: &str) -> Value {
        let params = json!({ "cwd": self.folder, "mcpServers": [] });
        let message = json!({ "jsonrpc": "2.0", "id": "open", "method": "session/new", "params": params });
        let path = format!("/agents/{agent}/messages");
        let answer = exchange(self.address, "POST", &path, "", &message.to_string()).await;
        assert!(answer.starts_with("HTTP/1.1 202"), "{answer}");
        for _ in 0..1500 {
            let answered = |record: &Value| record["message"]["id"] == "open" && record["direction"] == "from_agent";
            if let Some(record) = records(&self.journal).into_iter().find(answered) {
                return record["message"].clone();
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("the session does not open: {:#?}", records(&self.journal));
    }
}

fn old_agent(arguments: &[&str]) -> Value {
    let command: Vec<_> = ["node", OLD_AGENT].iter().chain(arguments).collect();
    json!({ "name": "Old agent", "command": command })
}

fn values(options: &Value) -> Vec<(&str, &str)> {
    let options = options.as_array().unwrap().iter();
    options.map(|one| (one["configId"].as_str().unwrap(), one["currentValue"].as_str().unwrap())).collect()
}

#[tokio::test]
async fn modes_and_models_are_options_and_a_message_without_an_id_stays_whole() {
    let run = Run::start("old-agent", Protocol::AcpV1, "fake-old-agent.mjs").await;
    let model = json!({ "configId": "model", "type": "id", "value": "big" });
    let opened = run.request(1, "session/new", json!({ "cwd": run.folder, "configOptions": [model] })).await;
    assert_eq!(values(&opened["configOptions"]), [("model", "big"), ("mode", "ask")]);
    assert_eq!(opened["configOptions"][1]["options"][1]["value"], "code");

    let change = json!({ "sessionId": "old_1", "configId": "mode", "type": "id", "value": "code" });
    let changed = run.request(2, "session/set_config_option", change.clone()).await;
    assert_eq!(values(&changed["configOptions"]), [("model", "big"), ("mode", "code")]);
    let change = json!({ "sessionId": "old_1", "configId": "mode", "type": "id", "value": "ask" });
    run.request(3, "session/set_config_option", change).await;

    let prompt = json!([{ "type": "text", "text": "Go" }]);
    run.request(4, "session/prompt", json!({ "sessionId": "old_1", "prompt": prompt })).await;
    run.wait_until_idle().await;
    let records = run.records();
    let updates: Vec<_> = records.iter().map(update).collect();
    let mode = updates.iter().find(|update| update["sessionUpdate"] == "config_option_update").unwrap();
    assert_eq!(values(&mode["configOptions"]), [("model", "big"), ("mode", "code")]);

    let chunks = updates.iter().filter(|update| update["sessionUpdate"] == "agent_message_chunk");
    let ids: Vec<_> = chunks.map(|update| update["messageId"].as_str().unwrap()).collect();
    assert_eq!(ids.len(), 3);
    assert!(ids[0] == ids[1] && ids[1] != ids[2], "{ids:?}");
}

#[tokio::test]
async fn an_agent_that_cannot_go_on_says_so() {
    let run = Run::start("old-agent-ends", Protocol::AcpV1, "fake-old-agent.mjs").await;
    let params = json!({ "sessionId": "old_1", "cwd": run.folder, "replayFrom": { "type": "start" } });
    run.send(1, "session/resume", params);
    let error = run.answer_to(1).await["error"]["message"].as_str().unwrap().to_owned();
    assert!(error.contains("Start a new chat"), "{error}");
    let listed = run.request(2, "session/list", json!({})).await;
    assert_eq!(listed["sessions"], json!([]));
}

#[tokio::test]
async fn an_agent_that_goes_on_without_its_former_messages_can_work() {
    let agent = AgentSpec::new("fake", "Fake", Protocol::AcpV1, &["node", OLD_AGENT, "resume"]);
    let run = Run::start_agent("old-agent-resumes", agent).await;
    let params = json!({ "sessionId": "old_1", "cwd": run.folder, "replayFrom": { "type": "start" } });
    let opened = run.request(1, "session/resume", params).await;
    assert_eq!(values(&opened["configOptions"]), [("model", "small"), ("mode", "ask")]);
    let prompt = json!([{ "type": "text", "text": "Go" }]);
    run.request(2, "session/prompt", json!({ "sessionId": "old_1", "prompt": prompt })).await;
    run.wait_until_idle().await;
}

/// Each session has a process of its own, and this agent keeps its login only in a process.
#[tokio::test]
async fn a_login_counts_for_the_next_sessions_and_after_a_new_start() {
    let login = Path::new(env!("CARGO_TARGET_TMPDIR")).join("old-agent-login/old");
    let _ = fs::remove_file(&login);
    let agent = || {
        let registration = serde_json::from_value(old_agent(&["needs-login"])).unwrap();
        let registered = Registered { id: "fake".to_owned(), registration, extension: None, login: login.clone() };
        AgentSpec::of_registered(registered, None)
    };
    let run = Run::start_agent("old-agent-login-run", agent()).await;
    let params = json!({ "cwd": run.folder });
    run.send(1, "session/new", params.clone());
    let refused = run.answer_to(1).await;
    let error = json!({ "code": -32000, "message": "Authentication required: Run old-agent login" });
    assert_eq!(refused["error"], error);
    run.request(2, "auth/login", json!({ "methodId": "browser" })).await;
    assert_eq!(run.request(3, "session/new", params.clone()).await["sessionId"], "old_1");
    run.agent.stop().await;

    let run = Run::start_agent("old-agent-login-again", agent()).await;
    assert_eq!(run.request(1, "session/new", params).await["sessionId"], "old_1");
}

#[tokio::test]
async fn an_agent_of_the_user_can_be_a_helper() {
    let hosts = Hosts::new("registered", Protocol::AcpV1, "fake-old-agent.mjs");
    let home = Home::open_with("registered-helper", hosts.agent().keepers).await;
    let mut keyed = old_agent(&["needs-key"]);
    keyed["env"] = json!({ "OLD_AGENT_KEY": "secret" });
    home.describe(&json!({ "old": keyed }));
    let wanted = json!({ "folder": home.folder, "agent": "old", "options": { "mode": "code" }, "model": "big" });
    let answer = ask(home.address, "POST", "/helpers", &wanted.to_string()).await;
    let helper: Value = serde_json::from_str(&answer).unwrap_or_else(|_| panic!("{answer}"));
    assert_eq!((&helper["agent"], &helper["session"]), (&json!("old"), &json!("old_1")));
    assert!(helper["terminal"].is_string(), "{helper}");
    ask(home.address, "POST", "/agents/old/stop", "").await;
}

#[tokio::test]
async fn an_agent_of_the_file_works_next_to_the_others() {
    let home = Home::open("registered-file").await;
    assert_eq!(home.agents().await, ["fake"]);
    let mut keyed = old_agent(&["needs-key"]);
    keyed["env"] = json!({ "OLD_AGENT_KEY": "secret" });
    home.describe(&json!({ "old": keyed }));
    // It is there without a new start of the host, also for a caller who did not ask for the list.
    let opened = home.open_session("old").await;
    assert_eq!(opened["result"]["sessionId"], "old_1", "{opened}");
    assert_eq!(home.agents().await, ["fake", "old"]);
    let list = ask(home.address, "GET", "/agents", "").await;
    assert!(!list.contains("secret"), "{list}");

    home.describe(&json!({}));
    assert_eq!(home.agents().await, ["fake"]);
    // A window still shows the chats of the removed agent.
    let page = json!({ "session": "old_1" }).to_string();
    let page = exchange(home.address, "POST", "/agents/old/history", "", &page).await;
    assert!(page.starts_with("HTTP/1.1 200") && page.contains(r#""updates""#), "{page}");
}

#[tokio::test]
async fn a_wrong_description_leaves_the_others_usable() {
    let home = Home::open("registered-wrong").await;
    home.describe(&json!({
        "Bad Name": old_agent(&[]),
        "empty": { "name": "Empty", "command": [] },
        "fake": old_agent(&[]),
        "good": old_agent(&[]),
        "typo": { "name": "Typo", "comand": ["x"] },
    }));
    assert_eq!(home.agents().await, ["fake", "good"]);
    let problems = home.problems().await;
    let ids: Vec<_> = problems.iter().map(|(id, _)| id.as_deref().unwrap()).collect();
    assert_eq!(ids, ["Bad Name", "empty", "fake", "typo"]);
    assert!(problems[2].1.contains("fake is an agent of Circus"), "{problems:?}");

    // The user saves the file in the middle of a change.
    fs::write(home.folder.join(".circus/agents.json"), "{ \"good\": ").unwrap();
    assert_eq!(home.agents().await, ["fake", "good"]);
    assert_eq!(home.problems().await.len(), 1);
}

#[tokio::test]
async fn an_extension_brings_an_agent_from_its_own_folder() {
    let home = Home::open("registered-extension").await;
    let folder = home.folder.join(".circus/extensions/team-agent");
    fs::create_dir_all(&folder).unwrap();
    fs::copy(OLD_AGENT, folder.join("agent.mjs")).unwrap();
    fs::write(folder.join("mark.svg"), "<svg/>").unwrap();
    let command = ["node", "{folder}/agent.mjs"];
    let agent = json!({ "name": "Team agent", "command": command, "icon": "{folder}/mark.svg" });
    fs::write(folder.join("package.json"), json!({ "circus": { "agents": { "team": agent } } }).to_string()).unwrap();
    assert_eq!(home.agents().await, ["fake", "team"]);
    let list = ask(home.address, "GET", "/agents", "").await;
    assert!(list.contains("data:image/svg+xml;base64,PHN2Zy8+"), "{list}");
    assert_eq!(home.open_session("team").await["result"]["sessionId"], "old_1");

    let answer = exchange(home.address, "DELETE", "/registered/team", "", "").await;
    assert!(answer.contains("An extension brings this agent"), "{answer}");
}

#[tokio::test]
async fn a_saved_agent_answers_first() {
    let home = Home::open("registered-save").await;
    let save = async |id: &str, agent: Value| {
        exchange(home.address, "PUT", &format!("/registered/{id}"), "", &agent.to_string()).await
    };
    let saved = save("old", old_agent(&[])).await;
    assert!(saved.starts_with("HTTP/1.1 200") && saved.contains(r#""protocol":"acp_v1""#), "{saved}");
    let failed = save("keyed", old_agent(&["needs-key"])).await;
    assert!(failed.starts_with("HTTP/1.1 400") && failed.contains("OLD_AGENT_KEY is missing"), "{failed}");
    let missing = save("missing", json!({ "name": "Missing", "command": ["no-such-agent"] })).await;
    assert!(missing.starts_with("HTTP/1.1 400") && missing.contains("no-such-agent"), "{missing}");
    assert!(save("fake", old_agent(&[])).await.contains("fake is an agent of Circus"));
    assert_eq!(home.agents().await, ["fake", "old"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let rights = fs::metadata(home.folder.join(".circus/agents.json")).unwrap().permissions().mode();
        assert_eq!(rights & 0o777, 0o600);
    }

    let removed = exchange(home.address, "DELETE", "/registered/old", "", "").await;
    assert!(removed.starts_with("HTTP/1.1 204"), "{removed}");
    assert_eq!(home.agents().await, ["fake"]);
}
