//! The switches and the data of the extensions of Circus on their way to Pi and back.

mod common;

use std::{
    collections::BTreeMap,
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

use agent_host::{
    agents::{AgentSpec, Protocol},
    extensions::{Extension, Extensions, Switches, packages},
    history::{Conversation, Store},
    journal::Journal,
    schema::Schema,
    server::Host,
    summaries::{Settings, SettingsFile},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::sleep,
};

use common::{
    Run, ask, empty_history, exchange, fake_agent,
    hosts::{Folder, Hosts, PATIENCE, until},
    records, serve,
};

const NAME: &str = "board";

fn extended(agent: AgentSpec) -> AgentSpec {
    let board = Extension {
        name: NAME.to_owned().try_into().unwrap(),
        title: None,
        entries: vec!["test:got".to_owned()],
        instructions: vec!["Move".to_owned(), "the cards".to_owned()],
        packages: BTreeMap::new(),
    };
    let recordings = std::env::temp_dir().join(format!("circus-recordings-{}", std::process::id()));
    agent.extended_by(vec![board].into(), Path::new("bridge.js")).recording_to(recordings)
}

fn extended_pi() -> AgentSpec {
    extended(fake_agent(Protocol::PiRpc, "fake-pi.mjs"))
}

fn switch(on: bool) -> Value {
    json!({ "name": NAME, "on": on, "instructions": "Move\nthe cards" })
}

async fn open_session(run: &Run, id: u64) -> String {
    let opened = run.request(id, "session/new", json!({ "cwd": std::env::temp_dir() })).await;
    let commands = opened["availableCommands"].to_string();
    assert!(!commands.contains("circus-"), "{commands}");
    opened["sessionId"].as_str().unwrap().to_owned()
}

/// Waits until Pi stored this command, and returns the message with its entry.
async fn stored(run: &Run, session: &str, command: &str, data: Value) -> Value {
    let expected = Value::String(format!("/{command} {data}"));
    run.wait_for(|record| {
        let message = &record["message"];
        message["method"] == "_app.circus/entries"
            && message["params"]["sessionId"] == session
            && message["params"]["entries"][0]["data"] == expected
    })
    .await
}

fn turn(run: &Run, on: bool) {
    let mut settings = run.settings.get();
    settings.extensions_off = if on { vec![] } else { vec![NAME.to_owned()] };
    run.settings.set(settings).unwrap();
}

#[tokio::test]
async fn each_pi_learns_the_switch_when_it_starts_and_when_the_user_changes_it() {
    let run = Run::start_agent("extensions-switch", extended_pi()).await;
    let first = open_session(&run, 1).await;
    stored(&run, &first, "circus-switch", switch(true)).await;

    turn(&run, false);
    stored(&run, &first, "circus-switch", switch(false)).await;
    let later = open_session(&run, 2).await;
    stored(&run, &later, "circus-switch", switch(false)).await;
}

#[tokio::test]
async fn data_reaches_pi_and_only_the_wanted_entries_come_back_and_stay() {
    let store: Arc<Store> = empty_history();
    let run = Run::start_with_history("extensions-data", extended_pi(), store).await;
    let session = open_session(&run, 1).await;
    let data = json!({ "name": NAME, "type": "move", "data": { "card": 7 } });
    let mut params = data.clone();
    params["sessionId"] = session.as_str().into();
    let answer = run.request(2, "_app.circus/session/send", params).await;
    assert_eq!(answer, json!({}));
    stored(&run, &session, "circus-send", data).await;

    // The window reads them from the history while the agent sleeps.
    run.agent.stop().await;
    let entries = run.agent.page(&session, None).unwrap().entries;
    let kinds: Vec<_> = entries.iter().map(|entry| &entry["customType"]).collect();
    // The common instructions switch, the board switch and the data.
    assert_eq!(kinds, ["test:got", "test:got", "test:got"], "{entries:#?}");
}

/// A home with a package of Pi, which the settings of Pi do not name yet, and a host with a Pi that works.
struct Machine {
    home: Folder,
    extensions: Extensions,
    settings: Arc<SettingsFile>,
    journal: Arc<Journal>,
    address: SocketAddr,
}

impl Machine {
    async fn start(name: &str) -> Self {
        let home = Folder::new(name);
        fs::create_dir_all(home.0.join(".pi/agent/board")).unwrap();
        let package = json!({ "circus": { "name": NAME, "instructions": ["Move", "the cards"] } });
        fs::write(home.0.join(".pi/agent/board/package.json"), package.to_string()).unwrap();
        let extensions = Extensions::open_in(home.0.clone(), home.0.join("extensions.json"));

        let journal = Arc::new(Journal::create(&home.0.join("journal")).unwrap());
        let settings = Arc::new(SettingsFile::open(&home.0.join("settings.json")).unwrap());
        let agent = fake_agent(Protocol::PiRpc, "fake-pi.mjs").extended_by(extensions.clone(), Path::new("bridge.js"));
        let schema = Arc::new(Schema::pinned());
        let host =
            Host::new(vec![agent], extensions.clone(), journal.clone(), schema, empty_history(), settings.clone());
        let address = serve(host).await;
        let open = json!({ "jsonrpc": "2.0", "id": 1, "method": "session/new", "params": { "cwd": home.0 } });
        ask(address, "POST", "/agents/fake/messages", &open.to_string()).await;
        let opened = || records(&journal).iter().any(|record| record["message"]["result"]["sessionId"].is_string());
        until("the session opens", opened).await;
        Self { home, extensions, settings, journal, address }
    }

    fn install(&self) {
        fs::write(self.home.0.join(".pi/agent/settings.json"), r#"{"packages":["board"]}"#).unwrap();
    }

    fn pi_knows(&self, switch: &Value) -> bool {
        let command = format!("/circus-switch {switch}");
        records(&self.journal).iter().any(|record| record["native"]["message"] == command)
    }

    async fn stop(self) {
        ask(self.address, "POST", "/agents/fake/stop", "").await;
    }
}

#[tokio::test]
async fn common_instructions_reach_a_working_pi_and_can_be_cleared() {
    let machine = Machine::start("common-instructions").await;
    let read = async || {
        let body = ask(machine.address, "GET", "/settings", "").await;
        serde_json::from_str::<Value>(&body).unwrap()["settings"]["instructions"].clone()
    };
    assert_eq!(read().await, "");
    let change = async |text: &str| {
        let settings = json!({ "instructions": text });
        ask(machine.address, "PUT", "/settings", &settings.to_string()).await;
        let switch = json!({ "name": "user_instructions", "on": !text.trim().is_empty(), "instructions": text });
        until("Pi learns the instructions", || machine.pi_knows(&switch)).await;
    };
    change("One\n  two").await;
    // A window from before this setting must not clear it.
    ask(machine.address, "PUT", "/settings", "{}").await;
    assert_eq!(read().await, "One\n  two");
    change("Revised").await;
    change(" ").await;
    assert_eq!(Switches::new(machine.extensions.clone(), machine.settings.clone()).instructions(), None);
    machine.stop().await;
}

/// The user installs an extension while the host works, and opens Circus again.
#[tokio::test]
async fn a_new_window_brings_its_new_extension_to_a_working_pi() {
    let machine = Machine::start("extensions-new").await;
    assert!(!machine.pi_knows(&switch(true)));
    machine.install();
    ask(machine.address, "GET", "/agents", "").await;
    until("Pi learns the switch", || machine.pi_knows(&switch(true))).await;
    machine.stop().await;
}

/// Circus comes with extensions of its own, which are no packages of Pi.
#[tokio::test]
async fn extensions_of_the_interface_reach_the_agents_and_stay_without_a_window() {
    let machine = Machine::start("extensions-brought").await;
    machine.install();
    let bring = async |extensions: Value| {
        let answer = exchange(machine.address, "PUT", "/extensions", "", &extensions.to_string()).await;
        answer.split(' ').nth(1).unwrap().to_owned()
    };
    let pages = json!({ "name": "pages", "instructions": ["Show", "a page"] });
    let own_board = json!({ "name": NAME, "instructions": ["Ask first"] });
    assert_eq!(bring(json!([pages, own_board])).await, "204");
    let told = json!({ "name": "pages", "on": true, "instructions": "Show\na page" });
    until("Pi learns the switch", || machine.pi_knows(&told)).await;

    let instructions = |extensions| Switches::new(extensions, machine.settings.clone()).instructions();
    let expected = Some("Show\na page\n\nAsk first".to_owned());
    assert_eq!(instructions(machine.extensions.clone()), expected);
    // The next host starts an agent before a window comes.
    let next = Extensions::open_in(machine.home.0.clone(), machine.home.0.join("extensions.json"));
    assert_eq!(instructions(next), expected);

    assert_eq!(bring(json!([{ "name": "No Name" }])).await, "422");
    assert_eq!(instructions(machine.extensions.clone()), expected);
    assert_eq!(bring(json!([])).await, "204");
    assert_eq!(instructions(machine.extensions.clone()), Some("Move\nthe cards".to_owned()));

    // One that the user wrote or installed from npm stands in place of a package of Pi.
    let own = machine.home.0.join(".circus/extensions/board");
    fs::create_dir_all(&own).unwrap();
    let package = json!({ "circus": { "name": NAME, "instructions": ["Sort the cards"] } });
    fs::write(own.join("package.json"), package.to_string()).unwrap();
    ask(machine.address, "GET", "/agents", "").await;
    assert_eq!(instructions(machine.extensions.clone()), Some("Sort the cards".to_owned()));
    fs::remove_dir_all(own).unwrap();
    ask(machine.address, "GET", "/agents", "").await;
    assert_eq!(instructions(machine.extensions.clone()), Some("Move\nthe cards".to_owned()));
    machine.stop().await;
}

/// An archive with `text` in the file `guide.md`, and the package that names it.
fn archive(home: &Folder, text: &str) -> Value {
    let inner = home.0.join("made/studio-1/guide.md");
    fs::create_dir_all(inner.parent().unwrap()).unwrap();
    fs::write(&inner, text).unwrap();
    let archive = home.0.join(format!("{text}.tar.gz"));
    let made =
        Command::new("tar").arg("-czf").arg(&archive).arg("-C").arg(home.0.join("made")).arg("studio-1").status();
    assert!(made.unwrap().success());
    let hash = format!("{:x}", Sha256::digest(fs::read(&archive).unwrap()));
    // A path of Windows begins with its drive.
    let path = archive.to_str().unwrap().replace('\\', "/");
    json!({ "url": format!("file:///{}", path.trim_start_matches('/')), "sha256": hash })
}

#[tokio::test]
async fn an_extension_tells_the_agents_of_its_package_when_it_is_there() {
    let machine = Machine::start("extensions-packages").await;
    let folder = machine.home.0.join("packages/studio/tools/current").components().collect::<PathBuf>();
    let bring = async |package: &Value| {
        let studio =
            json!({ "name": "studio", "instructions": ["Read {tools}/guide.md"], "packages": { "tools": package } });
        exchange(machine.address, "PUT", "/extensions", "", &json!([studio]).to_string()).await;
    };
    let told = async || {
        let answer = ask(machine.address, "GET", "/extensions", "").await;
        serde_json::from_str::<Value>(&answer).unwrap()[0]["packages"]["tools"].clone()
    };
    let guide = || fs::read_to_string(folder.join("guide.md")).unwrap_or_default();
    let turn = |off: &[&str]| {
        let mut settings = machine.settings.get();
        settings.extensions_off = off.iter().map(|&name| name.to_owned()).collect();
        machine.settings.set(settings).unwrap();
    };
    let switches = Switches::new(machine.extensions.clone(), machine.settings.clone());
    turn(&["studio"]);
    let first = archive(&machine.home, "first");
    let mut damaged = first.clone();
    damaged["sha256"] = "0".repeat(64).into();
    bring(&damaged).await;
    tokio::spawn(packages::keep(switches.clone()));

    // Nothing comes to the machine while the extension is off.
    sleep(Duration::from_millis(200)).await;
    assert_eq!(told().await, json!({ "folder": null, "problem": null }));
    turn(&[]);
    let limit = Instant::now() + PATIENCE;
    while told().await["problem"].is_null() && Instant::now() < limit {
        sleep(Duration::from_millis(10)).await;
    }
    let problem = told().await["problem"].to_string();
    assert!(problem.contains("another SHA-256"), "{problem}");
    assert_eq!(switches.instructions(), None);

    bring(&first).await;
    let instructions = format!("Read {}/guide.md", folder.display());
    let switch = json!({ "name": "studio", "on": true, "instructions": instructions });
    until("Pi learns the folder", || machine.pi_knows(&switch)).await;
    assert_eq!(guide(), "first");
    assert_eq!(told().await, json!({ "folder": folder, "problem": null }));

    // The path of the next version is the same, and the former one stays for the programs that run.
    for text in ["second", "third"] {
        bring(&archive(&machine.home, text)).await;
        until("the next version is there", || guide() == text).await;
    }
    until("the first version is gone", || fs::read_dir(folder.parent().unwrap()).unwrap().count() == 3).await;
    assert_eq!(switches.instructions(), Some(instructions));
    machine.stop().await;
}

/// The connection of one app. It stays open between the requests.
struct App(TcpStream);

impl App {
    async fn connect(machine: &Machine) -> Self {
        Self(TcpStream::connect(machine.address).await.unwrap())
    }

    /// Brings one extension with these instructions.
    async fn bring(&mut self, version: Option<u32>, instructions: &str) {
        let query = version.map(|version| format!("?version={version}")).unwrap_or_default();
        let body = json!([{ "name": "pages", "instructions": [instructions] }]).to_string();
        let head = format!("PUT /extensions{query} HTTP/1.1\r\nhost: circus\r\ncontent-type: application/json");
        let request = format!("{head}\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        self.0.write_all(request.as_bytes()).await.unwrap();
        let mut answer = vec![];
        while !answer.ends_with(b"\r\n\r\n") {
            answer.push(self.0.read_u8().await.unwrap());
        }
        assert!(answer.starts_with(b"HTTP/1.1 204"), "{}", String::from_utf8_lossy(&answer));
    }
}

impl Machine {
    fn instructions(&self) -> String {
        Switches::new(self.extensions.clone(), self.settings.clone()).instructions().unwrap()
    }
}

#[tokio::test]
async fn an_older_app_does_not_take_back_the_extensions_of_a_newer_one() {
    let machine = Machine::start("extensions-versions").await;
    let mut unversioned = App::connect(&machine).await;
    unversioned.bring(None, "no version").await;
    let mut older = App::connect(&machine).await;
    older.bring(Some(9), "older").await;
    assert_eq!(machine.instructions(), "older");
    let mut newer = App::connect(&machine).await;
    newer.bring(Some(10), "newer").await;
    assert_eq!(machine.instructions(), "newer");

    older.bring(Some(9), "older").await;
    unversioned.bring(None, "no version").await;
    assert_eq!(machine.instructions(), "newer");
    let mut same = App::connect(&machine).await;
    same.bring(Some(10), "same version").await;
    assert_eq!(machine.instructions(), "same version");
    machine.stop().await;
}

#[tokio::test]
async fn the_user_can_go_back_to_an_older_app() {
    let machine = Machine::start("extensions-back").await;
    let mut newer = App::connect(&machine).await;
    newer.bring(Some(10), "newer").await;
    // The same app shows an earlier version of its page.
    newer.bring(Some(9), "earlier page").await;
    assert_eq!(machine.instructions(), "earlier page");
    newer.bring(Some(10), "newer").await;

    drop(newer);
    assert_eq!(machine.instructions(), "newer");
    let mut older = App::connect(&machine).await;
    // The host notices the end of the other connection a moment later.
    let limit = Instant::now() + PATIENCE;
    while machine.instructions() != "older" && Instant::now() < limit {
        older.bring(Some(8), "older").await;
        sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(machine.instructions(), "older");
    machine.stop().await;
}

/// Not only Pi: the host itself keeps the data.
#[tokio::test]
async fn data_that_an_extension_stores_in_a_chat_reaches_all_windows_and_stays() {
    let machine = Machine::start("extensions-entries").await;
    let opened = |record: &Value| record["message"]["result"]["sessionId"].as_str().map(str::to_owned);
    let session = records(&machine.journal).iter().find_map(opened).unwrap();
    let add = async |kind: &str, data: Value| {
        let new = json!({ "agent": "fake", "session": session, "type": kind, "data": data });
        let entry = ask(machine.address, "POST", "/entries", &new.to_string()).await;
        serde_json::from_str::<Value>(&entry).unwrap_or_else(|_| panic!("{entry}"))
    };
    let list = async |query: &str| -> Value {
        let path = format!("/entries?agent=fake&session={session}&{query}");
        serde_json::from_str(&ask(machine.address, "GET", &path, "").await).unwrap()
    };
    let first = add("vote", json!({ "for": 1 })).await;
    let second = add("vote", json!({ "for": 2 })).await;
    let other = add("mark", json!("red")).await;
    assert_eq!(
        [&first["type"], &first["customType"], &first["data"]],
        [&json!("custom"), &json!("vote"), &json!({ "for": 1 })]
    );
    assert!(first["timestamp"].is_string() && first["id"] != second["id"]);
    assert_eq!(list("type=vote").await, json!([first, second]));

    let is_told = |record: &Value| {
        let message = &record["message"];
        message["method"] == "_app.circus/entries"
            && message["params"] == json!({ "sessionId": session, "entries": [other] })
            && record["agent"] == "fake"
    };
    assert!(records(&machine.journal).iter().any(is_told));

    let ask_page = json!({ "session": session }).to_string();
    let page = ask(machine.address, "POST", "/agents/fake/history", &ask_page).await;
    assert_eq!(serde_json::from_str::<Value>(&page).unwrap()["entries"], json!([first, second, other]));
    let unknown = exchange(machine.address, "GET", "/entries?agent=nobody&session=a&type=b", "", "").await;
    assert!(unknown.starts_with("HTTP/1.1 404"), "{unknown}");
    machine.stop().await;
}

/// The instructions that came with the last request that opened a session.
fn instructions(folder: &Folder) -> Value {
    serde_json::from_str(&fs::read_to_string(folder.0.join("instructions")).unwrap()).unwrap()
}

#[tokio::test]
async fn open_code_reads_the_instructions_from_a_file() {
    let folder = Folder::new("instructions-file");
    let agent = AgentSpec { id: "opencode".to_owned(), ..fake_agent(Protocol::AcpV1, "fake-opencode.mjs") };
    let run = Run::start_agent("instructions-file", extended(agent).instructed_in(&folder.0)).await;
    run.settings.set(Settings { instructions: "Shared".into(), ..run.settings.get() }).unwrap();
    let settings =
        || -> Value { serde_json::from_str(&fs::read_to_string(folder.0.join("settings")).unwrap()).unwrap() };
    let opened = run.request(1, "session/new", json!({ "cwd": folder.0 })).await;
    let file = folder.0.join("opencode-instructions.md");
    assert_eq!(settings()["instructions"], json!([file]));
    assert_eq!(fs::read_to_string(&file).unwrap(), "Shared\n\nMove\nthe cards");
    assert_eq!(instructions(&folder), Value::Null);

    // The sessions that run read the file again, so it must not keep what the user turned off.
    run.request(2, "session/close", json!({ "sessionId": opened["sessionId"] })).await;
    run.settings.set(Settings { extensions_off: vec![NAME.to_owned()], ..Settings::default() }).unwrap();
    run.request(3, "session/new", json!({ "cwd": folder.0 })).await;
    assert_eq!(settings()["instructions"], Value::Null);
    assert_eq!(fs::read_to_string(&file).unwrap(), "");
    run.agent.stop().await;
}

#[tokio::test]
async fn an_acp_agent_gets_the_instructions_when_its_process_opens_a_session() {
    let hosts = Hosts::new("instructions", Protocol::AcpV2, "fake-codex.mjs");
    let folder = Folder::new("instructions");
    let start = async |number| {
        let name = format!("instructions-{number}");
        let run = Run::start_agent(&name, extended(hosts.agent())).await;
        run.settings.set(Settings { instructions: "Shared".into(), ..run.settings.get() }).unwrap();
        run
    };
    let first = start(1).await;
    let cwd = json!({ "cwd": folder.0 });
    let opened = first.request(1, "session/new", cwd.clone()).await;
    let text = json!([{ "type": "text", "text": "Shared\n\nMove\nthe cards" }]);
    let expected = json!({ "mode": "append", "content": text });
    assert_eq!(instructions(&folder), expected);

    // Codex refuses other instructions during a turn, so a process that works keeps the ones it has.
    let again = json!({ "sessionId": opened["sessionId"], "cwd": folder.0 });
    first.request(2, "session/resume", again.clone()).await;
    assert_eq!(instructions(&folder), Value::Null);
    first.agent.leave().await;
    let second = start(2).await;
    second.request(1, "session/resume", again).await;
    assert_eq!(instructions(&folder), Value::Null);

    // The fake agent does not know this session, but it gets the request.
    let asleep = json!({ "sessionId": "asleep", "cwd": folder.0 });
    second.send(2, "session/resume", asleep);
    second.answer_to(2).await;
    assert_eq!(instructions(&folder), expected);

    turn(&second, false);
    second.settings.set(Settings { instructions: String::new(), ..second.settings.get() }).unwrap();
    second.request(3, "session/new", cwd).await;
    assert_eq!(instructions(&folder), Value::Null);
    second.agent.stop().await;
}

#[tokio::test]
async fn an_agent_without_the_ability_gets_no_instructions() {
    let folder = Folder::new("no-instructions");
    let agent = extended(fake_agent(Protocol::AcpV1, "fake-opencode.mjs"));
    let run = Run::start_agent("no-instructions", agent).await;
    run.request(1, "session/new", json!({ "cwd": folder.0 })).await;
    assert_eq!(instructions(&folder), Value::Null);
    run.agent.stop().await;
}

/// The bridge itself is JavaScript.
#[test]
fn the_bridge_hands_the_instructions_to_pi() {
    run_script("/tests/bridge.test.mjs");
    run_script("/tests/records.test.mjs");
}

#[test]
fn the_bridge_asks_the_providers_for_their_limits() {
    run_script("/tests/limits.test.mjs");
}

#[test]
fn the_bridge_tells_what_the_model_of_pi_gets() {
    run_script("/tests/context.test.mjs");
}

fn run_script(path: &str) {
    let script = format!("{}{path}", env!("CARGO_MANIFEST_DIR"));
    let output = Command::new("node").arg(script).output().unwrap();
    assert!(output.status.success(), "{output:?}");
}

/// The providers of the pools in the last update of the limits.
fn told_providers(machine: &Machine) -> Vec<Value> {
    let records = records(&machine.journal);
    let last = records.iter().rev().find(|record| record["message"]["method"] == "quota/status_update");
    let pools = last.and_then(|record| record["message"]["params"]["pools"].as_array().cloned()).unwrap_or_default();
    pools.iter().map(|pool| pool["_meta"]["app.circus/provider"]["id"].clone()).collect()
}

#[tokio::test]
async fn the_limits_of_all_providers_come_together_until_the_user_turns_them_off() {
    let machine = Machine::start("extensions-limits").await;
    let send = async |message: Value| {
        ask(machine.address, "POST", "/agents/fake/messages", &message.to_string()).await;
    };
    let answer = |id: u64| {
        let records = records(&machine.journal);
        records
            .into_iter()
            .map(|record| record["message"].clone())
            .find(|message| message["id"] == id && message["method"].is_null())
    };
    let questions = || {
        let is_question = |record: &&Value| {
            record["native"]["message"].as_str().is_some_and(|text| text.starts_with("/circus-limits "))
        };
        records(&machine.journal).iter().filter(is_question).count()
    };
    until("the limits of the first model are there", || told_providers(&machine) == ["small"]).await;

    // The second session uses another provider, and the limits of the first one stay.
    send(json!({ "jsonrpc": "2.0", "id": 2, "method": "session/new", "params": { "cwd": machine.home.0 } })).await;
    until("the second session opens", || answer(2).is_some()).await;
    let session = answer(2).unwrap()["result"]["sessionId"].clone();
    let option = json!({ "sessionId": session, "configId": "model", "type": "id", "value": "fake/large" });
    send(json!({ "jsonrpc": "2.0", "id": 3, "method": "session/set_config_option", "params": option })).await;
    until("the limits of both are there", || told_providers(&machine) == ["large", "small"]).await;

    let before = questions();
    send(json!({ "jsonrpc": "2.0", "id": 4, "method": "quota/status", "params": {} })).await;
    until("the host answers", || answer(4).is_some()).await;
    let pools = answer(4).unwrap()["result"]["pools"].clone();
    assert_eq!((pools[0]["poolId"].as_str(), pools[1]["poolId"].as_str()), (Some("large/plan"), Some("small/plan")));
    // One session for each provider.
    assert_eq!(questions(), before + 2);

    machine.settings.set(Settings { provider_limits: false, ..machine.settings.get() }).unwrap();
    until("the limits go away", || told_providers(&machine).is_empty()).await;
    until("each Pi knows it", || questions() == before + 4).await;
    send(json!({ "jsonrpc": "2.0", "id": 5, "method": "quota/status", "params": {} })).await;
    until("the host answers", || answer(5).is_some()).await;
    assert_eq!((answer(5).unwrap()["result"].clone(), questions()), (json!({ "pools": [] }), before + 4));
    machine.stop().await;
}

/// Pi would give the command to the model as text.
#[tokio::test]
async fn pi_without_the_bridge_gets_no_command() {
    let mut agent = extended_pi();
    agent.command.retain(|part| part != "--extension");
    let run = Run::start_agent("extensions-no-bridge", agent).await;
    let session = open_session(&run, 1).await;
    turn(&run, false);
    let params = json!({ "sessionId": session, "name": NAME, "type": "move", "data": 1 });
    run.send(2, "_app.circus/session/send", params);
    let answer = run.answer_to(2).await;
    assert!(answer["error"].is_object(), "{answer}");
    let sent = run.records().iter().any(|record| record["native"]["type"] == "prompt");
    assert!(!sent);
}

/// `UklGRg==` is `RIFF`, the start of each WAV file.
#[tokio::test]
async fn a_recording_reaches_pi_as_a_file_when_an_extension_takes_it() {
    let run = Run::start_agent("extensions-voice", extended_pi()).await;
    let session = open_session(&run, 1).await;
    let blocks = json!([
        { "type": "text", "text": "just" },
        { "type": "audio", "mimeType": "audio/wav", "data": "UklGRg==" },
    ]);
    let prompt = json!({ "sessionId": session, "prompt": blocks });
    run.send(2, "session/prompt", prompt.clone());
    let refused = run.answer_to(2).await;
    assert!(refused["error"]["message"].as_str().unwrap().contains("does not take voice messages"), "{refused}");

    let option = json!({ "sessionId": session, "configId": "model", "type": "id", "value": "fake/large" });
    run.send(3, "session/set_config_option", option);
    run.wait_for(|record| record["message"]["params"]["update"]["_meta"]["app.circus/audio"] == true).await;

    run.send(4, "session/prompt", prompt);
    let shown = run.wait_for(|record| record["message"]["params"]["update"]["sessionUpdate"] == "user_message").await;
    let content = &shown["message"]["params"]["update"]["content"];
    assert_eq!(content[0]["text"], "just");
    assert_eq!(content[1]["mimeType"], "audio/wav");
    let path = content[1]["uri"].as_str().unwrap().strip_prefix("file://").unwrap();
    assert_eq!(fs::read(path).unwrap(), b"RIFF");
    fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn the_usage_tells_that_a_subscription_pays_the_new_model() {
    let run = Run::start_agent("extensions-subscription", extended_pi()).await;
    let session = open_session(&run, 1).await;
    let option = json!({ "sessionId": session, "configId": "model", "type": "id", "value": "fake/large" });
    run.send(2, "session/set_config_option", option);
    let told = |record: &Value| record["message"]["params"]["update"]["_meta"]["app.circus/subscription"] == true;
    let record = run.wait_for(told).await;
    let update = &record["message"]["params"]["update"];
    assert_eq!(update["sessionUpdate"], "usage_update");
    assert!(update["cost"]["amount"].is_number(), "{update}");
}

#[tokio::test]
async fn window_gets_what_fills_the_context_and_the_journal_does_not() {
    let run = Run::start_agent("extensions-context", extended_pi()).await;
    let opened = run.request(1, "session/new", json!({ "cwd": run.folder })).await;
    let session = opened["sessionId"].as_str().unwrap();
    let report = run.agent.context(session).await.unwrap().unwrap();
    assert_eq!(report["parts"][1]["items"][0]["text"], "Go");

    let asked = |record: &Value| {
        record["native"]["message"].as_str().and_then(|text| text.strip_prefix("/circus-context ")).map(str::to_owned)
    };
    let records = run.records();
    let order: Value = serde_json::from_str(&records.iter().find_map(asked).unwrap()).unwrap();
    assert!(!Path::new(order["path"].as_str().unwrap()).exists(), "the file of the report stays");
    assert!(!records.iter().any(|record| record.to_string().contains("\"parts\"")), "the journal has the report");

    assert!(run.agent.context("unknown").await.is_err());
    run.agent.stop().await;
}

#[tokio::test]
async fn history_gets_the_system_prompt_of_a_turn_and_a_failure_stops_no_turn() {
    let name = "extensions-prompt";
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    let store = Arc::new(Store::open(&folder.join("history.sqlite")).unwrap());
    let run = Run::start_with_history(name, extended_pi(), store.clone()).await;
    let opened = run.request(1, "session/new", json!({ "cwd": run.folder })).await;
    let session = opened["sessionId"].as_str().unwrap().to_owned();
    let kept = || store.prompt_versions(Conversation { agent: "fake", session: &session }).unwrap();
    // The answer to this prompt asks for no permission, so the turn ends.
    let ask = async |id: u64| {
        let prompt = json!({ "sessionId": session, "prompt": [{ "type": "text", "text": "flood 1" }] });
        run.request(id, "session/prompt", prompt).await;
    };
    assert_eq!(kept(), [], "an opened session had no request yet");

    ask(2).await;
    until("the first version", || kept().len() == 1).await;
    fs::write(run.folder.join("rules.txt"), "").unwrap();
    ask(3).await;
    until("the note about the failure", || {
        run.records().iter().any(|record| record.to_string().contains("is not in the history"))
    })
    .await;
    fs::write(run.folder.join("rules.txt"), "Be short").unwrap();
    ask(4).await;
    until("the second version", || kept().len() == 2).await;
    assert_eq!(kept()[1].prompt.parts[0].text, "Be short");
    run.agent.stop().await;
}

#[tokio::test]
async fn agent_that_tells_only_the_total_has_no_parts() {
    // This Pi runs without the bridge, as one from before it.
    let run = Run::start("extensions-no-context", Protocol::PiRpc, "fake-pi.mjs").await;
    let opened = run.request(1, "session/new", json!({ "cwd": run.folder })).await;
    assert_eq!(run.agent.context(opened["sessionId"].as_str().unwrap()).await.unwrap(), None);
    run.agent.stop().await;
}

#[tokio::test]
async fn an_old_window_does_not_bring_back_the_trust_that_the_user_took_away() {
    let machine = Machine::start("extensions-old-window").await;
    let folder = PathBuf::from("/shop/.circus/extensions/notes");
    machine.settings.trust_extension(folder.clone(), Some(true)).unwrap();
    let old = serde_json::to_string(&machine.settings.get()).unwrap();
    machine.settings.trust_extension(folder, None).unwrap();
    let answer = exchange(machine.address, "PUT", "/settings", "", &old).await;
    assert!(answer.starts_with("HTTP/1.1 204"), "{answer}");
    assert!(machine.settings.get().extensions_trusted.is_empty());
}
