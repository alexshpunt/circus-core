//! The instructions of the user for all projects and for each project: who changes them, and which agent gets them when.

mod common;

use std::{
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};

use agent_host::{
    agents::{AgentSpec, Protocol},
    clowns::{CLOWNS, Clowns},
    connection::Connection,
    extensions::{
        Extensions, Switches,
        commands::{Commands, Reach},
    },
    history::Store,
    instructions::{GLOBAL, INSTRUCTIONS, Instructed, Instructions, PROJECT},
    journal::Journal,
    later::Hooks,
    list::{Chat, List},
    memory::{MEMORY, Memory},
    registered::{Registered, Registration},
    routines::ROUTINES,
    schema::Schema,
    server::{self, Host, recall::Recaller},
    summaries::{Settings, SettingsFile},
    tasks::{Linear, TASKS, Tasks},
    work::Work,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use common::{
    Run, exchange, fake_agent,
    hosts::{Folder, Hosts, until},
    records,
};

/// These projects, each with a folder of its name:
/// ```text
/// shop
///   web (in the folder of shop)
/// garden
/// diary (private)
/// ```
struct Circus {
    folder: Folder,
    journal: Arc<Journal>,
    settings: Arc<SettingsFile>,
    store: Arc<Store>,
    list: Arc<List>,
    work: Arc<Work>,
    clowns: Arc<Clowns>,
    instructions: Arc<Instructions>,
}

impl Circus {
    fn new(name: &str) -> Self {
        Self::with_settings(name, Settings::default())
    }

    /// With the four projects.
    fn with_settings(name: &str, before: Settings) -> Self {
        let circus = Self::without_projects(name, before);
        for (project, parent, path) in [
            ("shop", None, "shop"),
            ("web", Some("shop"), "shop/web"),
            ("garden", None, "garden"),
            ("diary", None, "diary"),
        ] {
            let path = circus.folder.0.join(path);
            fs::create_dir_all(&path).unwrap();
            let fields = json!({ "name": project, "folder": path, "private": project == "diary" });
            circus
                .change(&json!({ "op": "add", "id": project, "kind": "project", "parent": parent, "fields": fields }));
        }
        circus
    }

    fn without_projects(name: &str, before: Settings) -> Self {
        let folder = Folder::new(name);
        let file = |name: &str| folder.0.join(name);
        let journal = Arc::new(Journal::create(&file("journal")).unwrap());
        let settings = Arc::new(SettingsFile::open(&file("settings.json")).unwrap());
        settings.set(before).unwrap();
        let store = Arc::new(Store::open(&file("history.sqlite")).unwrap());
        let list = Arc::new(List::new(file("list.sqlite")));
        let topics = &[CLOWNS, INSTRUCTIONS, MEMORY, ROUTINES, TASKS];
        let work = Arc::new(Work::new(file("work.sqlite"), topics, journal.clone()));
        let clowns = Arc::new(Clowns::new(work.clone(), file("clowns")));
        let instructions =
            Instructions::new(work.clone(), settings.clone(), list.clone(), store.clone(), None, clowns.clone());
        Self { folder, journal, settings, store, list, work, clowns, instructions: Arc::new(instructions) }
    }

    fn change(&self, change: &Value) {
        let operation = json!({ "id": uuid::Uuid::now_v7().to_string(), "name": "test", "changes": [change] });
        let answer = self.list.change(serde_json::from_value(operation).unwrap()).unwrap();
        assert_eq!(answer.result["results"][0].get("skipped"), None);
    }

    /// The chat of the agent stands in this project.
    fn add_chat(&self, session: &str, project: &str) {
        self.add_chat_on("", session, project);
    }

    fn add_chat_on(&self, machine: &str, session: &str, project: &str) {
        let identity = json!([machine, "fake", session]).to_string();
        self.change(&json!({
            "op": "add", "id": session, "kind": "chat", "parent": project, "identity": identity, "fields": { "name": "Chat" },
        }));
    }

    /// The user writes this text.
    fn tell(&self, place: &str, text: &str) -> i64 {
        let from = self.instructions.text(place).unwrap().version;
        self.instructions.change(None, place, from, text).unwrap().version
    }

    fn text(&self, place: &str) -> String {
        self.instructions.text(place).unwrap().text
    }

    /// What the agent of this chat would get now.
    fn parts_of(&self, chat: &Chat) -> Vec<String> {
        let parts = self.instructions.for_chat(Some(chat), None).unwrap();
        parts.into_iter().map(|part| part.text.text).collect()
    }

    async fn run(&self, name: &str, agent: AgentSpec) -> Run {
        let folder = self.folder.0.join(name);
        let journal = Arc::new(Journal::create(&folder).unwrap());
        let agent = agent.with_instructions(self.instructions.clone());
        let (schema, settings) = (Arc::new(Schema::pinned()), self.settings.clone());
        let agent =
            Connection::start(agent, journal.clone(), schema, self.store.clone(), settings.clone()).await.unwrap();
        Run { agent, folder, settings, journal }
    }

    async fn serve(&self, hosts: &Hosts) -> Served {
        let served = self.serve_outside(hosts).await;
        self.add_chat(&served.session, "web");
        served
    }

    /// The list does not have the chat of the agent.
    async fn serve_outside(&self, hosts: &Hosts) -> Served {
        let file = |name: &str| self.folder.0.join(name);
        let reach = Reach { core: file("circus"), host: file("host.sock") };
        let commands = Commands::open_in(file("extensions"), &self.folder.0, self.settings.clone(), reach).unwrap();
        let hooks = Arc::new(Hooks::open("circus", &file("host.sock"), &self.folder.0).unwrap());
        let memory = Memory::new(self.work.clone());
        let recaller = Arc::new(Recaller::new(Arc::new(commands), memory.clone(), hooks));
        let agent = hosts.agent().with_instructions(self.instructions.clone());
        let tasks = Arc::new(Tasks::new(
            self.work.clone(),
            self.list.clone(),
            self.store.clone(),
            agent.keepers.clone(),
            self.clowns.clone(),
            Linear::new(file("no-linear")),
        ));
        let schema = Arc::new(Schema::pinned());
        let (journal, store, settings) = (self.journal.clone(), self.store.clone(), self.settings.clone());
        let host = Arc::new(Host::new(vec![agent], Extensions::default(), journal, schema, store, settings));
        let (list, clowns) = (self.list.clone(), self.clowns.clone());
        let router = server::router(host.clone())
            .merge(server::instructions::router(
                host.clone(),
                list.clone(),
                clowns.clone(),
                self.instructions.clone(),
                memory.clone(),
                tasks.clone(),
            ))
            .merge(server::tasks::router(tasks))
            .merge(server::memory::router(
                server::history::Shared { host, list, clowns },
                memory,
                recaller,
                &self.folder.0,
            ));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, server::service(router)).await });
        let mut served = Served { address, session: String::new(), terminal: String::new() };
        let wanted = json!({ "folder": self.folder.0, "agent": "fake" });
        let chat = served.post("/helpers", wanted).await.unwrap();
        served.session = chat["session"].as_str().unwrap().to_owned();
        served.terminal = chat["terminal"].as_str().unwrap().to_owned();
        served
    }
}

