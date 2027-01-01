//! The permanent agents of the user: what Circus keeps of them, and what they learn of themselves.

mod common;

use std::{
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};

use agent_host::{
    agents::{AgentSpec, Protocol},
    clowns::{CLOWN, CLOWNS, Clowns, FOLLOWS},
    extensions::Extensions,
    history::{Conversation, Item, Store},
    journal::Journal,
    keeper::Keepers,
    routines::{ROUTINES, Routines},
    schema::Schema,
    server::{self, Host, runs::Runner},
    summaries::SettingsFile,
    work::Work,
};
use jiff::ZonedDateTime;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use common::{
    Run, ask, empty_history, exchange, fake_agent,
    hosts::{CORE, Folder, Hosts, until},
    records, update,
};

const PICTURE: &str = "data:image/svg+xml;base64,PHN2Zy8+";

/// The host with the routes of the clowns.
struct Circus {
    folder: Folder,
    journal: Arc<Journal>,
    clowns: Arc<Clowns>,
    address: SocketAddr,
}

impl Circus {
    async fn new(name: &str, agents: Vec<AgentSpec>, keepers: Keepers) -> Self {
        let folder = Folder::new(name);
        let journal = Arc::new(Journal::create(&folder.0.join("journal")).unwrap());
        let work = Arc::new(Work::new(folder.0.join("work.sqlite"), &[CLOWNS, ROUTINES], journal.clone()));
        let clowns = Arc::new(Clowns::new(work.clone(), folder.0.join("clowns")));
        let settings = Arc::new(SettingsFile::open(&folder.0.join("settings.json")).unwrap());
        let schema = Arc::new(Schema::pinned());
        let routines = Arc::new(Routines::new(work, Arc::new(ZonedDateTime::now)));
        let host = Host::new(agents, Extensions::default(), journal.clone(), schema, empty_history(), settings);
        let host = Arc::new(host);
        let runner = Runner::new(host.clone(), clowns.clone(), routines, keepers.clone());
        let router = server::router(host).merge(server::clowns::router(clowns.clone(), keepers, runner));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, server::service(router)).await });
        Self { folder, journal, clowns, address }
    }

    /// For the tests without a running agent.
    async fn without_agents(name: &str) -> Self {
        let sockets = std::env::temp_dir().join(format!("circus-{name}-{}", std::process::id()));
        let program = Path::new(env!("CARGO_BIN_EXE_agent-host"));
        Self::new(name, Vec::new(), Keepers::new(CORE.to_owned(), program, sockets).unwrap()).await
    }

    async fn ask(&self, method: &str, path: &str, body: Value) -> Value {
        let answer = ask(self.address, method, path, &body.to_string()).await;
        serde_json::from_str(&answer).unwrap_or_else(|_| panic!("{answer}"))
    }

    async fn status(&self, method: &str, path: &str, body: Value) -> String {
        let answer = exchange(self.address, method, path, "", &body.to_string()).await;
        answer.split(' ').nth(1).unwrap().to_owned()
    }

    async fn create(&self, name: &str, task: &str) -> Value {
        self.ask("POST", "/clowns", json!({ "name": name, "task": task, "agent": "fake" })).await
    }

    async fn change(&self, clown: &Value, changes: Value) -> Value {
        self.ask("PATCH", &path(clown), json!({ "version": clown["version"], "changes": changes })).await
    }

    async fn list(&self) -> Value {
        self.ask("GET", "/clowns", Value::Null).await
    }

    /// How often the windows heard that the clowns changed.
    fn news(&self) -> usize {
        let is_news = |record: &&Value| {
            let message = &record["message"];
            message["method"] == "_circus/work_changed" && message["params"]["topic"] == "clowns"
        };
        records(&self.journal).iter().filter(is_news).count()
    }
}

fn path(clown: &Value) -> String {
    format!("/clowns/{}", clown["id"].as_str().unwrap())
}

fn home(clown: &Value) -> PathBuf {
    clown["folder"].as_str().unwrap().into()
}

fn text(path: PathBuf) -> String {
    fs::read_to_string(path).unwrap()
}

