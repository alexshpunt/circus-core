//! The memory that all chats share, through the requests of `hc memory` and of the windows.

mod common;

use std::{collections::HashSet, fs, net::SocketAddr, process::Command, sync::Arc, time::Duration};

use agent_host::{
    agents::Protocol,
    extensions::{
        Extensions,
        commands::{Commands, Reach},
    },
    history::{Conversation, Store},
    journal::Journal,
    list::{Caller, Chat, List, Reads},
    memory::{MEMORY, Memory},
    schema::Schema,
    server::{self, Host, recall::Recaller},
    summaries::{Settings, SettingsFile},
    work::{Topic, Work},
};
use serde_json::{Value, json};
use tokio::{
    net::TcpListener,
    time::{sleep, timeout},
};

use common::{ask, exchange, hosts::Hosts, records, update};

const TOPICS: &[Topic] = &[MEMORY];
/// Stands for the models: an animal has another meaning than the rest, and all records about the shop help with a message.
const MODELS: &str = "
    export default (core: any) => {
      const until = (signal: AbortSignal) =>
        new Promise((_, reject) => signal.addEventListener('abort', () => reject(signal.reason)));
      core.answer('try', ({ model }) => { if (model !== 'good') throw new Error('no such model'); });
      core.answer('models', () => ({ models: [] }));
      core.answer('prepare', () => {});
      core.answer('meanings', ({ texts }) => ({ vectors: texts.map((text) => (/cat|animal/.test(text) ? [1, 0] : [0, 1])) }));
      core.answer('judge', ({ message, reply, records }, signal) => {
        if (message.includes('slow')) return until(signal);
        if (message.includes('broken')) throw Object.assign(new Error('the service is down'), { kind: 'service_failed' });
        const wanted = message.includes('animal') ? /cat/ : message.includes('reply') ? new RegExp(reply) : /shop/;
        return { records: records.filter(({ summary }) => wanted.test(summary)).map(({ id }) => id) };
      });
    };";
const PATIENCE: Duration = Duration::from_secs(20);

/// A core with these projects, and an agent that can move between them:
/// ```text
/// shop
///   web
/// garden
/// diary (private)
/// home (uses the personal memory)
///   kitchen
/// ```
struct Core {
    /// Its folder goes away with it.
    _hosts: Hosts,
    settings: Arc<SettingsFile>,
    store: Arc<Store>,
    list: Arc<List>,
    journal: Arc<Journal>,
    address: SocketAddr,
    own: String,
    terminal: String,
}

