//! An agent closes the helpers that it needs no more.

mod common;

use std::{fs, net::SocketAddr, path::Path, process::Command, sync::Arc, time::Duration};

use agent_host::{
    agents::Protocol,
    extensions::Extensions,
    history::{About, Conversation, Item, Store},
    journal::Journal,
    list::List,
    schema::Schema,
    server::Host,
    summaries::SettingsFile,
};
use serde_json::{Value, json};
use tokio::time::timeout;

use common::{
    Run, ask, empty_history,
    hosts::{Folder, Hosts, until},
    records, serve,
};

/// A host with one agent, and the chats that it starts.
struct Chats {
    hosts: Hosts,
    folder: Folder,
    journal: Arc<Journal>,
    store: Arc<Store>,
    host: Arc<Host>,
    address: SocketAddr,
}

impl Chats {
    async fn new(name: &'static str) -> Self {
        let chats = Self::without_relations(name).await;
        chats.follow_relations();
        chats
    }

    /// The host just started and did not hear from the core yet.
    async fn without_relations(name: &'static str) -> Self {
        Self::with(Hosts::new(name, Protocol::PiRpc, "fake-pi.mjs")).await
    }

    async fn with(hosts: Hosts) -> Self {
        let name = hosts.name();
        let folder = Folder::new(name);
        let journal = Arc::new(Journal::create(&folder.0.join("journal")).unwrap());
        let settings = Arc::new(SettingsFile::open(&folder.0.join("settings.json")).unwrap());
        let schema = Arc::new(Schema::pinned());
        // The search has connections of its own, so the history needs a file.
        let store = Arc::new(Store::open(&folder.0.join("history.sqlite")).unwrap());
        let agents = vec![hosts.agent()];
        let host = Host::new(agents, Extensions::default(), journal.clone(), schema, store.clone(), settings);
        let host = Arc::new(host);
        Self { hosts, folder, journal, store, host: host.clone(), address: serve(host).await }
    }

    fn follow_relations(&self) {
        let listens = self.host.clone();
        tokio::spawn(async move { listens.follow_helpers().await });
    }

    async fn post(&self, path: &str, body: &Value) -> String {
        ask(self.address, "POST", path, &body.to_string()).await
    }

    async fn start(&self, owner: Option<&Value>) -> Value {
        let owner = owner.map(|owner| &owner["terminal"]);
        let answer = self.post("/helpers", &json!({ "folder": self.folder.0, "agent": "fake", "owner": owner })).await;
        serde_json::from_str(&answer).unwrap_or_else(|_| panic!("{answer}"))
    }

    async fn close(&self, helper: &Value, asks: &Value) -> String {
        self.post("/helpers/closed", &json!({ "terminal": helper["terminal"], "owner": asks["terminal"] })).await
    }

    /// The sessions in one of the lists.
    async fn listed(&self, path: &str) -> Vec<Value> {
        listed(self.address, path).await
    }

    /// One turn of the fake Pi: a request, a thought, a call and an answer. Pi asks a question meanwhile.
    async fn work(&self, chat: &Value) {
        let session = &chat["session"];
        let params = json!({ "sessionId": session, "prompt": [{ "type": "text", "text": "Go" }] });
        let prompt = json!({ "jsonrpc": "2.0", "id": "go", "method": "session/prompt", "params": params });
        self.post("/agents/fake/messages", &prompt).await;
        let find = |matches: &dyn Fn(&Value) -> bool| {
            let of_chat = |message: &Value| message["params"]["sessionId"] == *session && matches(message);
            records(&self.journal).into_iter().map(|record| record["message"].clone()).find(of_chat)
        };
        let question = || find(&|message| message["method"] == "elicitation/create");
        until("the question", || question().is_some()).await;
        let accept = json!({ "action": "accept", "content": { "answer": true } });
        let answer = json!({ "jsonrpc": "2.0", "id": question().unwrap()["id"], "result": accept });
        self.post("/agents/fake/messages", &answer).await;
        until("the end", || find(&|message| message["params"]["update"]["stopReason"].is_string()).is_some()).await;
    }

    async fn conversation(&self, chat: &Value) -> Vec<Value> {
        conversation(self.address, chat).await
    }

    /// Another host with the same history, as after a restart.
    async fn next_host(&self) -> (Arc<Host>, SocketAddr) {
        self.next_host_with(self.store.clone()).await
    }