#[tokio::test]
async fn a_new_clown_has_a_home_with_its_name_and_its_task() {
    let circus = Circus::without_agents("clown-home").await;
    let ada = circus.create("  Ada ", "Look after the shop.").await;
    assert_eq!(ada["name"], "Ada");
    assert_eq!(home(&ada), circus.folder.0.join("clowns/Ada"));
    let about = text(home(&ada).join("AGENTS.md"));
    assert!(about.contains("Your name is Ada.") && about.contains("Look after the shop."), "{about}");
    assert_eq!(text(home(&ada).join("CLAUDE.md")), "@AGENTS.md\n");

    let other = circus.create("Ada", "").await;
    assert_eq!(home(&other), circus.folder.0.join("clowns/Ada-2"));
    let outside = circus.create("../..", "").await;
    assert_eq!(home(&outside), circus.folder.0.join("clowns/clown"));

    assert_eq!(circus.list().await, json!([ada, other, outside]));
    assert_eq!(circus.news(), 3);
}

#[tokio::test]
async fn windows_change_a_clown_and_none_overwrites_a_newer_change() {
    let circus = Circus::without_agents("clown-change").await;
    let ada = circus.create("Ada", "").await;
    let started = circus.change(&ada, json!({ "session": "s1", "model": "large", "level": "high" })).await;
    let old = json!({ "version": ada["version"], "changes": { "name": "Bob" } });
    assert_eq!(circus.status("PATCH", &path(&ada), old).await, "409");

    let renamed = circus.change(&started, json!({ "name": "Bob", "level": null, "archived": true })).await;
    let mut expected = ada.clone();
    for (field, value) in [("name", json!("Bob")), ("session", json!("s1")), ("model", json!("large"))] {
        expected[field] = value;
    }
    expected["archived"] = true.into();
    expected["version"] = renamed["version"].clone();
    assert_eq!(renamed, expected);
    assert_eq!(circus.list().await, json!([renamed]));

    // A newer window must learn that this host cannot store its field.
    let unknown = json!({ "version": renamed["version"], "changes": { "hobby": "chess" } });
    assert_eq!(circus.status("PATCH", &path(&ada), unknown).await, "502");
    assert_eq!(circus.list().await, json!([renamed]));
}

#[tokio::test]
async fn a_deleted_clown_leaves_its_folder() {
    let circus = Circus::without_agents("clown-delete").await;
    let ada = circus.create("Ada", "").await;
    fs::write(home(&ada).join("notes.md"), "The shop opens at nine.").unwrap();
    let delete = format!("{}?version={}", path(&ada), ada["version"]);
    assert_eq!(circus.status("DELETE", &delete, Value::Null).await, "204");
    assert_eq!(circus.list().await, json!([]));
    assert_eq!(text(home(&ada).join("notes.md")), "The shop opens at nine.");
    assert_eq!(home(&circus.create("Ada", "").await), circus.folder.0.join("clowns/Ada-2"));
}

#[tokio::test]
async fn a_built_in_clown_comes_once_and_stays_as_the_user_left_it() {
    let circus = Circus::without_agents("clown-built-in").await;
    let ada = circus.create("Ada", "").await;
    assert_eq!(ada["built_in"], Value::Null);
    let wanted = |name: &str| json!({ "name": name, "task": "Explain Circus.", "agent": "fake" });
    let built_in = |name| circus.ask("PUT", "/clowns/built-in/guide", wanted(name));

    // Two windows start at the same time.
    let (guide, same) = tokio::join!(built_in("Ringmaster"), built_in("Ringmaster"));
    assert_eq!(guide, same);
    assert_eq!(guide["built_in"], "guide");
    assert_eq!(circus.list().await, json!([ada, guide]));
    assert_eq!(fs::read_dir(circus.folder.0.join("clowns")).unwrap().count(), 2, "no home without a clown");

    let changed = circus.change(&guide, json!({ "name": "Bob", "session": "s1", "archived": true })).await;
    assert_eq!(built_in("Ringmaster").await, changed);
    let delete = format!("{}?version={}", path(&changed), changed["version"]);
    assert_eq!(circus.status("DELETE", &delete, Value::Null).await, "204");
    let kept = built_in("Ringmaster").await;
    assert_eq!((&kept["name"], &kept["archived"], &kept["session"]), (&json!("Bob"), &json!(true), &Value::Null));
    assert_eq!(kept["folder"], guide["folder"]);
}