impl Core {
    async fn start(name: &'static str) -> Self {
        let hosts = Hosts::new(name, Protocol::PiRpc, "fake-pi.mjs");
        let folder = hosts.folder().join("host");
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let settings = Arc::new(SettingsFile::open(&folder.join("settings.json")).unwrap());
        let store = Arc::new(Store::open(&folder.join("history.sqlite")).unwrap());
        let list = Arc::new(List::new(folder.join("list.sqlite")));
        let journal = Arc::new(Journal::create(&folder.join("journal")).unwrap());
        let work = Arc::new(Work::new(folder.join("work.sqlite"), TOPICS, journal.clone()));
        let schema = Arc::new(Schema::pinned());
        fs::create_dir_all(folder.join("extensions/memory")).unwrap();
        fs::write(folder.join("extensions/memory/core.ts"), MODELS).unwrap();
        let reach = Reach { core: folder.join("hc"), host: folder.join("host.sock") };
        let commands = Commands::open_in(folder.join("extensions"), &folder, settings.clone(), reach).unwrap();
        let memory = Memory::new(work);
        let recaller = Arc::new(Recaller::new(Arc::new(commands), memory.clone()));
        let agents = vec![hosts.agent().with_recall(recaller.clone())];
        let host = Host::new(agents, Extensions::default(), journal.clone(), schema, store.clone(), settings.clone());
        let host = Arc::new(host);
        tokio::spawn(recaller.clone().keep_meanings());
        let router = server::router(host.clone()).merge(server::memory::router(host, list.clone(), memory, recaller));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, server::service(router)).await });

        let wanted = json!({ "folder": folder, "agent": "fake" }).to_string();
        let chat: Value = serde_json::from_str(&ask(address, "POST", "/helpers", &wanted).await).unwrap();
        let text = |name: &str| chat[name].as_str().unwrap().to_owned();
        let core = Self {
            _hosts: hosts,
            settings,
            store,
            list,
            journal,
            address,
            own: text("session"),
            terminal: text("terminal"),
        };
        for (project, parent, fields) in [
            ("shop", None, json!({})),
            ("web", Some("shop"), json!({})),
            ("garden", None, json!({})),
            ("diary", None, json!({ "private": true })),
            ("home", None, json!({ "personal_memory": true })),
            ("kitchen", Some("home"), json!({})),
        ] {
            let mut fields = fields;
            fields["name"] = json!(project);
            core.change(&json!({ "op": "add", "id": project, "kind": "project", "parent": parent, "fields": fields }));
        }
        let identity = json!(["", "fake", core.own]).to_string();
        let fields = json!({ "name": "Checkout" });
        core.change(&json!({ "op": "add", "id": "own", "kind": "chat", "parent": "shop", "identity": identity, "fields": fields }));
        core
    }

    fn change(&self, change: &Value) {
        let operation = json!({ "id": uuid::Uuid::now_v7().to_string(), "name": "test", "changes": [change] });
        let answer = self.list.change(serde_json::from_value(operation).unwrap()).unwrap();
        assert_eq!(answer.result["results"][0].get("skipped"), None);
    }

    /// The agent works in this project now.
    fn go(&self, project: Option<&str>) {
        self.change(&json!({ "op": "move", "id": "own", "parent": project }));
    }

    async fn post(&self, path: &str, mut request: Value) -> Result<Value, String> {
        request["terminal"] = json!(self.terminal);
        let answer = ask(self.address, "POST", &format!("/memory/{path}"), &request.to_string()).await;
        serde_json::from_str(&answer).map_err(|_| answer)
    }

    async fn get(&self, path: &str) -> Value {
        serde_json::from_str(&ask(self.address, "GET", path, "").await).unwrap()
    }

    /// Stores a record in the catalog `notes` and gives it as the target of a change.
    async fn add(&self, name: &str, more: Value) -> Value {
        let mut draft = json!({
            "catalog": "notes", "about": "All notes", "name": name, "summary": format!("About {name}"), "kind": "fact",
        });
        draft.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        target(&self.post("add", draft).await.unwrap())
    }

    async fn show(&self, number: &Value) -> Value {
        self.post("show", json!({ "number": number, "history": true })).await.unwrap()
    }

    async fn find(&self, words: &[&str]) -> Vec<String> {
        names(&self.post("search", json!({ "words": words })).await.unwrap()["records"])
    }

    async fn choose(&self, model: Option<&str>) -> String {
        exchange(self.address, "POST", "/memory/model", "", &json!({ "model": model }).to_string()).await
    }

    async fn send(&self, method: &str, id: Option<&str>, more: Value) {
        let mut message = json!({ "jsonrpc": "2.0", "method": method, "params": { "sessionId": self.own } });
        message["params"].as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        if let Some(id) = id {
            message["id"] = json!(id);
        }
        ask(self.address, "POST", "/agents/fake/messages", &message.to_string()).await;
    }

    async fn say(&self, text: &str) {
        self.send("session/prompt", Some(text), json!({ "prompt": [{ "type": "text", "text": text }] })).await;
    }

    /// What the agent got, once it has this many messages.
    async fn prompts(&self, count: usize) -> Vec<String> {
        let read = || {
            let native = records(&self.journal).into_iter().map(|mut record| record["native"].take());
            let prompts = native.filter(|native| native["type"] == "prompt" || native["type"] == "steer");
            prompts.filter_map(|native| native["message"].as_str().map(str::to_owned)).collect::<Vec<_>>()
        };
        let all = async {
            while read().len() < count {
                sleep(Duration::from_millis(50)).await;
            }
        };
        timeout(PATIENCE, all).await.unwrap_or_else(|_| panic!("the agent got only {:?}", read()));
        read()
    }

    /// What the chat shows about the records of its messages.
    fn recalls(&self) -> Vec<Value> {
        let of = Conversation { agent: "fake", session: &self.own };
        self.store.entries(of, "memory_recall").unwrap().into_iter().map(|entry| entry["data"].clone()).collect()
    }

    async fn stop(&self) {
        ask(self.address, "POST", "/agents/fake/stop", "").await;
    }
}