    async fn next_host_with(&self, store: Arc<Store>) -> (Arc<Host>, SocketAddr) {
        let folder = self.folder.0.join("next");
        let journal = Arc::new(Journal::create(&folder).unwrap());
        let settings = Arc::new(SettingsFile::open(&folder.join("settings.json")).unwrap());
        let (agents, schema) = (vec![self.hosts.agent()], Arc::new(Schema::pinned()));
        let host = Arc::new(Host::new(agents, Extensions::default(), journal, schema, store, settings));
        let listens = host.clone();
        tokio::spawn(async move { listens.follow_helpers().await });
        (host.clone(), serve(host).await)
    }

    fn follow(&self, chat: &Value, parent: &Value, with_user: bool) {
        let data = json!({ "parent": parent["terminal"], "followed": true, "with_user": with_user });
        let event = json!({ "terminal": chat["terminal"], "type": "follow", "data": data });
        self.hosts.tell(&json!({ "method": "event", "params": event }));
    }

    fn news(&self) -> usize {
        let is_news = |record: &Value| record["message"]["method"] == "_circus/helpers_changed";
        records(&self.journal).iter().filter(|record| is_news(record)).count()
    }

    async fn stop(&self) {
        ask(self.address, "POST", "/agents/fake/stop", "").await;
    }
}

async fn listed(address: SocketAddr, path: &str) -> Vec<Value> {
    let list: Vec<Value> = serde_json::from_str(&ask(address, "GET", path, "").await).unwrap();
    list.into_iter().map(|chat| chat["session"].clone()).collect()
}

/// The messages and steps that a window shows, without the places between them.
async fn conversation(address: SocketAddr, chat: &Value) -> Vec<Value> {
    let wanted = json!({ "session": chat["session"] }).to_string();
    let page = ask(address, "POST", "/agents/fake/history", &wanted).await;
    let mut updates = serde_json::from_str::<Value>(&page).unwrap()["updates"].as_array().unwrap().clone();
    updates.retain(|update| update["sessionUpdate"] != "cursor_update");
    updates
}

/// A replay can bring other times and more facts about a call.
fn texts(updates: &[Value]) -> Vec<(&str, &Value)> {
    ids(updates).into_iter().zip(updates.iter().map(|update| &update["content"])).collect()
}

fn ids(updates: &[Value]) -> Vec<&str> {
    let id = |update: &'_ Value| if update["messageId"].is_string() { "messageId" } else { "toolCallId" };
    updates.iter().map(|update| update[id(update)].as_str().unwrap()).collect()
}

fn is_there(chat: &Value) -> bool {
    Path::new(chat["terminal"].as_str().unwrap()).exists()
}

fn closed(answer: &str) -> Vec<Value> {
    let closed: Vec<Value> = serde_json::from_str(answer).unwrap_or_else(|_| panic!("{answer}"));
    closed.into_iter().map(|chat| chat["session"].clone()).collect()
}

#[tokio::test]
async fn a_helper_closes_with_all_helpers_under_it() {
    let chats = Chats::new("closing").await;
    let owner = chats.start(None).await;
    let helper = chats.start(Some(&owner)).await;
    let under = chats.start(Some(&helper)).await;
    let other = chats.start(Some(&owner)).await;
    let session = helper["session"].as_str().unwrap();
    let of = Conversation { agent: "fake", session };
    let page = || chats.store.page(of, None).unwrap();
    let entry = json!({ "id": "e1", "customType": "note" });
    chats.store.keep_entries(of, std::slice::from_ref(&entry)).unwrap();
    assert_eq!(page().entries, std::slice::from_ref(&entry));

    let news = chats.news();
    assert_eq!(closed(&chats.close(&helper, &owner).await), [helper["session"].clone(), under["session"].clone()]);
    assert_eq!([&owner, &helper, &under, &other].map(is_there), [true, false, false, true]);
    let mut left = chats.listed("/helpers").await;
    left.sort_by_key(Value::to_string);
    let mut expected = vec![owner["session"].clone(), other["session"].clone()];
    expected.sort_by_key(Value::to_string);
    assert_eq!(left, expected);
    let gone = chats.listed("/helpers/closed").await;
    assert_eq!(gone.len(), 2);
    assert!(gone.contains(&helper["session"]) && gone.contains(&under["session"]), "{gone:?}");
    assert_eq!(chats.news(), news + 2, "the windows ask for the lists again");

    let new = json!({ "agent": "fake", "session": session, "type": "note", "data": 1 });
    assert_eq!(chats.post("/entries", &new).await, "The chat is closed");
    assert_eq!(page().entries, std::slice::from_ref(&entry));

    // The user finds the session at its agent and opens it again.
    let params = json!({ "sessionId": session, "cwd": chats.folder.0, "mcpServers": [] });
    let resume = json!({ "jsonrpc": "2.0", "id": "again", "method": "session/resume", "params": params });
    chats.post("/agents/fake/messages", &resume).await;
    assert_eq!(chats.listed("/helpers/closed").await, [under["session"].clone()]);
    // Its terminal starts meanwhile. The end of the test removes the files that this start waits for.
    let answer = || {
        let is_answer = |record: &Value| record["message"]["id"] == "again" && record["direction"] == "from_agent";
        records(&chats.journal).into_iter().find(is_answer)
    };
    until("the session opens again", || answer().is_some()).await;
    let answer = answer().unwrap();
    assert!(answer["message"]["error"].is_null(), "{answer}");
    chats.stop().await;
}