/// A host with an agent in the project `web`.
struct Served {
    address: SocketAddr,
    session: String,
    terminal: String,
}

impl Served {
    async fn send(&self, method: &str, path: &str, body: Value) -> Result<Value, u16> {
        let answer = exchange(self.address, method, path, "", &body.to_string()).await;
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        if status < 300 { Ok(serde_json::from_str(body).unwrap_or_default()) } else { Err(status) }
    }

    async fn post(&self, path: &str, body: Value) -> Result<Value, u16> {
        self.send("POST", path, body).await
    }

    /// The same as the agent.
    async fn ask(&self, path: &str, mut body: Value) -> Result<Value, u16> {
        body["terminal"] = json!(self.terminal);
        self.post(path, body).await
    }
}

fn fake_codex() -> AgentSpec {
    fake_agent(Protocol::AcpV2, "fake-codex.mjs")
}

/// What an agent got of these words, in their order.
fn told(text: &str, words: &[&str]) -> Vec<String> {
    let mut found: Vec<_> = words.iter().filter_map(|word| Some((text.find(word)?, (*word).to_owned()))).collect();
    found.sort();
    found.into_iter().map(|(_, word)| word).collect()
}

const WORDS: [&str; 5] = ["For everybody", "Shop rules", "Web rules", "Garden rules", "Diary rules"];