fn target(record: &Value) -> Value {
    let number: i64 = record["id"].as_str().unwrap()[1..].parse().unwrap();
    json!({ "number": number, "version": record["version"] })
}

fn with(target: &Value, more: Value) -> Value {
    let mut all = target.clone();
    all.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    all
}

fn names(records: &Value) -> Vec<String> {
    records.as_array().unwrap().iter().map(|record| record["name"].as_str().unwrap().to_owned()).collect()
}

#[tokio::test]
async fn a_record_keeps_all_that_its_agent_told_and_the_chat_shows_the_change() {
    let core = Core::start("memory-record").await;
    let retries = core.add("Retries", json!({ "text": "One order ID", "kind": "lesson", "date": "2026-12-20" })).await;
    let secrets = core.add("Secrets", json!({ "text": format!("See [[m{}]]", retries["number"]) })).await;

    let shown = core.show(&retries["number"]).await;
    let of = |name: &str| shown[name].clone();
    assert_eq!((of("project"), of("catalog"), of("name")), (json!("shop"), json!("notes"), json!("Retries")));
    assert_eq!((of("summary"), of("text")), (json!("About Retries"), json!("One order ID")));
    assert_eq!((of("kind"), of("date")), (json!("lesson"), json!("2026-12-20")));
    assert_eq!(shown["from"]["name"], "Checkout");
    assert_eq!(shown["from"]["chat"], format!("fake/{}", core.own));
    assert_eq!(names(&shown["linked_from"]), ["Secrets"]);
    assert_eq!(names(&core.show(&secrets["number"]).await["links"]), ["Retries"]);

    let of = Conversation { agent: "fake", session: &core.own };
    let notes = core.store.entries(of, "memory").unwrap().into_iter().map(|entry| entry["data"].clone());
    assert_eq!(notes.collect::<Vec<_>>(), [retries, secrets]);
    core.stop().await;
}

#[tokio::test]
async fn a_catalog_needs_a_description_and_has_no_catalogs_in_it() {
    let core = Core::start("memory-catalogs").await;
    let draft = |catalog: &str, about: Option<&str>| json!({ "catalog": catalog, "about": about, "name": "A", "summary": "B", "kind": "fact" });
    core.post("add", draft("prices", None)).await.unwrap_err();
    core.post("add", draft("prices", Some(" "))).await.unwrap_err();
    core.post("add", draft("prices/yearly", Some("Prices"))).await.unwrap_err();
    core.post("add", draft("prices", Some("Two\nlines"))).await.unwrap_err();
    let empty = core.post("list", json!({})).await.unwrap();
    assert_eq!(empty["catalogs"], json!([]), "a refusal stores nothing");
    let has_note = |answer: &Value, words: &str| {
        answer["notes"].as_array().unwrap().iter().any(|note| note.as_str().unwrap().contains(words))
    };
    assert!(has_note(&empty, "--about"), "it tells how to make the first one");
    assert!(!has_note(&empty, "personal"), "agents took it for a ban on the whole memory");

    core.post("add", draft("Prices", Some("What we charge"))).await.unwrap();
    core.post("add", json!({ "catalog": "prices", "name": "C", "summary": "D", "kind": "fact" })).await.unwrap();
    core.post("add", json!({ "catalog": "prices", "name": "c", "summary": "E", "kind": "fact" })).await.unwrap_err();
    core.post("catalog", json!({ "catalog": "prices", "name": "Plans", "about": "All plans" })).await.unwrap();
    let listed = core.post("list", json!({})).await.unwrap();
    assert!(!has_note(&listed, "--about"));
    let personal = core.post("list", json!({ "part": "personal" })).await.unwrap();
    assert!(has_note(&personal, "personal"), "it tells why it is empty");
    let plans = json!({ "project": "shop", "is_own": true, "name": "Plans", "description": "All plans", "records": 2 });
    assert_eq!(listed["catalogs"], json!([plans]));
    let records = core.post("list", json!({ "catalog": "plans" })).await.unwrap()["records"].clone();
    assert_eq!(names(&records), ["A", "C"]);
    core.stop().await;
}