#[tokio::test]
async fn a_closed_helper_keeps_its_history() {
    let chats = Chats::new("closing-history").await;
    chats.folder.write("keeps-sessions");
    let owner = chats.start(None).await;
    let helper = chats.start(Some(&owner)).await;
    let under = chats.start(Some(&helper)).await;
    chats.work(&helper).await;
    chats.work(&under).await;
    let before = [chats.conversation(&helper).await, chats.conversation(&under).await];
    assert_eq!(before.each_ref().map(Vec::len), [4, 4], "{before:#?}");

    assert_eq!(closed(&chats.close(&helper, &owner).await).len(), 2);
    let after = [chats.conversation(&helper).await, chats.conversation(&under).await];
    assert_eq!(after.each_ref().map(|told| texts(told)), before.each_ref().map(|told| texts(told)));

    // After a restart the history is there, and the chats stay away.
    let (_, next) = chats.next_host().await;
    assert_eq!([conversation(next, &helper).await, conversation(next, &under).await], after);
    let gone = listed(next, "/helpers/closed").await;
    assert!(gone.contains(&helper["session"]) && gone.contains(&under["session"]), "{gone:?}");
    assert_eq!(listed(next, "/helpers").await, [owner["session"].clone()]);

    // The agent tells its whole conversation again to the user who opens it.
    let from_start = json!({ "type": "start" });
    let folder = &chats.folder.0;
    let params = json!({ "sessionId": helper["session"], "cwd": folder, "mcpServers": [], "replayFrom": from_start });
    let resume = json!({ "jsonrpc": "2.0", "id": "again", "method": "session/resume", "params": params });
    chats.post("/agents/fake/messages", &resume).await;
    let is_answer = |record: &Value| record["message"]["id"] == "again" && record["message"]["result"].is_object();
    until("the replay", || records(&chats.journal).iter().any(is_answer)).await;
    assert_eq!(ids(&chats.conversation(&helper).await), ids(&before[0]));
    assert_eq!(chats.listed("/helpers/closed").await, [under["session"].clone()]);
    chats.stop().await;
}

/// A step with a picture, in the history of this chat.
fn step_with_picture() -> Item {
    let picture = json!({ "type": "image", "mimeType": "image/png", "data": "iVBORw0KGgo=" });
    let content = json!([{ "type": "content", "content": picture }]);
    let update = json!({ "sessionUpdate": "tool_call_update", "toolCallId": "look", "content": content });
    Item::new("toolCallId/look".to_owned(), &update, None)
}

impl Chats {
    fn of(chat: &Value) -> Conversation<'_> {
        Conversation { agent: "fake", session: chat["session"].as_str().unwrap() }
    }

    fn show_picture(&self, chat: &Value) {
        self.store.save(Self::of(chat), &[step_with_picture()]).unwrap();
    }

    fn has_picture(&self, chat: &Value) -> bool {
        self.store.find(Self::of(chat), "toolCallId/look").unwrap().unwrap() == step_with_picture()
    }
}