#[tokio::test]
async fn an_acp_agent_learns_at_each_start_that_it_is_a_clown() {
    let circus = Circus::without_agents("clown-acp").await;
    let ada = circus.create("Ada", "Look after the shop.").await;
    let agent = || fake_agent(Protocol::AcpV2, "fake-codex.mjs").with_clowns(circus.clowns.clone());
    // What the fake agent got with its last session.
    let told = || -> Value { serde_json::from_str(&text(home(&ada).join("instructions"))).unwrap() };

    let first = Run::start_agent("clown-acp-1", agent()).await;
    let opening = json!({ "cwd": home(&ada), "mcpServers": [], "_meta": { CLOWN: ada["id"] } });
    let opened = first.request(1, "session/new", opening).await;
    let instructions = told()["content"][0]["text"].as_str().unwrap().to_owned();
    assert!(instructions.contains("Your name is Ada."), "{instructions}");
    assert!(instructions.contains(ada["folder"].as_str().unwrap()), "{instructions}");

    // In a project it works in the folder of the project and reaches its home too.
    let shop = circus.folder.0.join("shop");
    fs::create_dir(&shop).unwrap();
    let place = json!({ "name": "Coco", "agent": "fake", "project": "shop", "works_in": shop });
    let coco = circus.ask("POST", "/clowns", place).await;
    let opening = json!({ "cwd": shop, "mcpServers": [], "_meta": { CLOWN: coco["id"] } });
    first.request(3, "session/new", opening).await;
    let got: Value = serde_json::from_str(text(shop.join("openings")).lines().last().unwrap()).unwrap();
    assert_eq!(got["params"]["additionalDirectories"], json!([coco["folder"]]));
    let got: Value = serde_json::from_str(text(home(&ada).join("openings")).lines().last().unwrap()).unwrap();
    assert_eq!(got["params"]["additionalDirectories"], Value::Null);

    // A helper in the same folder is no clown.
    first.request(2, "session/new", json!({ "cwd": home(&ada), "mcpServers": [] })).await;
    assert_eq!(told(), Value::Null);
    first.agent.stop().await;

    // The clown writes its own file, and the next start with the text of Circus leaves it alone.
    let started = circus.change(&ada, json!({ "session": opened["sessionId"], "name": "Bob" })).await;
    fs::write(home(&ada).join("AGENTS.md"), "I am Bob.").unwrap();
    let second = Run::start_agent("clown-acp-2", agent()).await;
    let resume = json!({ "sessionId": started["session"], "cwd": home(&ada), "mcpServers": [] });
    second.send(1, "session/resume", resume);
    second.answer_to(1).await;
    let instructions = told()["content"][0]["text"].as_str().unwrap().to_owned();
    assert!(instructions.contains("Your name is Bob."), "{instructions}");
    assert_eq!(text(home(&ada).join("AGENTS.md")), "I am Bob.");
    second.agent.stop().await;
}