#[tokio::test]
async fn undo_takes_back_each_kind_of_change() {
    let core = Core::start("memory-undo").await;
    core.go(Some("home"));
    let added = core.add("Tiles", json!({ "text": "Nine square meters" })).await;
    let number = added["number"].clone();
    let state = async || {
        let mut shown = core.show(&number).await;
        let fields = shown.as_object_mut().unwrap();
        for changing in ["version", "history"] {
            fields.remove(changing);
        }
        shown
    };
    let first = state().await;

    for (path, more, what) in [
        ("correct", json!({ "text": "Ten", "summary": "More tiles" }), "corrected"),
        ("correct", json!({ "part": "personal", "catalog": "sizes", "about": "All sizes" }), "moved"),
        ("delete", json!({}), "deleted"),
    ] {
        let from = target(&core.show(&number).await);
        let changed = target(&core.post(path, with(&from, more)).await.unwrap());
        assert_ne!(state().await, first, "{what}");
        assert_eq!(core.show(&number).await["history"][0]["what"], what);
        core.post("undo", from).await.unwrap_err();
        core.post("undo", changed).await.unwrap();
        assert_eq!(state().await, first, "{what}");
        assert_eq!(core.find(&["nine"]).await, ["Tiles"], "{what}");
    }

    let added = core.add("Paint", json!({})).await;
    let undone = target(&core.post("undo", added).await.unwrap());
    assert_eq!(core.find(&["paint"]).await, [""; 0]);
    let back = target(&core.post("undo", undone).await.unwrap());
    assert_eq!(core.find(&["paint"]).await, ["Paint"]);

    let place = json!({ "part": "personal", "catalog": "colors", "about": "All colors" });
    core.post("correct", with(&back, place)).await.unwrap();
    let old = core.post("show", back).await.unwrap();
    assert_eq!(
        (&old["project"], &old["catalog"]),
        (&json!("home"), &json!("notes")),
        "an old version has its old place"
    );

    // Another record got the name meanwhile.
    let deleted = target(&core.post("delete", target(&core.show(&number).await)).await.unwrap());
    core.add("Tiles", json!({})).await;
    let twin = target(&core.post("undo", deleted).await.unwrap());
    core.post("correct", with(&twin, json!({ "text": "Eleven" }))).await.unwrap();

    let steps = core.show(&number).await["history"].as_array().unwrap().clone();
    let steps: Vec<_> = steps.iter().map(|step| step["what"].as_str().unwrap()).collect();
    assert_eq!(
        steps,
        ["corrected", "undone", "deleted", "undone", "deleted", "undone", "moved", "undone", "corrected", "added"]
    );
    core.stop().await;
}