#[tokio::test]
async fn a_closed_helper_loses_the_pictures_of_its_steps() {
    let chats = Chats::new("closing-pictures").await;
    let owner = chats.start(None).await;
    let helper = chats.start(Some(&owner)).await;
    let asleep = chats.start(Some(&owner)).await;
    [&owner, &helper, &asleep].iter().for_each(|chat| chats.show_picture(chat));
    let params = json!({ "sessionId": asleep["session"] });
    let sleep = json!({ "jsonrpc": "2.0", "id": "sleep", "method": "session/close", "params": params });
    chats.post("/agents/fake/messages", &sleep).await;

    assert_eq!(closed(&chats.close(&helper, &owner).await).len(), 1);
    until("the picture goes", || !chats.has_picture(&helper)).await;
    assert!(chats.has_picture(&owner) && chats.has_picture(&asleep));
    chats.stop().await;
}

#[tokio::test]
async fn a_chat_that_a_window_closes_loses_the_pictures_of_its_steps() {
    let chats = Chats::new("closing-window").await;
    let [gone, open] = ["gone", "open"].map(|session| json!({ "agent": "fake", "session": session }));
    [&gone, &open].iter().for_each(|chat| chats.show_picture(chat));
    assert_eq!(chats.post("/chats/closed", &json!([gone])).await, "");
    until("the picture goes", || !chats.has_picture(&gone)).await;
    assert!(chats.has_picture(&open));
    chats.stop().await;
}