/// A session of the fake Codex, which writes what it gets into its folder.
struct Codex<'run> {
    run: &'run Run,
    folder: PathBuf,
    session: String,
    /// The IDs of its messages begin after this one.
    requests: u64,
    said: u64,
}

impl<'run> Codex<'run> {
    async fn open(run: &'run Run, id: u64, folder: &Path, project: Option<&str>) -> Self {
        let _ = fs::remove_file(folder.join("prompts"));
        // It ends each work at once then.
        fs::write(folder.join("go-on"), "").unwrap();
        let params = json!({ "cwd": folder, "mcpServers": [], "_meta": { PROJECT: project } });
        let session = run.request(id, "session/new", params).await["sessionId"].as_str().unwrap().to_owned();
        Self { run, folder: folder.to_owned(), session, requests: 100, said: 0 }
    }

    /// The instructions with which it began.
    fn began(&self) -> Vec<String> {
        told(&fs::read_to_string(self.folder.join("instructions")).unwrap(), &WORDS)
    }

    /// The whole message that the agent gets for one of the user.
    async fn say(&mut self) -> String {
        self.said += 1;
        let prompts = || -> Vec<String> {
            let text = fs::read_to_string(self.folder.join("prompts")).unwrap_or_default();
            text.lines().map(str::to_owned).collect()
        };
        let prompt = json!([{ "type": "text", "text": "alone" }]);
        let params = json!({ "sessionId": self.session, "prompt": prompt });
        self.run.request(self.requests + self.said, "session/prompt", params).await;
        until("the prompt", || prompts().len() as u64 == self.said).await;
        prompts().pop().unwrap()
    }

    async fn hear(&mut self) -> Vec<String> {
        told(&self.say().await, &WORDS)
    }
}

#[tokio::test]
async fn an_agent_begins_with_the_instructions_of_all_projects_around_it_and_hears_each_change_once() {
    let circus = Circus::new("told");
    circus.tell(GLOBAL, "For everybody");
    circus.tell("shop", "Shop rules");
    circus.tell("web", "Web rules");
    circus.tell("garden", "Garden rules");
    let run = circus.run("told-run", fake_codex()).await;
    // The window names the project, and the folder is another one.
    let mut codex = Codex::open(&run, 1, &circus.folder.0.join("garden"), Some("web")).await;
    assert_eq!(codex.began(), ["For everybody", "Shop rules", "Web rules"]);
    circus.add_chat(&codex.session, "web");
    assert_eq!(codex.hear().await, [""; 0]);
    // A fork has those of its source, wherever its folder is.
    let fork = circus.folder.0.join("fork");
    fs::create_dir_all(&fork).unwrap();
    fs::write(fork.join("go-on"), "").unwrap();
    let params = json!({ "sessionId": codex.session, "cwd": fork, "mcpServers": [] });
    let session = run.request(2, "session/fork", params).await["sessionId"].as_str().unwrap().to_owned();
    let mut fork = Codex { run: &run, folder: fork, session, requests: 200, said: 0 };
    assert_eq!(fork.began(), codex.began());
    // The list does not have it yet, and it still belongs to the project of its source.
    let first = fork.say().await;
    assert!(!first.contains("do not count any more"), "{first}");

    circus.tell("shop", "New. Shop rules");
    assert_eq!(codex.hear().await, ["Shop rules"]);
    assert_eq!(codex.hear().await, [""; 0]);

    // In the other project those of the first one do not count, and the agent hears that.
    circus.change(&json!({ "op": "move", "id": codex.session, "parent": "garden" }));
    let moved = codex.say().await;
    assert_eq!(told(&moved, &WORDS), ["Garden rules"]);
    assert_eq!(told(&moved, &["“shop”", "“web”", "“garden”"]).len(), 3, "{moved}");
    circus.tell("garden", "");
    assert!(codex.say().await.contains("“garden”"));
    assert!(!codex.say().await.contains("“garden”"));
    run.agent.stop().await;
}