#[tokio::test]
async fn a_change_from_an_old_version_is_refused() {
    let core = Core::start("memory-stale").await;
    let read = core.add("Trial", json!({})).await;
    let link = format!("[[m{}]]", core.add("Other", json!({})).await["number"]);
    // The second one is another agent that read the same version.
    core.post("correct", with(&read, json!({ "summary": "First", "text": link }))).await.unwrap();
    for path in ["correct", "delete", "undo"] {
        core.post(path, with(&read, json!({ "summary": "Second" }))).await.unwrap_err();
    }
    let shown = core.show(&read["number"]).await;
    assert_eq!(shown["summary"], "First");
    assert_eq!(shown["history"].as_array().unwrap().len(), 2);
    let old = core.post("show", json!({ "number": read["number"], "version": read["version"] })).await.unwrap();
    assert_eq!((names(&shown["links"]), names(&old["links"])), (vec!["Other".to_owned()], vec![]));
    assert_eq!((&old["summary"], &old["current_version"]), (&json!("About Trial"), &shown["version"]));
    core.stop().await;
}

#[tokio::test]
async fn an_agent_reads_and_writes_only_what_its_project_opens() {
    let core = Core::start("memory-rights").await;
    let mut all = Vec::new();
    for project in ["shop", "web", "garden", "diary", "home", "kitchen"] {
        core.go(Some(project));
        all.push((project, core.add(project, json!({})).await));
    }
    all.push(("personal", core.add("personal", json!({ "part": "personal" })).await));

    type Case<'a> = (Option<&'a str>, Reads, &'a [&'a str], &'a [&'a str]);
    let cases: [Case; 9] = [
        (Some("shop"), Reads::All, &["garden", "home", "kitchen", "shop", "web"], &["shop"]),
        (Some("web"), Reads::All, &["garden", "home", "kitchen", "shop", "web"], &["web"]),
        (Some("diary"), Reads::All, &["diary", "garden", "home", "kitchen", "shop", "web"], &["diary"]),
        (Some("home"), Reads::All, &["garden", "home", "kitchen", "personal", "shop", "web"], &["home", "personal"]),
        (
            Some("kitchen"),
            Reads::All,
            &["garden", "home", "kitchen", "personal", "shop", "web"],
            &["kitchen", "personal"],
        ),
        (None, Reads::All, &["garden", "home", "kitchen", "personal", "shop", "web"], &["personal"]),
        (Some("shop"), Reads::Project, &["shop", "web"], &["shop"]),
        (Some("web"), Reads::Own, &["web"], &["web"]),
        (None, Reads::Own, &["personal"], &["personal"]),
    ];
    for (project, agents_read, reads, writes) in cases {
        core.go(project);
        core.settings.set(Settings { agents_read, ..core.settings.get() }).unwrap();
        let about = format!("{project:?} {agents_read:?}");
        let mut found = core.find(&["about"]).await;
        found.sort();
        assert_eq!(found, reads, "{about}");
        for (name, record) in &mut all {
            let shown = core.post("show", json!({ "number": record["number"] })).await;
            assert_eq!(shown.is_ok(), reads.contains(name), "{about} reads {name}");
            let text = json!({ "text": format!("{about} was here") });
            let changed = core.post("correct", with(record, text)).await;
            assert_eq!(changed.is_ok(), writes.contains(name), "{about} writes {name}");
            if let Ok(changed) = changed {
                *record = target(&changed);
            }
        }
    }

    core.settings
        .set(Settings { agents_read: Reads::All, personal_memory_without_project: false, ..core.settings.get() })
        .unwrap();
    assert!(!core.find(&["about"]).await.contains(&"personal".to_owned()));
    core.stop().await;
}

/// No agent is a clown yet, so this asks the check itself.
#[tokio::test]
async fn a_clown_reads_all_that_the_user_did_not_close_for_it() {
    let core = Core::start("memory-clown").await;
    let view = core.list.view(Vec::new(), Vec::new()).unwrap();
    let stranger = Caller::Agent(Chat { agent: "fake".to_owned(), session: "not in the list".to_owned() });
    let clown =
        |private: &[&str]| Caller::Clown { private: private.iter().map(|id| (*id).to_owned()).collect::<HashSet<_>>() };
    for (caller, reads_diary, uses_personal) in [
        (Caller::User, true, true),
        (clown(&["diary"]), true, true),
        (clown(&[]), false, true),
        (stranger, false, false),
        (Caller::Unknown, false, false),
    ] {
        assert!(view.lets_read_memory(&caller, "shop", Reads::All), "{caller:?}");
        assert_eq!(view.lets_read_memory(&caller, "diary", Reads::All), reads_diary, "{caller:?}");
        assert_eq!(view.uses_personal_memory(&caller, true), uses_personal, "{caller:?}");
    }
    assert!(view.lets_read_memory(&clown(&[]), "shop", Reads::Own), "the setting for the agents does not limit it");
    core.stop().await;
}