#[tokio::test]
async fn a_clown_hears_its_new_name_with_the_next_message() {
    let circus = Circus::without_agents("clown-news").await;
    let codex = || fake_agent(Protocol::AcpV2, "fake-codex.mjs");
    for (number, agent) in [codex(), fake_agent(Protocol::PiRpc, "fake-pi.mjs")].into_iter().enumerate() {
        let is_pi = agent.protocol == Protocol::PiRpc;
        let ada = circus.create("Ada", "").await;
        let run = Run::start_agent(&format!("clown-news-{number}"), agent.with_clowns(circus.clowns.clone())).await;
        let opening = json!({ "cwd": home(&ada), "mcpServers": [], "_meta": { CLOWN: ada["id"] } });
        let session = run.request(1, "session/new", opening).await["sessionId"].clone();
        let ada = circus.change(&ada, json!({ "session": session })).await;
        // What the agent got as the message.
        let prompts = || -> Vec<String> {
            if is_pi {
                let commands = run.records().into_iter().filter(|record| record["native"]["type"] == "prompt");
                let messages = commands.filter_map(|record| record["native"]["message"].as_str().map(str::to_owned));
                return messages.filter(|message| !message.starts_with("/circus-")).collect();
            }
            fs::read_to_string(home(&ada).join("prompts")).unwrap_or_default().lines().map(str::to_owned).collect()
        };
        let say = async |id: u64| {
            let prompt = json!([{ "type": "text", "text": if is_pi { "say<<Yes.>>" } else { "alone" } }]);
            run.request(id, "session/prompt", json!({ "sessionId": session, "prompt": prompt })).await;
            // The first prompt has the ID 2. One that comes during the work waits.
            until("the prompt", || prompts().len() as u64 == id - 1).await;
            prompts().pop().unwrap()
        };
        // The fake Codex ends each work at once.
        fs::write(home(&ada).join("go-on"), "").unwrap();
        let first = say(2).await;
        assert!(!first.contains("Your name is"), "it knows its name from the begin: {first}");

        // The process runs all the time.
        circus.change(&ada, json!({ "name": "Bob" })).await;
        let news = say(3).await;
        assert!(news.contains("Your name is Bob."), "{news}");
        let next = say(4).await;
        assert!(!next.contains("Your name is"), "{next}");
        let shown = run.records().iter().any(|record| {
            let update = &record["message"]["params"]["update"];
            update["sessionUpdate"] == "user_message" && update.to_string().contains("Your name is Bob.")
        });
        assert!(!shown, "the window shows the text of Circus as words of the user");
        assert!(text(home(&ada).join("AGENTS.md")).contains("Your name is Ada."), "the file belongs to the clown");
        run.agent.stop().await;
    }
}

#[tokio::test]
async fn a_chat_becomes_a_clown_once() {
    let circus = Circus::without_agents("clown-of-chat").await;
    let wanted = json!({ "name": "Coco", "agent": "fake", "session": "s1", "works_in": "/work" });
    let coco = circus.ask("POST", "/clowns", wanted.clone()).await;
    assert_eq!((&coco["session"], &coco["works_in"], &coco["project"]), (&json!("s1"), &json!("/work"), &Value::Null));
    assert_ne!(circus.status("POST", "/clowns", wanted).await, "200", "the chat is a clown already");
    assert_eq!(circus.list().await, json!([coco]));
    assert_eq!(coco["private"], json!(false));
}

#[tokio::test]
async fn a_clown_is_bound_to_a_project_and_unbound_again() {
    let circus = Circus::without_agents("clown-leaves").await;
    let wanted = json!({ "name": "Nina", "agent": "fake", "session": "s1", "project": "shop", "works_in": "/work" });
    let nina = circus.ask("POST", "/clowns", wanted).await;
    let left = circus.change(&nina, json!({ "project": null, "private": true })).await;
    assert_eq!((&left["project"], &left["private"]), (&Value::Null, &json!(true)));
    assert_eq!(circus.change(&left, json!({ "project": "garden" })).await["project"], "garden");
}

#[tokio::test]
async fn pi_learns_that_it_is_a_clown() {
    let circus = Circus::without_agents("clown-pi").await;
    let ada = circus.create("Ada", "").await;
    let agent = fake_agent(Protocol::PiRpc, "fake-pi.mjs");
    let agent = agent.extended_by(Extensions::default(), Path::new("bridge.js")).with_clowns(circus.clowns.clone());
    let run = Run::start_agent("clown-pi", agent).await;
    let opening = json!({ "cwd": home(&ada), "mcpServers": [], "_meta": { CLOWN: ada["id"] } });
    run.request(1, "session/new", opening).await;
    let is_told = |record: &Value| {
        let command = record["native"]["message"].as_str().unwrap_or_default();
        command.starts_with("/circus-switch") && command.contains("Your name is Ada.")
    };
    run.wait_for(is_told).await;
    run.agent.stop().await;
}