/// ACP has no field for instructions.
#[tokio::test]
async fn an_agent_of_the_user_gets_all_instructions_once_with_its_first_message() {
    let circus = Circus::new("registered-told");
    circus.tell(GLOBAL, "For everybody");
    circus.tell("shop", "Shop rules");
    let board = json!({ "name": "board", "instructions": ["Show a board."] });
    let extensions = Extensions::from(vec![serde_json::from_value(board).unwrap()]);
    let switches = Switches::new(extensions, circus.settings.clone());
    let shop = circus.folder.0.join("shop");
    let instructions = Instructions::new(
        circus.work.clone(),
        circus.settings.clone(),
        circus.list.clone(),
        circus.store.clone(),
        None,
        circus.clowns.clone(),
    );
    let told_all = Arc::new(instructions.with_extensions(switches));
    let circus = Circus { instructions: told_all, ..circus };
    let registered = Registered {
        id: "fake".to_owned(),
        registration: Registration { command: fake_codex().command, ..Registration::default() },
        extension: None,
        login: PathBuf::default(),
    };
    let agent = AgentSpec { registered: Some(registered), ..fake_codex() };
    let run = circus.run("registered-told-run", agent).await;
    let mut codex = Codex::open(&run, 1, &shop, Some("shop")).await;
    assert_eq!(codex.began(), [""; 0]);
    let words = ["Show a board.", "For everybody", "Shop rules"];
    assert_eq!(told(&codex.say().await, &words), words);
    assert_eq!(told(&codex.say().await, &words), [""; 0]);
    run.agent.stop().await;
}

#[tokio::test]
async fn without_instructions_an_agent_gets_nothing_more() {
    let circus = Circus::new("nothing-told");
    circus.tell("garden", "Garden rules");
    let run = circus.run("nothing-told-run", fake_codex()).await;
    let mut codex = Codex::open(&run, 1, &circus.folder.0.join("shop"), None).await;
    assert_eq!(fs::read_to_string(codex.folder.join("instructions")).unwrap(), "null");
    let prompt: Value = serde_json::from_str(&codex.say().await).unwrap();
    assert_eq!(prompt.as_array().map(Vec::len), Some(1), "{prompt}");
    run.agent.stop().await;
}

#[tokio::test]
async fn a_chat_in_no_project_has_the_instructions_of_the_project_around_its_folder() {
    let circus = Circus::new("by-folder");
    circus.tell("shop", "Shop rules");
    circus.tell("web", "Web rules");
    circus.tell("diary", "Diary rules");
    // A closed project works as before.
    circus.change(&json!({ "op": "set", "id": "web", "fields": { "closed": true } }));
    let run = circus.run("by-folder-run", fake_codex()).await;
    let inside = circus.folder.0.join("shop/web/src");
    fs::create_dir_all(&inside).unwrap();
    assert_eq!(Codex::open(&run, 1, &inside, None).await.began(), ["Shop rules", "Web rules"]);
    let beside = circus.folder.0.join("shop-2");
    fs::create_dir_all(&beside).unwrap();
    assert_eq!(Codex::open(&run, 2, &beside, None).await.began(), [""; 0]);
    // Nobody outside of a private project learns what is in it.
    assert_eq!(Codex::open(&run, 3, &circus.folder.0.join("diary"), None).await.began(), [""; 0]);
    run.agent.stop().await;
}