#[tokio::test]
async fn a_closed_record_answers_like_a_missing_one() {
    let core = Core::start("memory-closed").await;
    core.go(Some("diary"));
    let secret = core.add("Doctor", json!({})).await;
    let public = core.add("Walks", json!({ "text": format!("[[m{}]]", secret["number"]) })).await;
    core.go(Some("shop"));
    let missing = core.post("show", json!({ "number": 999 })).await.unwrap_err();
    let closed = core.post("show", json!({ "number": secret["number"] })).await.unwrap_err();
    assert_eq!(closed.replace(&format!("m{}", secret["number"]), "m999"), missing);
    let link = |number: &Value| json!({ "text": format!("[[m{number}]]"), "catalog": "notes", "about": "Notes", "name": "Link", "summary": "S", "kind": "fact" });
    core.post("add", link(&secret["number"])).await.unwrap_err();
    core.post("add", link(&json!(999))).await.unwrap_err();
    core.post("undo", public).await.unwrap_err();

    // The user takes the switch away, so everybody can read it.
    core.change(&json!({ "op": "set", "id": "diary", "fields": { "private": null } }));
    core.post("add", link(&secret["number"])).await.unwrap();
    core.stop().await;
}

#[tokio::test]
async fn the_search_finds_other_forms_of_a_word_and_the_summary_counts_most() {
    let core = Core::start("memory-search").await;
    core.add("Webhook", json!({ "summary": "A signature of the provider", "text": "The payments can fail" })).await;
    core.add("Orders", json!({ "summary": "Every payment uses one order ID" })).await;
    core.add("Оплата", json!({ "summary": "Повторный платёж берёт тот же номер" })).await;
    assert_eq!(core.find(&["PAYMENT", "nothing"]).await, ["Orders", "Webhook"]);
    assert_eq!(core.find(&["повторные", "платежи"]).await, ["Оплата"]);
    core.add("Roses", json!({ "summary": "One bug eats them" })).await;
    for word in ["rose", "roses", "bug", "bugs"] {
        assert_eq!(core.find(&[word]).await, ["Roses"], "{word}");
    }
    assert_eq!(core.find(&["\"", "OR", "*"]).await, [""; 0]);
    core.stop().await;
}

#[tokio::test]
async fn the_user_sees_all_records_and_changes_each_of_them() {
    let core = Core::start("memory-user").await;
    core.go(Some("diary"));
    let secret = core.add("Doctor", json!({})).await;
    let all = core.get("/memory").await;
    assert_eq!(names(&all["records"]), ["Doctor"]);
    assert_eq!(all["records"][0]["project"], "diary");
    assert_eq!(names(&all["catalogs"]), ["notes"]);

    let deleted = with(&secret, json!({ "user": true })).to_string();
    let deleted: Value = serde_json::from_str(&ask(core.address, "POST", "/memory/delete", &deleted).await).unwrap();
    assert_eq!(core.get("/memory").await["records"], json!([]));
    let steps = core.get("/memory/steps?number=1").await;
    assert_eq!((&steps[0]["what"], &steps[0]["by"]), (&json!("deleted"), &Value::Null));
    assert_eq!(steps[0]["version"], deleted["version"]);
    assert_eq!(steps[1]["by"]["session"], core.own.as_str());
    core.stop().await;
}