#[tokio::test]
async fn a_clown_gives_itself_an_icon_until_the_user_chooses_one() {
    let hosts = Hosts::new("clown-icon", Protocol::PiRpc, "fake-pi.mjs");
    let agent = hosts.agent();
    let keepers = agent.keepers.clone().unwrap();
    let circus = Circus::new("clown-icon-host", vec![agent], keepers).await;
    let start = json!({ "folder": circus.folder.0, "agent": "fake" });
    let chat = circus.ask("POST", "/helpers", start).await;
    let wanted = |icon: &str| json!({ "terminal": chat["terminal"], "icon": icon });
    assert_eq!(circus.status("POST", "/clowns/icon", wanted(PICTURE)).await, "400", "it is no clown");

    let ada = circus.create("Ada", "").await;
    circus.change(&ada, json!({ "session": chat["session"], "color": "Teal" })).await;
    let drawn = circus.ask("POST", "/clowns/icon", wanted(PICTURE)).await;
    assert_eq!((&drawn["icon"], &drawn["color"]), (&json!(PICTURE), &json!("Teal")));
    for refused in ["Star".to_owned(), format!("{PICTURE}{}", "A".repeat(200_000))] {
        assert_eq!(circus.status("POST", "/clowns/icon", wanted(&refused)).await, "400");
    }

    let chosen = circus.change(&drawn, json!({ "icon": "Star", "chosen": true })).await;
    assert_eq!(circus.status("POST", "/clowns/icon", wanted(PICTURE)).await, "400", "the user chose one");
    assert_eq!(circus.list().await, json!([chosen]));

    circus.change(&chosen, json!({ "icon": null, "chosen": false })).await;
    assert_eq!(circus.ask("POST", "/clowns/icon", wanted(PICTURE)).await["icon"], PICTURE);
    ask(circus.address, "POST", "/agents/fake/stop", "").await;
}

fn store_message(store: &Store, agent: &str, session: &str, text: &str) {
    let content = json!([{ "type": "text", "text": text }]);
    let update = json!({ "sessionUpdate": "user_message", "messageId": "u", "content": content });
    let item = Item::new("messageId/u".to_owned(), &update, None);
    store.save(Conversation { agent, session }, &[item]).unwrap();
}

#[tokio::test]
async fn an_ordinary_chat_goes_on_with_another_agent_and_comes_back_to_the_first() {
    let circus = Circus::without_agents("chat-agents").await;
    let agents = [fake_agent(Protocol::AcpV2, "fake-codex.mjs"), fake_agent(Protocol::PiRpc, "fake-pi.mjs")];
    for (number, agent) in agents.into_iter().enumerate() {
        let is_pi = agent.protocol == Protocol::PiRpc;
        let store = empty_history();
        let agent = agent.with_clowns(circus.clowns.clone());
        let run = Run::start_with_history(&format!("chat-agents-{number}"), agent, store.clone()).await;
        // The run before this one can leave its prompts.
        let _ = fs::remove_file(run.folder.join("prompts"));
        // What the agent got as messages.
        let prompts = || -> Vec<String> {
            if is_pi {
                let commands = run.records().into_iter().filter(|record| record["native"]["type"] == "prompt");
                let messages = commands.filter_map(|record| record["native"]["message"].as_str().map(str::to_owned));
                return messages.filter(|message| !message.starts_with("/circus-")).collect();
            }
            fs::read_to_string(run.folder.join("prompts")).unwrap_or_default().lines().map(str::to_owned).collect()
        };
        fs::write(run.folder.join("go-on"), "").unwrap();
        fs::write(run.folder.join("large-context"), "").unwrap();
        let ended = || run.records().iter().filter(|record| update(record)["stopReason"].is_string()).count();
        let say = async |id: u64, session: &Value, count: usize| {
            let prompt = json!([{ "type": "text", "text": if is_pi { "say<<Yes.>>" } else { "alone" } }]);
            let before = ended();
            run.request(id, "session/prompt", json!({ "sessionId": session, "prompt": prompt })).await;
            // A message during the turn would go into it.
            until("the end of the turn", || prompts().len() == count && ended() > before).await;
            prompts().pop().unwrap()
        };

        let former = |agent: &str, session: &Value, second: u32| {
            let until = format!("2027-01-01T10:00:{second:02}Z");
            json!({ "agent": agent, "session": session, "until": until })
        };
        store_message(&store, "other", "first", "The word is plum.");
        let first = former("other", &json!("first"), 10);
        let meta = json!({ FOLLOWS: [first] });
        let opening = json!({ "cwd": run.folder, "mcpServers": [], "_meta": meta });
        let session = run.request(1, "session/new", opening).await["sessionId"].clone();
        let told = say(2, &session, 1).await;
        assert!(told.contains("The word is plum."), "{told}");

        // Another agent had the chat in between, and the session is still open here.
        store_message(&store, "other", "second", "Now it is pear.");
        let follows = [first, former("fake", &session, 20), former("other", &json!("second"), 30)];
        let resume = json!({
            "sessionId": session, "cwd": run.folder, "mcpServers": [], "_meta": { FOLLOWS: follows },
        });
        run.request(3, "session/resume", resume).await;
        let told = say(4, &session, 2).await;
        assert!(told.contains("Now it is pear.") && !told.contains("plum"), "{told}");
        let told = say(5, &session, 3).await;
        assert!(!told.contains("pear"), "{told}");
        run.agent.stop().await;
    }
}