/// The user has the projects on one computer, and the chat works on another machine.
#[tokio::test]
async fn a_chat_on_another_machine_has_the_instructions_of_its_project_and_hears_each_change() {
    let (home, far) = (Circus::new("far-home"), Circus::without_projects("far", Settings::default()));
    let bring = |opening: &[&str]| {
        let opening: Vec<_> = opening.iter().map(|id| (*id).to_owned()).collect();
        far.instructions.bring(&home.instructions.share("build", &opening).unwrap()).unwrap();
    };
    home.tell("shop", "Shop rules");
    home.tell("web", "Web rules");
    home.tell("garden", "Garden rules");
    home.tell("diary", "Diary rules");
    let folder = far.folder.0.clone();
    let run = far.run("run", fake_codex()).await;
    bring(&["web"]);
    // Another window does not know of the chat that begins.
    bring(&[]);
    let mut chat = Codex::open(&run, 1, &folder, Some("web")).await;
    assert_eq!(chat.began(), ["Shop rules", "Web rules"]);

    // The list has the chat now, so nobody names the project any more.
    home.add_chat_on("build", &chat.session, "web");
    bring(&[]);
    assert_eq!(chat.hear().await, [""; 0]);
    home.tell("web", "Web rules, and tabs");
    bring(&[]);
    let heard = chat.say().await;
    assert!(heard.contains("Web rules, and tabs") && !heard.contains("Shop rules"), "{heard}");
    assert!(heard.contains("for the project “web”"), "{heard}");

    // A fork begins in the project of its source.
    let params = json!({ "sessionId": chat.session, "cwd": folder, "mcpServers": [] });
    let fork = run.request(50, "session/fork", params).await["sessionId"].as_str().unwrap().to_owned();
    let of_fork = Chat { agent: "fake".to_owned(), session: fork };
    assert_eq!(far.parts_of(&of_fork), ["Shop rules", "Web rules, and tabs"]);

    home.change(&json!({ "op": "move", "id": chat.session, "parent": "garden" }));
    bring(&[]);
    let heard = chat.say().await;
    assert!(heard.contains("Garden rules") && heard.contains("They do not count any more"), "{heard}");

    // In no project, also not in the one where it began.
    home.change(&json!({ "op": "move", "id": chat.session, "parent": null }));
    bring(&[]);
    chat.say().await;
    let chat = Chat { agent: "fake".to_owned(), session: chat.session };
    assert_eq!(far.parts_of(&chat), [""; 0]);
}

#[test]
fn a_machine_gets_only_the_projects_of_its_chats() {
    let (home, far) = (Circus::new("share-home"), Circus::without_projects("share-far", Settings::default()));
    for (project, text) in [("shop", "Shop rules"), ("garden", "Garden rules"), ("diary", "Diary rules")] {
        home.tell(project, text);
    }
    home.add_chat("here", "diary");
    home.add_chat_on("build", "there", "web");
    home.add_chat_on("other", "elsewhere", "garden");
    let share = home.instructions.share("build", &[]).unwrap();
    assert_eq!(share.projects.keys().collect::<Vec<_>>(), ["shop", "web"]);
    assert_eq!(share.chats.iter().map(|placed| &*placed.chat.session).collect::<Vec<_>>(), ["there"]);
    assert_eq!(share, home.instructions.share("build", &[]).unwrap());

    // Another computer of the user has a chat there too, and brings its own.
    let second = Circus::new("share-second");
    second.tell("garden", "Garden rules");
    second.add_chat_on("build", "of-second", "garden");
    far.instructions.bring(&share).unwrap();
    far.instructions.bring(&second.instructions.share("build", &[]).unwrap()).unwrap();
    let parts = |session: &str| far.parts_of(&Chat { agent: "fake".to_owned(), session: session.to_owned() });
    assert_eq!((parts("there"), parts("of-second")), (vec!["Shop rules".to_owned()], vec!["Garden rules".to_owned()]));
    assert_eq!(parts("unknown"), [""; 0]);
}

#[tokio::test]
async fn an_agent_reads_the_instructions_from_another_computer_and_cannot_change_them() {
    let (home, far) = (Circus::new("read-home"), Circus::without_projects("read-far", Settings::default()));
    let hosts = Hosts::new("read-far", Protocol::PiRpc, "fake-pi.mjs");
    let agent = far.serve_outside(&hosts).await;
    home.tell("web", "Web rules");
    home.add_chat_on("build", &agent.session, "web");
    let share = json!(home.instructions.share("build", &[]).unwrap());
    agent.send("PUT", "/instructions/brought", share).await.unwrap();

    let shown = agent.ask("/instructions/show", json!({})).await.unwrap()["instructions"].clone();
    let told = |at: usize| (shown[at]["project"].clone(), shown[at]["text"].clone(), shown[at]["is_brought"].clone());
    assert_eq!(told(0), (Value::Null, json!(""), json!(false)));
    assert_eq!(told(1), (json!("web"), json!("Web rules"), json!(true)));
    let change = json!({ "version": shown[1]["version"], "text": "Mine" });
    let refusal = agent.ask("/instructions/change", change).await;
    assert!(refusal.is_err(), "{refusal:?}");
    assert_eq!(home.text("web"), "Web rules");

    let shared = agent.post("/instructions/share", json!({ "machine": "other", "projects": [] })).await.unwrap();
    assert_eq!((&shared["projects"], &shared["chats"]), (&json!({}), &json!([])));
    assert!(agent.post("/instructions/share", json!({ "machine": "" })).await.is_err());
    agent.post("/agents/fake/stop", Value::Null).await.unwrap();
}