#[tokio::test]
async fn an_agent_gets_the_matching_records_that_it_can_read_and_the_window_does_not_see_them() {
    let core = Core::start("memory-recall").await;
    let summary = |text: &str| json!({ "summary": text });
    core.go(Some("diary"));
    core.add("Secret", summary("The shop has a secret")).await;
    core.go(Some("shop"));
    core.add("Opening", summary("The shop opens at nine")).await;
    core.add("Tea", summary("Tea at the shop is free")).await;
    core.add("Pets", summary("Ada has a cat")).await;
    core.say("When does the shop open?").await;
    assert_eq!(core.prompts(1).await, ["When does the shop open?"], "the user chose no model");
    assert_eq!(core.recalls(), [] as [Value; 0]);

    assert!(core.choose(Some("bad")).await.contains(" 400 "), "a model that does not answer");
    assert_eq!(core.settings.get().memory_model, None);
    assert!(core.choose(Some("good")).await.contains(" 204 "));
    core.say("just when the shop opens").await;
    let got = core.prompts(2).await.remove(1);
    assert!(got.starts_with("just when the shop opens\n") && got.contains("<hc from=\"Memory\">"), "{got}");
    assert!(got.contains("The shop opens at nine") && got.contains("Tea at the shop is free"), "{got}");
    assert!(!got.contains("secret") && !got.contains("cat"), "{got}");
    let found = core.recalls().remove(0)["records"].clone();
    assert_eq!(names(&found).into_iter().collect::<HashSet<_>>(), ["Opening", "Tea"].map(str::to_owned).into());

    // No word of the record is in the message, and the vectors come a moment after the choice of the model.
    let mut count = 2;
    let has_meaning = async {
        loop {
            count += 1;
            core.say(&format!("Which animals are here? {count}")).await;
            if core.prompts(count).await.pop().unwrap().contains("Ada has a cat") {
                break;
            }
        }
    };
    timeout(PATIENCE, has_meaning).await.expect("the search by meaning finds nothing");

    core.add("Work", summary("The work is Done")).await;
    core.say("Explain your reply about the work").await;
    count += 1;
    let got = core.prompts(count).await.pop().unwrap();
    assert!(got.contains("The work is Done"), "the model knows the last answer of the agent: {got}");

    core.say("/help").await;
    assert_eq!(core.prompts(count + 1).await.pop().unwrap(), "/help");
    let shown: Vec<_> = records(&core.journal)
        .into_iter()
        .filter(|record| update(record)["sessionUpdate"] == "user_message")
        .map(|record| record["message"].to_string())
        .collect();
    assert!(shown.iter().any(|message| message.contains("just when the shop opens")));
    assert!(!shown.iter().any(|message| message.contains("The shop opens at nine")), "{shown:?}");
    core.stop().await;
}

#[tokio::test]
async fn a_message_reaches_the_agent_in_its_turn_also_when_the_search_fails_or_the_user_stops_it() {
    let core = Core::start("memory-recall-fails").await;
    core.add("Opening", json!({ "summary": "The shop opens at nine" })).await;
    core.choose(Some("good")).await;

    core.say("The broken shop").await;
    assert_eq!(core.prompts(1).await, ["The broken shop"]);
    assert_eq!(core.recalls(), [json!({ "failed": "the service is down" })]);

    core.say("The slow shop").await;
    core.say("The next shop").await;
    core.send("session/cancel", None, json!({})).await;
    core.say("The last shop").await;
    let got = core.prompts(3).await;
    assert_eq!(got[1], "The slow shop");
    let last = got.last().unwrap();
    assert!(last.starts_with("The last shop\n") && last.contains("<hc from=\"Memory\">"), "{got:?}");
    let failed = core.recalls().into_iter().filter(|recall| !recall["failed"].is_null()).count();
    assert_eq!(failed, 1, "the message waited for the time limit of the search and not for the stop");
    core.stop().await;
}

#[test]
fn the_tests_of_the_models_pass() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/recall.test.mjs");
    let output = Command::new("node").args(["--test", script]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
}