#[tokio::test]
async fn a_new_agent_of_a_clown_gets_the_conversation_and_no_window_shows_it() {
    let circus = Circus::without_agents("clown-new-agent").await;
    let ada = circus.create("Ada", "").await;
    assert_eq!(ada["former"], json!([]));
    let codex = fake_agent(Protocol::AcpV2, "fake-codex.mjs").with_clowns(circus.clowns.clone());
    let store = empty_history();
    let run = Run::start_with_history("clown-new-agent", codex, store.clone()).await;
    let prompts = || -> Vec<String> {
        fs::read_to_string(home(&ada).join("prompts")).unwrap_or_default().lines().map(str::to_owned).collect()
    };
    let say = async |id: u64, session: &Value, count: usize| {
        let prompt = json!([{ "type": "text", "text": "alone" }]);
        run.request(id, "session/prompt", json!({ "sessionId": session, "prompt": prompt })).await;
        until("the prompt", || prompts().len() == count).await;
        prompts().pop().unwrap()
    };
    fs::write(home(&ada).join("go-on"), "").unwrap();

    // The former agent is one of another kind, and its chat is in the same history.
    let former = json!({ "agent": "pi", "session": "old" });
    store_message(&store, "pi", "old", "The word is plum.");
    let meta = json!({ CLOWN: ada["id"], FOLLOWS: [former] });
    let opening = json!({ "cwd": home(&ada), "mcpServers": [], "_meta": meta });
    let session = run.request(1, "session/new", opening).await["sessionId"].clone();
    let changed = circus.change(&ada, json!({ "session": session, "former": [former] })).await;
    assert_eq!(changed["former"], json!([former]));
    assert_eq!(circus.list().await[0]["former"], json!([former]));
    let homes = circus.clowns.homes().unwrap();
    assert!(homes.iter().any(|home| home.chat.session == "old" && home.present.is_some()), "{homes:?}");

    let first = say(2, &session, 1).await;
    assert!(first.contains("The word is plum."), "{first}");
    let second = say(3, &session, 2).await;
    assert!(!second.contains("plum"), "{second}");
    let shown = run.records().iter().any(|record| record["message"]["params"]["update"].to_string().contains("plum"));
    assert!(!shown, "a window shows the conversation as words of the user");
    let opened = text(home(&ada).join("openings"));
    assert!(!opened.contains(FOLLOWS) && !opened.contains(CLOWN), "{opened}");

    // A window can take the session away from a clown before the new agent has one. Its former chats stay its own.
    let cleared = circus.change(&changed, json!({ "session": null, "former": [former] })).await;
    assert_eq!((&cleared["session"], &cleared["former"]), (&Value::Null, &json!([former])));
    assert!(circus.clowns.homes().unwrap().iter().any(|home| home.chat.session == "old"));
    run.agent.stop().await;
}