#[tokio::test]
async fn an_agent_with_the_global_text_in_a_file_gets_only_those_of_its_projects_with_a_message() {
    let circus = Circus::new("told-open-code");
    circus.tell(GLOBAL, "For everybody");
    circus.tell("shop", "Shop rules");
    let folder = circus.folder.0.join("shop");
    let agent = AgentSpec { id: "opencode".to_owned(), ..fake_agent(Protocol::AcpV1, "fake-opencode.mjs") };
    let agent = agent.extended_by(Extensions::default(), Path::new("bridge.js")).instructed_in(&folder);
    let run = circus.run("told-open-code-run", agent).await;
    let session = run.request(1, "session/new", json!({ "cwd": folder })).await["sessionId"].clone();
    for (id, expected) in [(2, vec!["Shop rules"]), (3, vec![])] {
        let prompt = json!([{ "type": "text", "text": "finish" }]);
        run.request(id, "session/prompt", json!({ "sessionId": session, "prompt": prompt })).await;
        let prompts = || -> Vec<String> {
            let natives = run.records().into_iter().map(|mut record| record["native"].take());
            natives.filter(|native| native["method"] == "session/prompt").map(|native| native.to_string()).collect()
        };
        until("the prompt", || prompts().len() as u64 == id - 1).await;
        assert_eq!(told(&prompts().pop().unwrap(), &WORDS), expected);
        // OpenCode reads the file before each turn.
        let file = fs::read_to_string(folder.join("opencode-instructions.md")).unwrap();
        assert_eq!(file.contains("New. For everybody"), id == 3, "{file}");
        if id == 2 {
            circus.tell(GLOBAL, "New. For everybody");
        }
    }
    run.agent.stop().await;
}

#[tokio::test]
async fn pi_has_the_present_instructions_in_each_turn() {
    let circus = Circus::new("told-pi");
    circus.tell("shop", "Shop rules");
    circus.tell("garden", "Garden rules");
    let agent = fake_agent(Protocol::PiRpc, "fake-pi.mjs");
    let agent = agent.extended_by(Extensions::default(), Path::new("bridge.js"));
    let run = circus.run("told-pi-run", agent).await;
    let opening = json!({ "cwd": circus.folder.0, "_meta": { PROJECT: "shop" } });
    let session = run.request(1, "session/new", opening).await["sessionId"].as_str().unwrap().to_owned();
    // The last switch of the projects that Pi has.
    let now = || -> Option<Value> {
        let messages = run.records().into_iter().map(|mut record| record["native"]["message"].take());
        let mut switches = messages.rev().filter_map(|message| {
            serde_json::from_str::<Value>(message.as_str()?.strip_prefix("/circus-switch ")?).ok()
        });
        switches.find(|switch| switch["name"] == "project_instructions")
    };
    let has = |words: &str| now().is_some_and(|switch| switch["instructions"].to_string().contains(words));
    until("the first ones", || has("Shop rules")).await;
    circus.tell("shop", "New rules");
    until("the change", || has("New rules")).await;

    circus.add_chat(&session, "garden");
    let prompt = json!([{ "type": "text", "text": "say<<Yes.>>" }]);
    run.request(2, "session/prompt", json!({ "sessionId": session, "prompt": prompt })).await;
    until("those of the other project", || has("Garden rules") && !has("New rules")).await;
    circus.tell("garden", "");
    until("the end", || now().is_some_and(|switch| switch["on"] == false)).await;
    run.agent.stop().await;
}