#[tokio::test]
async fn only_old_chats_without_a_row_and_a_terminal_lose_their_pictures() {
    let chats = Chats::new("closing-old").await;
    let works = chats.start(None).await;
    let [listed, old] = ["listed", "old"].map(|session| json!({ "session": session }));
    [&works, &listed, &old].iter().for_each(|chat| chats.show_picture(chat));
    let list = Arc::new(List::new(chats.folder.0.join("list.sqlite")));
    // No window brought its chats yet, so nobody knows which ones are closed.
    chats.host.empty_old_pictures(list.clone()).join().unwrap();
    assert!(chats.has_picture(&old));

    let row = json!({ "op": "add", "id": "a", "kind": "chat", "identity": r#"["","fake","listed"]"# });
    let operation = json!({ "id": "1", "name": "test", "changes": [row] });
    list.change(serde_json::from_value(operation).unwrap()).unwrap();
    chats.host.empty_old_pictures(list).join().unwrap();
    assert_eq!([&works, &listed, &old].map(|chat| chats.has_picture(chat)), [true, true, false]);
    chats.stop().await;
}

#[tokio::test]
async fn a_close_first_reads_what_no_host_heard() {
    let chats = Chats::with(Hosts::new("closing-unheard", Protocol::AcpV2, "fake-codex.mjs")).await;
    let owner = chats.start(None).await;
    let helper = chats.start(Some(&owner)).await;
    let params = json!({ "sessionId": helper["session"], "prompt": [{ "type": "text", "text": "alone" }] });
    let prompt = json!({ "jsonrpc": "2.0", "id": "go", "method": "session/prompt", "params": params });
    chats.post("/agents/fake/messages", &prompt).await;
    let is_answer = |record: &Value| record.to_string().contains("One ");
    until("the answer", || records(&chats.journal).iter().any(is_answer)).await;
    chats.host.leave_all().await;

    chats.folder.write("go-on");
    until("the end", || chats.folder.has("went-on")).await;
    // The first host still lives in this process and stores what it hears, so the next one gets a history of its own.
    let (next, address) = chats.next_host_with(empty_history()).await;
    let wanted = json!({ "terminal": helper["terminal"], "owner": owner["terminal"] }).to_string();
    assert_eq!(closed(&ask(address, "POST", "/helpers/closed", &wanted).await).len(), 1);

    let told = Value::from(conversation(address, &helper).await).to_string();
    assert!(told.contains("One two "), "{told}");
    next.leave_all().await;
    chats.stop().await;
}

#[tokio::test]
async fn search_finds_a_closed_chat_without_its_agent() {
    let chats = Chats::new("closing-search").await;
    let owner = chats.start(None).await;
    let helper = chats.start(Some(&owner)).await;
    let rename = json!({ "terminal": helper["terminal"], "title": "Look for a lamp" });
    chats.post("/titles", &rename).await;
    chats.work(&helper).await;
    chats.close(&helper, &owner).await;

    let told: Value = serde_json::from_str(&ask(chats.address, "GET", "/chats/closed", "").await).unwrap();
    assert!(told[0]["time"].as_str().unwrap().ends_with('Z'), "{told}");
    let owner = json!({ "agent": "fake", "session": owner["session"] });
    let expected = json!([{
        "agent": "fake",
        "session": helper["session"],
        "time": told[0]["time"],
        "title": "Look for a lamp",
        "folder": chats.folder.0,
        "owner": owner,
    }]);
    assert_eq!(told, expected);

    let starts = chats.hosts.starts();
    let wanted = json!({ "words": ["done"], "messages": true, "steps": false, "sessions": told, "limit": 5 });
    let found: Value = serde_json::from_str(&chats.post("/search", &wanted).await).unwrap();
    let last = chats.conversation(&helper).await.pop().unwrap();
    assert_eq!(found[0]["hits"][0]["id"], last["messageId"], "{found}");
    assert_eq!(chats.hosts.starts(), starts);
    assert!(!is_there(&helper));
    chats.stop().await;
}

#[tokio::test]
async fn a_deleted_chat_leaves_nothing_of_its_agent() {
    let chats = Chats::new("closing-deleted").await;
    let chat = chats.start(None).await;
    chats.work(&chat).await;
    assert_eq!(chats.conversation(&chat).await.len(), 4);
    let of_chat = json!({ "agent": "fake", "session": chat["session"] });
    let params = json!({ "sessionId": chat["session"] });
    let stop = json!({ "jsonrpc": "2.0", "id": "stop", "method": "session/close", "params": params });
    chats.post("/agents/fake/messages", &stop).await;
    let is_answer = |record: &Value| record["message"]["id"] == "stop" && record["message"]["result"].is_object();
    until("the agent ends", || records(&chats.journal).iter().any(is_answer)).await;
    // The last words that no host read.
    let transcript = chats.hosts.folder().join(chat["session"].as_str().unwrap());
    fs::write(&transcript, "words").unwrap();
    chats.post("/chats/closed", &json!([of_chat])).await;
    assert_eq!(chats.listed("/helpers/closed").await, [chat["session"].clone()]);

    let news = chats.news();
    let deletion = json!({ "agent": "fake", "session": chat["session"], "forks": [] });
    assert_eq!(chats.post("/chats/deleted", &deletion).await, "");
    assert_eq!(chats.conversation(&chat).await, [Value::Null; 0]);
    assert_eq!(chats.listed("/chats/closed").await, [Value::Null; 0]);
    assert_eq!(chats.news(), news + 1, "the windows ask for the lists again");
    let named = chat["session"].as_str().unwrap();
    let files = fs::read_dir(chats.hosts.folder()).unwrap().map(|file| file.unwrap().file_name());
    let left: Vec<_> = files.filter(|file| file.to_string_lossy().contains(named)).collect();
    assert!(left.is_empty(), "{left:?}");
    chats.stop().await;
}

/// The core kills an agent in the middle of its work, and the last words come after the close.
#[test]
fn late_words_of_a_closed_helper_go_to_its_history() {
    let store = empty_history();
    let of = Conversation { agent: "fake", session: "late" };
    let said = |id: &str| {
        let update = json!({ "sessionUpdate": "agent_message", "messageId": id, "content": [] });
        Item::new(format!("messageId/{id}"), &update, None)
    };
    store.save(of, &[said("1")]).unwrap();
    store.close(of, &About::default()).unwrap();
    store.save(of, &[said("2")]).unwrap();
    assert_eq!(ids(&store.page(of, None).unwrap().updates), ["1", "2"]);
}

#[tokio::test]
async fn a_helper_that_was_killed_can_still_be_closed() {
    let chats = Chats::new("closing-killed").await;
    let owner = chats.start(None).await;
    let helper = chats.start(Some(&owner)).await;
    kill_in_core(&helper);
    assert!(chats.listed("/helpers").await.contains(&helper["session"]), "its chat stays");
    assert_eq!(closed(&chats.close(&helper, &owner).await), [helper["session"].clone()]);
    assert!(!chats.listed("/helpers").await.contains(&helper["session"]));
    chats.stop().await;
}

#[tokio::test]
async fn a_close_waits_until_the_host_knows_who_talks_with_the_user() {
    let chats = Chats::without_relations("closing-early").await;
    let owner = chats.start(None).await;
    let helper = chats.start(Some(&owner)).await;
    let mut close = std::pin::pin!(chats.close(&helper, &owner));
    assert!(timeout(Duration::from_millis(300), &mut close).await.is_err());
    assert!(is_there(&helper));
    chats.follow_relations();
    assert_eq!(closed(&close.await), [helper["session"].clone()]);
    chats.stop().await;
}

#[tokio::test]
async fn an_agent_closes_only_its_own_helpers() {
    let chats = Chats::new("closing-refused").await;
    let owner = chats.start(None).await;
    let stranger = chats.start(None).await;
    let helper = chats.start(Some(&owner)).await;
    let under = chats.start(Some(&helper)).await;
    let all = [&owner, &stranger, &helper, &under];
    let refused = async |chat: &Value, asks: &Value| {
        let answer = chats.close(chat, asks).await;
        assert!(serde_json::from_str::<Value>(&answer).is_err(), "{answer}");
        assert_eq!(all.map(is_there), [true; 4], "{answer}");
        assert!(chats.listed("/helpers/closed").await.is_empty(), "{answer}");
    };
    refused(&helper, &stranger).await;
    refused(&under, &owner).await;
    refused(&owner, &stranger).await;
    refused(&owner, &owner).await;
    refused(&json!({ "terminal": "/no/terminal" }), &owner).await;

    // The user talks with the lower one.
    let news = chats.news();
    chats.follow(&under, &helper, true);
    until("the talk", || chats.news() == news + 1).await;
    refused(&under, &helper).await;
    refused(&helper, &owner).await;
    chats.stop().await;
}

#[tokio::test]
async fn an_agent_does_not_close_a_chat_that_it_only_claimed() {
    let hosts = Chats::new("closing-claimed").await;
    let owner = hosts.start(None).await;
    // As a window does it for the user.
    let params = json!({ "cwd": hosts.folder.0, "mcpServers": [] });
    let new = json!({ "jsonrpc": "2.0", "id": "new", "method": "session/new", "params": params });
    hosts.post("/agents/fake/messages", &new).await;
    let session = || {
        let records = records(&hosts.journal);
        let answer =
            records.iter().find(|record| record["message"]["id"] == "new" && record["message"]["result"].is_object());
        answer.map(|record| record["message"]["result"]["sessionId"].as_str().unwrap().to_owned())
    };
    until("the chat of the user", || session().is_some()).await;
    let start = hosts.hosts.folder().join(format!("{}.start", session().unwrap()));
    let terminal = || {
        serde_json::from_str::<Value>(&fs::read_to_string(&start).ok()?).ok()?["terminal"].as_str().map(str::to_owned)
    };
    until("its terminal", || terminal().is_some()).await;
    let chat = json!({ "terminal": terminal() });

    let news = hosts.news();
    hosts.follow(&chat, &owner, false);
    until("the claim", || hosts.news() == news + 1).await;
    let answer = hosts.close(&chat, &owner).await;
    assert!(serde_json::from_str::<Value>(&answer).is_err(), "{answer}");
    assert!(is_there(&chat));
    hosts.stop().await;
}

/// The core kills a keeper that takes too long to end, so the keeper cannot say why it is gone.
#[tokio::test]
async fn a_killed_keeper_is_an_end_only_if_its_terminal_ended() {
    for (name, state, start) in [
        ("silent-killed", None, "Exited"),
        ("silent-asleep", Some("asleep"), "Exited"),
        ("silent-crashed", Some("live"), "Lost the connection"),
    ] {
        let hosts = Hosts::new(name, Protocol::PiRpc, "fake-pi.mjs");
        let run = hosts.start(1).await;
        let folder = Folder::new(name);
        run.request(1, "session/new", json!({ "cwd": folder.0, "mcpServers": [] })).await;
        assert!(said(&run, start).is_none());
        // The keeper tells the core this only after its answer, and that would write the state of the terminal again.
        until("the core can start the keeper again", || hosts.recovers()).await;
        hosts.end_silently(state);
        run.wait_for(|record| {
            record["text"].as_str().is_some_and(|text| text.starts_with("Exited") || text.starts_with("Lost"))
        })
        .await;
        assert!(said(&run, start).is_some(), "{name}: {:#?}", run.records().last());
        run.agent.stop().await;
    }
}

fn said(run: &Run, start: &str) -> Option<Value> {
    run.records().into_iter().find(|record| record["text"].as_str().is_some_and(|text| text.starts_with(start)))
}

fn kill_in_core(chat: &Value) {
    let status = Command::new(common::hosts::CORE).args(["kill", chat["terminal"].as_str().unwrap()]).status().unwrap();
    assert!(status.success());
}