/// Its agent has the text already, so the first message after the update must not bring it again.
#[test]
fn a_chat_from_before_hears_only_what_is_new() {
    let circus =
        Circus::with_settings("former", Settings { instructions: "For everybody".into(), ..Settings::default() });
    let message = json!({ "method": "session/prompt", "params": {
        "sessionId": "old", "prompt": [{ "type": "text", "text": "Go" }],
    } });
    let hear = || {
        let mut message = message.clone();
        circus.instructions.add_news("fake", &mut message, Instructed::Whole).unwrap();
        told(&message.to_string(), &WORDS)
    };
    assert_eq!(hear(), [""; 0]);
    circus.add_chat("old", "shop");
    circus.tell("shop", "Shop rules");
    assert_eq!(hear(), ["Shop rules"]);
}

#[tokio::test]
async fn an_agent_changes_the_instructions_of_its_project_and_the_user_takes_it_back() {
    let circus = Circus::new("changed");
    let hosts = Hosts::new("changed", Protocol::PiRpc, "fake-pi.mjs");
    let agent = circus.serve(&hosts).await;
    circus.tell("shop", "Shop rules");
    let shown = agent.ask("/instructions/show", json!({})).await.unwrap()["instructions"].clone();
    let versions = shown.as_array().unwrap().iter().map(|text| (text["place"].as_str().unwrap(), text["version"] == 0));
    // It learns from the version 0 that it can write the first text.
    assert_eq!(versions.collect::<Vec<_>>(), [("global", true), ("shop", false), ("web", true)]);
    let first = agent.ask("/instructions/change", json!({ "version": 0, "text": "Use tabs." })).await.unwrap();
    assert_eq!((&first["place"], &first["project"]), (&json!("web"), &json!("web")));
    let edit = json!({ "version": first["version"], "old": "tabs", "new": "spaces" });
    let second = agent.ask("/instructions/change", edit.clone()).await.unwrap();
    assert_eq!(circus.text("web"), "Use spaces.");
    // It read the version before.
    assert_eq!(agent.ask("/instructions/change", edit).await, Err(409));
    let missing = json!({ "version": second["version"], "old": "tabs", "new": "x" });
    assert!(agent.ask("/instructions/change", missing).await.is_err());
    assert_eq!(circus.text("web"), "Use spaces.");

    // The chat has both changes, so that a window can show them.
    let shown: Vec<_> = records(&circus.journal)
        .into_iter()
        .flat_map(|record| record["message"]["params"]["entries"].as_array().cloned().unwrap_or_default())
        .filter(|entry| entry.to_string().contains("\"instructions\""))
        .collect();
    assert_eq!(shown.len(), 2, "{shown:?}");
    assert_eq!(shown[1]["data"], json!({ "place": "web", "version": second["version"] }));

    let of_user = json!({ "user": true, "place": { "row": "web" }, "version": second["version"] });
    let undone = agent.post("/instructions/undo", of_user).await.unwrap();
    assert_eq!(undone["text"], "Use tabs.");
    let steps = agent.ask("/instructions/steps", json!({})).await.unwrap()["steps"].clone();
    let steps: Vec<_> =
        steps.as_array().unwrap().iter().map(|step| json!([step["text"], step["by"]["session"]])).collect();
    assert_eq!(
        steps,
        [json!(["Use tabs.", null]), json!(["Use spaces.", agent.session]), json!(["Use tabs.", agent.session])]
    );
    let old = agent.ask("/instructions/show", json!({ "place": "own", "version": second["version"] })).await.unwrap();
    assert_eq!(old["instructions"][0]["text"], "Use spaces.");
    agent.post("/agents/fake/stop", Value::Null).await.unwrap();
}

#[tokio::test]
async fn an_agent_changes_no_other_project_and_a_stranger_changes_nothing() {
    let circus = Circus::new("refused");
    let hosts = Hosts::new("refused", Protocol::PiRpc, "fake-pi.mjs");
    let agent = circus.serve(&hosts).await;
    let other = json!({ "version": 0, "text": "Mine", "place": { "row": "garden" } });
    assert!(agent.ask("/instructions/change", other.clone()).await.is_err());
    let global = json!({ "version": 0, "text": "Mine", "place": "global" });
    assert!(agent.post("/instructions/change", global.clone()).await.is_err(), "it names no chat and no user");
    assert_eq!((circus.text("garden"), circus.text(GLOBAL)), (String::new(), String::new()));
    agent.ask("/instructions/change", global).await.unwrap();
    assert_eq!(circus.text(GLOBAL), "Mine");

    // It reads those around it, and not the ones of its neighbor.
    circus.tell("garden", "Garden rules");
    circus.tell("shop", "Shop rules");
    let shown = agent.ask("/instructions/show", json!({})).await.unwrap();
    let places: Vec<_> = shown["instructions"].as_array().unwrap().iter().map(|text| text["place"].clone()).collect();
    assert_eq!(places, ["global", "shop", "web"]);
    agent.post("/agents/fake/stop", Value::Null).await.unwrap();
}

#[tokio::test]
async fn an_older_window_changes_the_global_text_and_does_not_take_back_the_one_of_an_agent() {
    let circus = Circus::with_settings("older", Settings { instructions: "First".into(), ..Settings::default() });
    let hosts = Hosts::new("older", Protocol::PiRpc, "fake-pi.mjs");
    let agent = circus.serve(&hosts).await;
    let put = async |text: &str| agent.send("PUT", "/settings", json!({ "instructions": text })).await.unwrap();
    put("Second").await;
    let version = circus.instructions.text(GLOBAL).unwrap();
    assert_eq!(version.text, "Second");
    let change = json!({ "version": version.version, "text": "Of the agent", "place": "global" });
    agent.ask("/instructions/change", change).await.unwrap();
    assert_eq!(circus.settings.get().instructions, "Of the agent");

    // The window has the settings from before, and the user changes another one in it.
    put("Second").await;
    assert_eq!(circus.text(GLOBAL), "Of the agent");
    put("Third").await;
    assert_eq!((circus.text(GLOBAL), circus.settings.get().instructions), ("Third".to_owned(), "Third".into()));
    let texts: Vec<_> = circus.instructions.steps(GLOBAL).unwrap().into_iter().map(|step| step.text).collect();
    assert_eq!(texts, ["Third", "Of the agent", "Second", "First"]);
    agent.post("/agents/fake/stop", Value::Null).await.unwrap();
}

#[tokio::test]
async fn a_deleted_project_loses_all_that_belongs_to_it_and_no_other_one_does() {
    let circus = Circus::new("deleted");
    let hosts = Hosts::new("deleted", Protocol::PiRpc, "fake-pi.mjs");
    let agent = circus.serve(&hosts).await;
    for project in ["web", "garden"] {
        circus.change(&json!({ "op": "move", "id": agent.session, "parent": project }));
        circus.tell(project, "Rules");
        let record = json!({
            "catalog": "notes", "about": "All notes", "name": "port", "summary": "The port is 1", "kind": "fact",
        });
        agent.ask("/memory/add", record).await.unwrap();
        for name in ["Sell", "Buy"] {
            agent.ask("/tasks/new", json!({ "wanted": { "title": name } })).await.unwrap();
        }
    }
    let tasks = agent.send("GET", "/tasks", Value::Null).await.unwrap();
    let of_web = tasks["tasks"].as_array().unwrap().iter().find(|task| task["project"] == "web").unwrap();
    agent.ask("/tasks/take", json!({ "number": of_web["number"] })).await.unwrap();
    let periods = || {
        let count = "SELECT COUNT(*) FROM task_periods";
        circus.work.read(|database| Ok(database.query_row(count, [], |row| row.get::<_, i64>(0))?)).unwrap()
    };
    assert_eq!(periods(), 1);
    let count = async |project: &str| agent.post("/projects/contents", json!({ "projects": [project] })).await.unwrap();
    let full = json!({ "tasks": 2, "records": 1, "instructions": 1 });
    assert_eq!((count("web").await, count("garden").await), (full.clone(), full.clone()));
    agent.post("/projects/delete", json!({ "projects": ["web"] })).await.unwrap();
    assert_eq!(count("web").await, json!({ "tasks": 0, "records": 0, "instructions": 0 }));
    assert_eq!(count("garden").await, full);
    assert_eq!(periods(), 0);
    assert_eq!(circus.instructions.steps("web").unwrap().len(), 0);
    assert_eq!(agent.post("/projects/delete", json!({ "projects": [GLOBAL] })).await, Err(400));
    agent.post("/agents/fake/stop", Value::Null).await.unwrap();
}
