//! The tasks of the agents and the steps of their work, through the requests of `circus tasks` and `circus todo`.

mod common;

use std::{net::SocketAddr, sync::Arc};

use agent_host::{
    agents::Protocol,
    clowns::{CLOWNS, Clowns},
    extensions::Extensions,
    history::Store,
    journal::Journal,
    list::List,
    routines::ROUTINES,
    schema::Schema,
    server::{self, Host},
    summaries::SettingsFile,
    tasks::{Linear, TASKS, Tasks},
    work::Work,
};
use serde_json::{Value, json};
use tokio::{
    net::TcpListener,
    time::{Duration, Instant, sleep},
};

use common::{
    exchange,
    hosts::{Folder, Hosts, PATIENCE, until},
    records,
};

/// The project `shop` with the chats that a test starts, and the private project `diary`.
struct Core {
    hosts: Hosts,
    folder: Folder,
    runs: Vec<Running>,
}

/// A host. The next one has the same files, as after a restart.
struct Running {
    host: Arc<Host>,
    list: Arc<List>,
    journal: Arc<Journal>,
    address: SocketAddr,
}

struct Agent {
    session: String,
    terminal: String,
}

impl Core {
    async fn start(name: &'static str) -> Self {
        let hosts = Hosts::new(name, Protocol::PiRpc, "fake-pi.mjs");
        let mut core = Self { hosts, folder: Folder::new(name), runs: Vec::new() };
        core.next_host().await;
        for (project, is_private) in [("shop", false), ("diary", true)] {
            let fields = json!({ "name": project, "private": is_private });
            core.change(&json!({ "op": "add", "id": project, "kind": "project", "fields": fields }));
        }
        core
    }

    async fn next_host(&mut self) {
        if let Some(last) = self.runs.last() {
            last.host.leave_all().await;
        }
        let file = |name: &str| self.folder.0.join(name);
        let journal = Arc::new(Journal::create(&file(&format!("journal-{}", self.runs.len()))).unwrap());
        let settings = Arc::new(SettingsFile::open(&file("settings.json")).unwrap());
        let store = Arc::new(Store::open(&file("history.sqlite")).unwrap());
        let list = Arc::new(List::new(file("list.sqlite")));
        let work = Arc::new(Work::new(file("work.sqlite"), &[TASKS, CLOWNS, ROUTINES], journal.clone()));
        let agent = self.hosts.agent();
        let tasks = Arc::new(Tasks::new(
            work.clone(),
            list.clone(),
            store.clone(),
            agent.keepers.clone(),
            Arc::new(Clowns::new(work, file("clowns"))),
            Linear::new(file("no-linear")),
        ));
        tokio::spawn(tasks.clone().follow());
        let schema = Arc::new(Schema::pinned());
        let agent = agent.with_tasks(tasks.clone());
        let host = Arc::new(Host::new(vec![agent], Extensions::default(), journal.clone(), schema, store, settings));
        let router = server::router(host.clone()).merge(server::tasks::router(tasks));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, server::service(router)).await });
        self.runs.push(Running { host, list, journal, address });
    }

    fn now(&self) -> &Running {
        self.runs.last().unwrap()
    }

    fn change(&self, change: &Value) {
        let operation = json!({ "id": uuid::Uuid::now_v7().to_string(), "name": "test", "changes": [change] });
        self.now().list.change(serde_json::from_value(operation).unwrap()).unwrap();
    }

    fn set_archived(&self, name: &str, is_archived: bool) {
        self.change(&json!({ "op": "set", "id": name, "fields": { "parked": is_archived } }));
    }

    /// The status line of a refusal and its body, or the answer.
    async fn send(&self, method: &str, path: &str, body: &str) -> Result<Value, (u16, String)> {
        let answer = exchange(self.now().address, method, path, "", body).await;
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        if status == 200 { Ok(serde_json::from_str(body).unwrap_or_default()) } else { Err((status, body.to_owned())) }
    }

    async fn open(&self, owner: Option<&Agent>) -> Agent {
        let wanted = json!({ "folder": self.folder.0, "agent": "fake", "owner": owner.map(|owner| &owner.terminal) });
        let chat = self.send("POST", "/helpers", &wanted.to_string()).await.unwrap();
        let text = |name: &str| chat[name].as_str().unwrap().to_owned();
        Agent { session: text("session"), terminal: text("terminal") }
    }

    /// A chat of the user in the list. Its row has its name as the ID.
    async fn chat(&self, name: &str, project: &str) -> Agent {
        let agent = self.open(None).await;
        self.change(&json!({
            "op": "add", "id": name, "kind": "chat", "parent": project, "identity": identity(&agent.session),
            "fields": { "name": name },
        }));
        agent
    }

    async fn ask(&self, agent: &Agent, path: &str, mut request: Value) -> Result<Value, (u16, String)> {
        request["terminal"] = json!(agent.terminal);
        self.send("POST", path, &request.to_string()).await
    }

    async fn add(&self, agent: &Agent, task: Value) -> Value {
        self.ask(agent, "/tasks/new", json!({ "wanted": task })).await.unwrap()
    }

    async fn edit(&self, agent: &Agent, number: &str, edit: Value) -> Result<Value, (u16, String)> {
        self.ask(agent, "/tasks/edit", json!({ "number": number, "wanted": edit })).await
    }

    async fn edit_all(&self, agent: &Agent, numbers: &[&str], edit: Value) -> Result<Value, (u16, String)> {
        self.ask(agent, "/tasks/edit-all", json!({ "numbers": numbers, "wanted": edit })).await
    }

    async fn milestone(&self, agent: &Agent, what: &str, request: Value) -> Result<Value, (u16, String)> {
        self.ask(agent, &format!("/tasks/milestones/{what}"), request).await
    }

    /// The names of the milestones, with the done and all tasks.
    async fn milestones(&self, agent: &Agent) -> Vec<String> {
        let found = self.ask(agent, "/tasks/milestones", json!({})).await.unwrap();
        let line = |one: &Value| format!("{} {}/{}", one["name"].as_str().unwrap(), one["tasks"][0], one["tasks"][1]);
        found["milestones"].as_array().unwrap().iter().map(line).collect()
    }

    async fn take(&self, agent: &Agent, number: &str) -> Result<Value, (u16, String)> {
        self.ask(agent, "/tasks/take", json!({ "number": number })).await
    }

    async fn own(&self, agent: &Agent) -> Value {
        self.ask(agent, "/tasks/own", json!({})).await.unwrap()
    }

    /// The texts and states of the steps.
    async fn todo(&self, agent: &Agent, wanted: Value) -> Vec<String> {
        steps(&self.ask(agent, "/todo", json!({ "wanted": wanted })).await.unwrap()["steps"])
    }

    /// The numbers of the found tasks.
    async fn find(&self, agent: &Agent, filter: Value) -> Vec<String> {
        let found = self.ask(agent, "/tasks/find", json!({ "wanted": filter })).await.unwrap();
        numbers(&found["tasks"])
    }

    /// As a window reads it: the status and the name of the chat.
    async fn task(&self, number: &str) -> (String, Option<String>) {
        let task = self.send("GET", &format!("/tasks/{number}"), "").await.unwrap();
        (task["status"].as_str().unwrap().to_owned(), task["chat"]["name"].as_str().map(str::to_owned))
    }

    async fn until_task(&self, number: &str, expected: (&str, Option<&str>)) {
        let expected = (expected.0.to_owned(), expected.1.map(str::to_owned));
        let start = Instant::now();
        while self.task(number).await != expected {
            assert!(start.elapsed() < PATIENCE, "{:?} is not {expected:?}", self.task(number).await);
            sleep(Duration::from_millis(20)).await;
        }
    }

    async fn message(&self, message: Value) {
        exchange(self.now().address, "POST", "/agents/fake/messages", "", &message.to_string()).await;
    }

    async fn resume(&self, agent: &Agent) {
        let params = json!({ "sessionId": agent.session, "cwd": self.folder.0, "mcpServers": [] });
        self.message(json!({ "jsonrpc": "2.0", "id": "resume", "method": "session/resume", "params": params })).await;
        let is_answer = |record: &Value| {
            record["direction"] == "from_agent"
                && record["message"]["id"] == "resume"
                && record["message"]["result"].is_object()
        };
        until("the open session", || records(&self.now().journal).iter().any(is_answer)).await;
    }

    async fn prompt(&self, agent: &Agent, text: &str) {
        let params = json!({ "sessionId": agent.session, "prompt": [{ "type": "text", "text": text }] });
        self.message(json!({ "jsonrpc": "2.0", "id": text, "method": "session/prompt", "params": params })).await;
    }

    /// Says a text without work, and returns the message as a window gets it.
    async fn say(&self, agent: &Agent, text: &str) -> Value {
        self.prompt(agent, text).await;
        let said = || {
            let updates = self.updates(agent).into_iter();
            updates.filter(|update| update["sessionUpdate"] == "user_message").find(|update| {
                let said = update["content"][0]["text"].as_str();
                said.is_some_and(|said| said.starts_with(text))
            })
        };
        until("the message", || said().is_some()).await;
        self.until_state(agent, "idle").await;
        said().unwrap()
    }

    async fn compact(&self, agent: &Agent, command: &str, status: &str) {
        let is_end = |update: &Value| update["sessionUpdate"] == "compaction_update" && update["status"] == status;
        let count = || self.updates(agent).iter().filter(|update| is_end(update)).count();
        let before = count();
        self.prompt(agent, command).await;
        until(command, || count() > before).await;
        self.until_state(agent, "idle").await;
    }

    async fn until_state(&self, agent: &Agent, state: &str) {
        let last = || self.updates(agent).into_iter().rfind(|update| update["sessionUpdate"] == "state_update");
        until(state, || last().is_some_and(|update| update["state"] == state)).await;
    }

    /// What the agent told in this host.
    fn updates(&self, agent: &Agent) -> Vec<Value> {
        let messages = records(&self.now().journal).into_iter().map(|record| record["message"].clone());
        let own = messages.filter(|message| message["params"]["sessionId"] == agent.session.as_str());
        own.map(|message| message["params"]["update"].clone()).filter(|update| !update.is_null()).collect()
    }

    /// The messages that the program of the agent got from this host with its task.
    fn given_tasks(&self) -> Vec<String> {
        let sent = records(&self.now().journal).into_iter().filter(|record| record["direction"] == "to_agent");
        let texts = sent.filter_map(|record| record["native"]["message"].as_str().map(str::to_owned));
        texts.filter(|text| text.contains("<circus from=\"Task\">")).collect()
    }

    /// The agent ends by itself with an error, in the middle of its work.
    async fn crash(&self, agent: &Agent) {
        self.begin(agent).await;
        self.reply(agent, "decline").await;
    }

    /// The agent works until its question has an answer.
    async fn begin(&self, agent: &Agent) {
        self.prompt(agent, "Go").await;
        until("the question", || self.question(agent).is_some()).await;
    }

    fn question(&self, agent: &Agent) -> Option<Value> {
        let of_chat = |message: &Value| {
            message["method"] == "elicitation/create" && message["params"]["sessionId"] == agent.session.as_str()
        };
        records(&self.now().journal).into_iter().map(|record| record["message"].clone()).find(of_chat)
    }

    async fn reply(&self, agent: &Agent, action: &str) {
        let content = json!({ "action": action, "content": { "answer": true } });
        let id = &self.question(agent).unwrap()["id"];
        self.message(json!({ "jsonrpc": "2.0", "id": id, "result": content })).await;
    }

    /// What the window reads of the task: whether helpers used it, the input, the tokens from the cache, the output and
    /// the cost.
    async fn usage(&self, number: &str) -> Vec<(bool, u64, u64, u64, f64)> {
        let spent = self.send("GET", &format!("/tasks/{number}"), "").await.unwrap()["spent"].take();
        let count = |used: &Value, name: &str| used[name].as_u64().unwrap();
        let line = |used: &Value| {
            let cost = used["cost"].as_f64().unwrap();
            (used["is_helper"] == true, count(used, "input"), count(used, "cached"), count(used, "output"), cost)
        };
        spent["usage"].as_array().unwrap().iter().map(line).collect()
    }

    /// The journal has the end of a turn a moment before the task has its usage.
    async fn until_usage(&self, number: &str, wanted: &[(bool, u64, u64, u64, f64)]) {
        let mut last = Vec::new();
        for _ in 0..500 {
            last = self.usage(number).await;
            if last == wanted {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(last, wanted);
    }

    async fn stop(&self) {
        exchange(self.now().address, "POST", "/agents/fake/stop", "", "").await;
    }
}

fn identity(session: &str) -> String {
    json!(["", "fake", session]).to_string()
}

fn numbers(tasks: &Value) -> Vec<String> {
    tasks.as_array().unwrap().iter().map(|task| task["number"].as_str().unwrap().to_owned()).collect()
}

fn steps(steps: &Value) -> Vec<String> {
    let line = |step: &Value| format!("{} {}", step["text"].as_str().unwrap(), step["state"].as_str().unwrap());
    steps.as_array().unwrap().iter().map(line).collect()
}

const WORKING: &str = "working";

#[tokio::test]
async fn a_task_has_one_chat_and_a_chat_has_one_task() {
    let core = Core::start("tasks-one").await;
    let (pay, cart) = (core.chat("Pay", "shop").await, core.chat("Cart", "shop").await);
    let number = |task: Value| task["number"].as_str().unwrap().to_owned();
    let first = number(core.add(&pay, json!({ "title": "Card numbers" })).await);
    let second = number(core.add(&pay, json!({ "title": "Receipts" })).await);
    assert_eq!((first.as_str(), second.as_str()), ("SHO-1", "SHO-2"));

    assert_eq!(core.take(&pay, &first).await.unwrap()["is_yours"], true);
    assert_eq!(core.task(&first).await, (WORKING.to_owned(), Some("Pay".to_owned())));
    let (status, message) = core.take(&cart, &first).await.unwrap_err();
    assert_eq!(status, 409);
    assert!(message.contains("Pay"), "{message}");
    let (status, message) = core.take(&pay, &second).await.unwrap_err();
    assert_eq!(status, 400);
    assert!(message.contains(&first), "{message}");

    core.ask(&pay, "/tasks/leave", json!({})).await.unwrap();
    core.take(&cart, &first).await.unwrap();
    core.take(&pay, &second).await.unwrap();
    assert_eq!(core.take(&cart, "SHO-9").await.unwrap_err().0, 404);
    core.stop().await;
}

#[tokio::test]
async fn only_its_agent_finishes_a_task_in_work_and_only_with_a_verification() {
    let core = Core::start("tasks-end").await;
    let (pay, cart) = (core.chat("Pay", "shop").await, core.chat("Cart", "shop").await);
    core.add(&pay, json!({ "title": "Card numbers" })).await;
    core.take(&pay, "SHO-1").await.unwrap();

    core.edit(&cart, "SHO-1", json!({ "status": "done" })).await.unwrap_err();
    core.ask(&cart, "/tasks/end", json!({ "as": "done", "verification": "I saw it" })).await.unwrap_err();
    core.ask(&pay, "/tasks/end", json!({ "as": "done" })).await.unwrap_err();
    core.ask(&pay, "/tasks/end", json!({ "as": "done", "verification": "  " })).await.unwrap_err();
    assert_eq!(core.task("SHO-1").await.0, WORKING);

    let done = core.ask(&pay, "/tasks/end", json!({ "as": "done", "verification": "All tests pass" })).await.unwrap();
    assert_eq!((&done["status"], &done["verification"]), (&json!("done"), &json!("All tests pass")));
    assert_eq!((&done["chat"], &done["ended_by"]), (&Value::Null, &json!("Pay")));
    core.take(&cart, "SHO-1").await.unwrap_err();

    // Someone opens it again. The next agent cancels it, and this needs a reason.
    core.edit(&cart, "SHO-1", json!({ "status": "next" })).await.unwrap();
    core.take(&cart, "SHO-1").await.unwrap();
    core.ask(&cart, "/tasks/end", json!({ "as": "canceled", "reason": "" })).await.unwrap_err();
    core.ask(&cart, "/tasks/end", json!({ "as": "canceled", "reason": "Nobody pays" })).await.unwrap();
    assert_eq!(core.task("SHO-1").await, ("canceled".to_owned(), None));
    core.stop().await;
}

#[tokio::test]
async fn a_task_that_nobody_works_on_gets_each_status_without_a_chat() {
    let core = Core::start("tasks-status").await;
    let (pay, cart) = (core.chat("Pay", "shop").await, core.chat("Cart", "shop").await);
    for title in ["Card numbers", "Receipts", "Refunds"] {
        core.add(&pay, json!({ "title": title })).await;
    }
    let canceled = json!({ "status": "canceled", "because": "Nobody pays" });
    let done = json!({ "status": "done", "verification": "I saw it" });

    core.edit(&cart, "SHO-1", json!({ "status": "canceled" })).await.unwrap_err();
    let task = core.edit(&cart, "SHO-1", canceled.clone()).await.unwrap();
    assert_eq!((&task["status"], &task["ended_by"]), (&json!("canceled"), &json!("Cart")));
    let log = task["log"].as_array().unwrap();
    assert_eq!(log.len(), 2, "one line for the end: {log:?}");
    assert!(log[1]["text"].as_str().unwrap().contains("Nobody pays"), "{log:?}");

    // From one end to the other, and open again.
    core.edit(&cart, "SHO-1", json!({ "status": "done" })).await.unwrap_err();
    assert_eq!(core.edit(&cart, "SHO-1", done.clone()).await.unwrap()["status"], "done");
    assert_eq!(core.edit(&cart, "SHO-1", canceled.clone()).await.unwrap()["status"], "canceled");
    let task = core.edit(&cart, "SHO-1", json!({ "status": "backlog" })).await.unwrap();
    assert_eq!((&task["status"], &task["ended_by"]), (&json!("backlog"), &Value::Null));

    // The work of another chat stays, and then none of the tasks changes.
    core.take(&pay, "SHO-2").await.unwrap();
    for status in [&canceled, &done, &json!({ "status": "next" })] {
        let (_, message) = core.edit(&cart, "SHO-2", status.clone()).await.unwrap_err();
        assert!(message.contains("Pay"), "{message}");
    }
    core.edit_all(&cart, &["SHO-3", "SHO-2"], canceled.clone()).await.unwrap_err();
    assert_eq!(core.task("SHO-3").await, ("next".to_owned(), None));

    // Its own agent can change it in the same way, and is free for the next task.
    core.edit(&pay, "SHO-2", json!({ "status": "backlog" })).await.unwrap();
    assert_eq!(core.task("SHO-2").await, ("backlog".to_owned(), None));
    core.take(&pay, "SHO-2").await.unwrap();
    core.edit_all(&pay, &["SHO-3", "SHO-2"], canceled).await.unwrap();
    assert_eq!(core.task("SHO-2").await, ("canceled".to_owned(), None));
    core.take(&pay, "SHO-1").await.unwrap();
    core.edit(&pay, "SHO-1", json!({ "status": "working" })).await.unwrap();

    core.ask(&pay, "/tasks/new", json!({ "wanted": { "title": "Old", "status": "done" } })).await.unwrap_err();
    core.stop().await;
}

#[tokio::test]
async fn a_text_changes_only_with_the_version_that_the_agent_read() {
    let core = Core::start("tasks-text").await;
    let (pay, cart) = (core.chat("Pay", "shop").await, core.chat("Cart", "shop").await);
    let read = core.add(&pay, json!({ "title": "Card numbers", "state": "Begun" })).await["version"].clone();

    core.edit(&pay, "SHO-1", json!({ "state": "Half", "version": read })).await.unwrap();
    let late = core.edit(&cart, "SHO-1", json!({ "state": "Mine", "version": read })).await.unwrap_err();
    assert_eq!(late.0, 409);
    assert_eq!(core.edit(&cart, "SHO-1", json!({ "state": "Mine" })).await.unwrap_err().0, 400);
    // Another field and an empty text need no version, and nothing is lost by an addition.
    core.edit(&cart, "SHO-1", json!({ "priority": "urgent", "findings": "Slow" })).await.unwrap();
    let task = core.edit(&cart, "SHO-1", json!({ "state": "And more", "append": true })).await.unwrap();
    assert_eq!((&task["state"], &task["findings"]), (&json!("Half\nAnd more"), &json!("Slow")));

    core.edit(&cart, "SHO-1", json!({ "title": "New", "state": "Mine", "version": read })).await.unwrap_err();
    let task = core.ask(&pay, "/tasks/read", json!({ "number": "sho-1" })).await.unwrap();
    assert_eq!((&task["title"], &task["priority"]), (&json!("Card numbers"), &json!("urgent")));
    core.stop().await;
}

#[tokio::test]
async fn state_takes_no_steps() {
    const OLD: &str = "Current: tests\n[x] Build\n[ ] Test";
    let core = Core::start("tasks-state-steps").await;
    let pay = core.chat("Pay", "shop").await;
    core.ask(&pay, "/tasks/new", json!({ "wanted": { "title": "Refunds", "state": OLD } })).await.unwrap_err();
    core.add(&pay, json!({ "title": "Card numbers", "state": "Begun" })).await;
    core.take(&pay, "SHO-1").await.unwrap();

    let steps = json!({ "state": OLD, "append": true });
    let (status, message) = core.edit(&pay, "SHO-1", steps.clone()).await.unwrap_err();
    assert_eq!(status, 400);
    assert!(message.contains("[x] Build") && message.contains("circus todo add"), "{message}");
    let facts = json!({ "state": "Clean up:\n- /tmp/shop", "findings": "[ ] is a box", "append": true });
    let task = core.edit(&pay, "SHO-1", facts).await.unwrap();
    assert_eq!(task["state"], "Begun\nClean up:\n- /tmp/shop");

    // A finished task keeps its form, and an old State does not stop a change of the rest.
    core.ask(&pay, "/tasks/end", json!({ "as": "done", "verification": "I saw it" })).await.unwrap();
    core.edit(&pay, "SHO-1", steps).await.unwrap();
    core.edit(&pay, "SHO-1", json!({ "status": "next" })).await.unwrap();
    core.edit(&pay, "SHO-1", json!({ "findings": "Slow", "append": true })).await.unwrap();
    let task = core.edit(&pay, "SHO-1", json!({ "state": "Next: the bank", "append": true })).await.unwrap();
    assert!(task["state"].as_str().unwrap().ends_with("[ ] Test\nNext: the bank"), "{task}");
    core.stop().await;
}

#[tokio::test]
async fn the_steps_of_a_chat_move_into_the_task_that_it_takes() {
    let core = Core::start("tasks-steps").await;
    let (pay, cart) = (core.chat("Pay", "shop").await, core.chat("Cart", "shop").await);
    core.todo(&pay, json!({ "do": "add", "texts": ["Look", "Build", "Test"] })).await;
    core.todo(&pay, json!({ "do": "start", "step": 1 })).await;
    core.todo(&pay, json!({ "do": "done", "steps": [1] })).await;
    core.todo(&pay, json!({ "do": "start", "step": 2 })).await;
    let steps_now = core.todo(&pay, json!({ "do": "start", "step": 3 })).await;
    assert_eq!(steps_now, ["Look done", "Build next", "Test now"], "one step at a time");
    core.ask(&pay, "/todo", json!({ "wanted": { "do": "start", "step": 4 } })).await.unwrap_err();
    core.ask(&pay, "/todo", json!({ "wanted": { "do": "add", "texts": [" "] } })).await.unwrap_err();

    core.add(&cart, json!({ "title": "Card numbers" })).await;
    core.take(&cart, "SHO-1").await.unwrap();
    core.todo(&cart, json!({ "do": "add", "texts": ["Ask the bank"] })).await;
    core.todo(&cart, json!({ "do": "start", "step": 1 })).await;
    core.ask(&cart, "/tasks/leave", json!({})).await.unwrap();
    assert!(core.todo(&cart, Value::Null).await.is_empty(), "they stay with the task");

    let all = ["Ask the bank next", "Look done", "Build next", "Test now"];
    assert_eq!(steps(&core.take(&pay, "SHO-1").await.unwrap()["todo"]), all);
    assert_eq!(core.todo(&pay, Value::Null).await, all);
    let left = core.todo(&pay, json!({ "do": "remove", "steps": [1, 3] })).await;
    assert_eq!(left, ["Look done", "Test now"]);
    core.todo(&pay, json!({ "do": "edit", "step": 2, "text": "Test all" })).await;
    let added = core.todo(&pay, json!({ "do": "add", "texts": ["Write"], "after": 1 })).await;
    assert_eq!(added, ["Look done", "Write next", "Test all now"]);
    assert_eq!(core.todo(&pay, json!({ "do": "undone", "steps": [1] })).await[0], "Look next");
    assert!(core.todo(&pay, json!({ "do": "done_all" })).await.iter().all(|step| step.ends_with("done")));

    let window = core.send("GET", &format!("/todo?agent=fake&session={}", pay.session), "").await.unwrap();
    assert_eq!(steps(&window["task"]["todo"]).len(), 3);
    core.stop().await;
}

#[tokio::test]
async fn finished_steps_go_when_new_work_begins_and_the_log_keeps_them() {
    let core = Core::start("tasks-clear").await;
    let pay = core.chat("Pay", "shop").await;
    let add = async |text: &str| core.todo(&pay, json!({ "do": "add", "texts": [text] })).await;
    let all_done = async || core.todo(&pay, json!({ "do": "done_all" })).await;
    let cleared = async || {
        let task = core.ask(&pay, "/tasks/read", json!({ "number": "SHO-1" })).await.unwrap();
        let log = task["log"].as_array().unwrap().iter().map(|line| line["text"].as_str().unwrap().to_owned());
        log.filter(|text| text.contains("steps")).collect::<Vec<_>>()
    };
    add("Plan").await;
    all_done().await;
    assert_eq!(add("Look").await, ["Look next"]);

    core.add(&pay, json!({ "title": "Card numbers" })).await;
    core.take(&pay, "SHO-1").await.unwrap();
    add("Build").await;
    core.todo(&pay, json!({ "do": "done", "steps": [1] })).await;
    assert_eq!(add("Test").await, ["Look done", "Build next", "Test next"], "open steps keep the finished ones");
    assert_eq!(core.todo(&pay, json!({ "do": "clear" })).await, ["Build next", "Test next"]);
    core.todo(&pay, json!({ "do": "clear" })).await;
    all_done().await;
    core.ask(&pay, "/todo", json!({ "wanted": { "do": "add", "texts": [" "] } })).await.unwrap_err();
    assert_eq!(core.todo(&pay, json!({ "do": "add", "texts": ["Ship"], "after": 1 })).await, ["Ship next"]);
    assert_eq!(cleared().await, ["Cleared finished steps: Look", "Cleared finished steps: Build; Test"]);
    core.stop().await;
}

#[tokio::test]
async fn a_task_is_free_while_its_chat_is_in_the_archive() {
    let core = Core::start("tasks-archive").await;
    let (pay, cart) = (core.chat("Pay", "shop").await, core.chat("Cart", "shop").await);
    core.add(&pay, json!({ "title": "Card numbers", "state": "Half" })).await;
    core.take(&pay, "SHO-1").await.unwrap();
    core.todo(&pay, json!({ "do": "add", "texts": ["Test"] })).await;

    core.set_archived("Pay", true);
    core.until_task("SHO-1", ("next", None)).await;
    core.todo(&pay, json!({ "do": "add", "texts": ["Write"] })).await;
    // Nobody took it, so it goes back, and the steps from meanwhile go with it.
    core.set_archived("Pay", false);
    core.until_task("SHO-1", (WORKING, Some("Pay"))).await;
    let all = ["Test next", "Write next"];
    assert_eq!(core.todo(&pay, Value::Null).await, all);

    core.set_archived("Pay", true);
    core.until_task("SHO-1", ("next", None)).await;
    let task = core.take(&cart, "SHO-1").await.unwrap();
    assert_eq!(task["state"], "Half");
    assert_eq!(steps(&task["todo"]), all);
    core.set_archived("Pay", false);
    let own = core.own(&pay).await;
    assert_eq!((&own["task"], &own["former"]["chat"]["name"]), (&Value::Null, &json!("Cart")));

    core.change(&json!({ "op": "remove", "id": "Cart" }));
    core.until_task("SHO-1", ("next", None)).await;
    // Another one had it meanwhile, so the first one has to take it again.
    assert_eq!(core.own(&pay).await["task"], Value::Null);
    core.resume(&pay).await;
    sleep(Duration::from_millis(500)).await;
    assert_eq!(core.task("SHO-1").await, ("next".to_owned(), None));
    core.stop().await;
}

#[tokio::test]
async fn a_task_is_free_after_a_crash_and_returns_with_the_agent() {
    let core = Core::start("tasks-crash").await;
    let pay = core.chat("Pay", "shop").await;
    core.add(&pay, json!({ "title": "Card numbers" })).await;
    core.take(&pay, "SHO-1").await.unwrap();

    core.crash(&pay).await;
    core.until_task("SHO-1", ("next", None)).await;
    core.resume(&pay).await;
    core.until_task("SHO-1", (WORKING, Some("Pay"))).await;
    core.stop().await;
}

#[tokio::test]
async fn a_chat_that_sleeps_and_one_with_a_new_session_keep_their_tasks() {
    let mut core = Core::start("tasks-sleep").await;
    let (pay, cart) = (core.chat("Pay", "shop").await, core.chat("Cart", "shop").await);
    for (agent, number) in [(&pay, "SHO-1"), (&cart, "SHO-2")] {
        core.add(agent, json!({ "title": "Something" })).await;
        core.take(agent, number).await.unwrap();
    }
    // The session after a `/clear`. It has a step before the list knows it.
    let cleared = core.open(None).await;
    core.todo(&cleared, json!({ "do": "add", "texts": ["Go on"] })).await;
    let close = json!({ "jsonrpc": "2.0", "id": 9, "method": "session/close", "params": { "sessionId": pay.session } });
    let files = core.hosts.files();
    core.message(close).await;
    until("the end of the agent", || core.hosts.files() < files).await;
    core.change(&json!({ "op": "set", "id": "Cart", "identity": identity(&cleared.session) }));
    sleep(Duration::from_millis(500)).await;
    assert_eq!(core.task("SHO-1").await, (WORKING.to_owned(), Some("Pay".to_owned())));
    assert_eq!(core.task("SHO-2").await, (WORKING.to_owned(), Some("Cart".to_owned())));
    let window = core.send("GET", &format!("/todo?agent=fake&session={}", cleared.session), "").await.unwrap();
    assert_eq!(
        (&window["task"]["number"], steps(&window["task"]["todo"])),
        (&json!("SHO-2"), vec!["Go on next".into()])
    );

    core.next_host().await;
    sleep(Duration::from_millis(500)).await;
    assert_eq!(core.task("SHO-1").await, (WORKING.to_owned(), Some("Pay".to_owned())));
    assert_eq!(core.task("SHO-2").await, (WORKING.to_owned(), Some("Cart".to_owned())));
    core.stop().await;
}

#[tokio::test]
async fn a_task_is_free_if_the_new_session_of_its_chat_took_another_one() {
    let core = Core::start("tasks-moved").await;
    let pay = core.chat("Pay", "shop").await;
    core.add(&pay, json!({ "title": "Card numbers" })).await;
    core.take(&pay, "SHO-1").await.unwrap();
    let cleared = core.open(None).await;
    core.add(&pay, json!({ "title": "Receipts" })).await;
    core.take(&cleared, "SHO-2").await.unwrap();

    core.change(&json!({ "op": "set", "id": "Pay", "identity": identity(&cleared.session) }));
    core.until_task("SHO-1", ("next", None)).await;
    core.until_task("SHO-2", (WORKING, Some("Pay"))).await;
    // The old one does not come back by itself.
    core.ask(&cleared, "/tasks/leave", json!({})).await.unwrap();
    assert_eq!(core.own(&cleared).await["task"], Value::Null);
    assert_eq!(core.task("SHO-1").await, ("next".to_owned(), None));
    core.stop().await;
}

#[tokio::test]
async fn a_running_agent_knows_its_task_after_a_restart_of_the_host() {
    let mut core = Core::start("tasks-restart").await;
    let pay = core.chat("Pay", "shop").await;
    core.add(&pay, json!({ "title": "Card numbers", "state": "Half" })).await;
    core.take(&pay, "SHO-1").await.unwrap();
    core.todo(&pay, json!({ "do": "add", "texts": ["Test"] })).await;

    core.next_host().await;
    let own = core.own(&pay).await;
    assert_eq!((&own["task"]["number"], &own["task"]["state"]), (&json!("SHO-1"), &json!("Half")));
    assert_eq!(steps(&own["task"]["todo"]), ["Test next"]);
    // A chat that the user deletes while no host runs.
    core.change(&json!({ "op": "remove", "id": "Pay" }));
    core.next_host().await;
    core.until_task("SHO-1", ("next", None)).await;
    core.resume(&pay).await;
    core.stop().await;
}

#[tokio::test]
async fn a_helper_reads_the_task_of_its_owner_and_can_take_another_one() {
    let core = Core::start("tasks-helper").await;
    let pay = core.chat("Pay", "shop").await;
    let helper = core.open(Some(&pay)).await;
    core.add(&pay, json!({ "title": "Card numbers" })).await;
    core.take(&pay, "SHO-1").await.unwrap();
    core.take(&helper, "SHO-1").await.unwrap_err();

    let own = core.own(&helper).await;
    assert_eq!((&own["is_helper"], &own["task"]["number"]), (&json!(true), &json!("SHO-1")));
    core.ask(&helper, "/tasks/end", json!({ "as": "done", "verification": "It works" })).await.unwrap_err();
    // Its steps are its own.
    core.todo(&helper, json!({ "do": "add", "texts": ["Read"] })).await;
    assert!(core.todo(&pay, Value::Null).await.is_empty());

    core.add(&pay, json!({ "title": "Receipts" })).await;
    core.take(&helper, "SHO-2").await.unwrap();
    assert_eq!(core.own(&helper).await["task"]["number"], json!("SHO-2"));
    assert_eq!(core.own(&pay).await["task"]["number"], json!("SHO-1"));
    core.ask(&helper, "/tasks/end", json!({ "as": "done", "verification": "It works" })).await.unwrap();
    assert_eq!(core.own(&helper).await["task"]["number"], json!("SHO-1"), "it reads the one of its owner again");
    core.stop().await;
}

#[tokio::test]
async fn an_agent_finds_the_tasks_that_it_can_see() {
    let core = Core::start("tasks-find").await;
    let (pay, diary) = (core.chat("Pay", "shop").await, core.chat("Notes", "diary").await);
    core.add(&pay, json!({ "title": "Card numbers", "priority": "low", "description": "The bank wants Tokens" })).await;
    core.milestone(&pay, "new", json!({ "wanted": { "name": "Beta" } })).await.unwrap();
    core.add(&pay, json!({
        "title": "Receipts", "priority": "high", "label": ["Print", "print"], "milestone": "Beta", "blocked_by": ["SHO-1"],
    })).await;
    core.add(&pay, json!({ "title": "Loose", "project": "none", "status": "backlog" })).await;
    core.add(&diary, json!({ "title": "My tokens" })).await;

    assert_eq!(core.find(&pay, json!({})).await, ["SHO-2", "SHO-1"], "the most important one first");
    assert_eq!(core.find(&pay, json!({ "label": ["PRINT"], "milestone": "beta" })).await, ["SHO-2"]);
    assert_eq!(core.find(&pay, json!({ "words": ["tokens", "bank"] })).await, ["SHO-1"]);
    assert_eq!(core.find(&pay, json!({ "project": "none", "status": ["backlog"] })).await, ["TAS-1"]);
    assert_eq!(core.find(&pay, json!({ "all": true, "words": ["tokens"] })).await, ["SHO-1"]);
    assert_eq!(core.find(&diary, json!({ "all": true, "words": ["tokens"] })).await.len(), 2);
    let found = core.ask(&pay, "/tasks/find", json!({ "wanted": { "all": true, "limit": 1 } })).await.unwrap();
    assert_eq!((numbers(&found["tasks"]).len(), &found["count"]), (1, &json!(3)));
    assert_eq!(found["notes"].as_array().unwrap().len(), 1, "it says that something is missing");
    assert_eq!(core.ask(&pay, "/tasks/read", json!({ "number": "DIA-1" })).await.unwrap_err().0, 404);
    core.ask(&pay, "/tasks/find", json!({ "wanted": { "statuss": [] } })).await.unwrap_err();

    // The name of a private chat stays private, also in the log.
    core.take(&diary, "TAS-1").await.unwrap();
    let loose = core.ask(&pay, "/tasks/read", json!({ "number": "TAS-1" })).await.unwrap();
    assert_eq!(loose["status"], WORKING);
    assert!(!loose.to_string().contains("Notes"), "{loose}");
    assert_eq!(core.task("TAS-1").await.1.as_deref(), Some("Notes"));

    // The user can move a chat out of the private project of its task. The agent can still end its work.
    core.ask(&diary, "/tasks/leave", json!({})).await.unwrap();
    core.take(&diary, "DIA-1").await.unwrap();
    core.change(&json!({ "op": "move", "id": "Notes", "parent": "shop" }));
    core.edit(&diary, "DIA-1", json!({ "state": "Half" })).await.unwrap();
    assert_eq!(core.ask(&diary, "/tasks/leave", json!({})).await.unwrap()["state"], "Half");
    assert_eq!(core.take(&diary, "DIA-1").await.unwrap_err().0, 404);

    // Both ends show the link, and a circle is refused.
    let first = core.ask(&pay, "/tasks/read", json!({ "number": "SHO-1" })).await.unwrap();
    assert_eq!(numbers(&first["blocks"]), ["SHO-2"]);
    core.edit(&pay, "SHO-1", json!({ "blocked_by": ["SHO-2"] })).await.unwrap_err();
    let second = core.edit(&pay, "SHO-2", json!({ "unlink": ["SHO-1"], "unlabel": ["Print"] })).await.unwrap();
    assert_eq!((numbers(&second["blocked_by"]).len(), &second["labels"]), (0, &Value::Null));
    let windows = core.send("GET", "/tasks", "").await.unwrap();
    assert_eq!(windows["tasks"].as_array().unwrap().len(), 4, "the user sees everything");
    core.stop().await;
}

#[tokio::test]
async fn the_chats_of_all_inner_projects_share_one_list_until_a_project_is_private() {
    let core = Core::start("tasks-inner").await;
    for project in ["door", "window"] {
        let fields = json!({ "name": project });
        core.change(&json!({ "op": "add", "id": project, "kind": "project", "parent": "shop", "fields": fields }));
    }
    let (door, window) = (core.chat("Door", "door").await, core.chat("Window", "window").await);
    let paint = core.add(&door, json!({ "title": "Paint the door" })).await;
    assert_eq!(paint["project"], "door", "a new task belongs to the project of the chat");
    let paint = paint["number"].as_str().unwrap().to_owned();
    assert_eq!(core.find(&window, json!({})).await, [paint.as_str()]);
    assert_eq!(core.find(&window, json!({ "project": "shop" })).await, [paint.as_str()]);
    assert!(core.find(&window, json!({ "project": "window" })).await.is_empty());
    let shared_in = async || core.send("GET", "/tasks", "").await.unwrap()["tasks"][0]["shared_in"].clone();
    assert_eq!(shared_in().await, "shop");

    core.change(&json!({ "op": "set", "id": "door", "fields": { "private": true } }));
    assert!(core.find(&window, json!({})).await.is_empty());
    assert_eq!(core.find(&door, json!({})).await, [paint], "its own chats still have it");
    assert_eq!(shared_in().await, "door");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_compacts_during_its_work_gets_its_task_at_once() {
    let core = Core::start("tasks-compact-work").await;
    let ada = core.chat("ada", "shop").await;
    core.add(&ada, json!({ "title": "Charge once", "description": "Never twice" })).await;
    core.take(&ada, "SHO-1").await.unwrap();
    core.todo(&ada, json!({ "do": "add", "texts": ["Send the key"] })).await;

    core.prompt(&ada, "Go and compact").await;
    until("the task", || !core.given_tasks().is_empty()).await;
    let given = core.given_tasks();
    assert_eq!(given.len(), 1, "{given:?}");
    let parts = ["SHO-1 Charge once", "## Description\nNever twice", "## Open steps\n1. Send the key"];
    assert!(parts.iter().all(|part| given[0].contains(part)), "{}", given[0]);
    core.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_resting_agent_gets_its_task_with_the_next_message() {
    let mut core = Core::start("tasks-compact-rest").await;
    let ada = core.chat("ada", "shop").await;
    core.todo(&ada, json!({ "do": "add", "texts": ["Send the key"] })).await;

    core.compact(&ada, "/compact fail", "failed").await;
    let after_failure = core.say(&ada, "just one").await;
    assert_eq!(after_failure["_meta"]["app.circus/taskAgain"], Value::Null);
    assert_eq!(core.given_tasks(), [""; 0], "a failed compaction brings nothing");

    core.compact(&ada, "/compact", "completed").await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(core.given_tasks(), [""; 0], "the task starts no work");
    let said = core.say(&ada, "just two").await;
    assert_eq!(said["content"], json!([{ "type": "text", "text": "just two" }]));
    assert_eq!(said["_meta"]["app.circus/taskAgain"], "## Your open steps\n1. Send the key");
    core.say(&ada, "just three").await;
    assert_eq!(core.given_tasks().len(), 1);

    core.compact(&ada, "/compact again", "completed").await;
    core.next_host().await;
    core.resume(&ada).await;
    core.say(&ada, "just four").await;
    assert_eq!(core.given_tasks().len(), 1, "the next host knows the compaction");
    core.stop().await;
}

#[tokio::test]
async fn a_milestone_counts_its_tasks_and_keeps_them_when_it_gets_another_name() {
    let core = Core::start("tasks-milestones").await;
    let pay = core.chat("Pay", "shop").await;
    for name in ["Beta", "Launch"] {
        core.milestone(&pay, "new", json!({ "wanted": { "name": name } })).await.unwrap();
    }
    let alpha = json!({ "name": "Alpha", "description": "It runs", "date": "2027-02-28", "first": true });
    let alpha = core.milestone(&pay, "new", json!({ "wanted": alpha })).await.unwrap();
    assert_eq!(core.milestones(&pay).await, ["Alpha 0/0", "Beta 0/0", "Launch 0/0"]);
    core.milestone(&pay, "new", json!({ "wanted": { "name": "beta" } })).await.unwrap_err();
    core.milestone(&pay, "edit", json!({ "name": "Beta", "wanted": { "date": "soon" } })).await.unwrap_err();

    core.add(&pay, json!({ "title": "Card numbers", "milestone": "beta" })).await;
    core.add(&pay, json!({ "title": "Receipts", "milestone": "Beta" })).await;
    let (status, message) = core.edit(&pay, "SHO-1", json!({ "milestone": "Gamma" })).await.unwrap_err();
    assert_eq!(status, 404);
    assert!(message.contains("Alpha, Beta, Launch"), "{message}");
    core.take(&pay, "SHO-1").await.unwrap();
    core.ask(&pay, "/tasks/end", json!({ "as": "canceled", "reason": "Nobody pays" })).await.unwrap();
    core.take(&pay, "SHO-2").await.unwrap();
    assert_eq!(core.milestones(&pay).await[1], "Beta 0/1", "a canceled task does not count");
    core.ask(&pay, "/tasks/end", json!({ "as": "done", "verification": "I saw it" })).await.unwrap();

    let renamed = json!({ "name": "Beta", "wanted": { "name": "First shop", "after": "Launch", "finished": true } });
    assert_eq!(core.milestone(&pay, "edit", renamed).await.unwrap()["state"], "finished");
    assert_eq!(core.milestones(&pay).await, ["Alpha 0/0", "Launch 0/0", "First shop 1/1"]);
    let windows = core.send("GET", "/tasks", "").await.unwrap();
    assert_eq!(windows["tasks"][1]["milestone"], "First shop");
    assert_eq!(windows["tasks"][1]["milestone_id"], windows["milestones"][2]["id"]);

    let text = |version: Option<&Value>| {
        core.milestone(&pay, "edit", json!({ "name": "Alpha", "wanted": { "description": "New", "version": version } }))
    };
    assert_eq!(text(None).await.unwrap_err().0, 400);
    text(Some(&alpha["version"])).await.unwrap();
    assert_eq!(text(Some(&alpha["version"])).await.unwrap_err().0, 409);
    core.milestone(&pay, "remove", json!({ "name": "First shop" })).await.unwrap_err();
    core.edit_all(&pay, &["SHO-1", "SHO-2"], json!({ "milestone": "none" })).await.unwrap();
    core.milestone(&pay, "remove", json!({ "name": "First shop" })).await.unwrap();
    assert_eq!(core.milestones(&pay).await, ["Alpha 0/0", "Launch 0/0"]);
    core.stop().await;
}

#[tokio::test]
async fn a_part_counts_for_the_milestone_of_the_task_above() {
    let core = Core::start("tasks-parts").await;
    let pay = core.chat("Pay", "shop").await;
    for name in ["Beta", "Launch"] {
        core.milestone(&pay, "new", json!({ "wanted": { "name": name } })).await.unwrap();
    }
    core.add(&pay, json!({ "title": "Payments", "milestone": "Beta" })).await;
    for title in ["Card numbers", "Receipts", "Refunds"] {
        core.add(&pay, json!({ "title": title, "parent": "SHO-1" })).await;
    }
    core.edit(&pay, "SHO-4", json!({ "milestone": "Launch" })).await.unwrap();
    core.edit(&pay, "SHO-3", json!({ "parent": "SHO-2" })).await.unwrap();
    core.take(&pay, "SHO-3").await.unwrap();
    core.ask(&pay, "/tasks/end", json!({ "as": "done", "verification": "I saw it" })).await.unwrap();

    let epic = core.ask(&pay, "/tasks/read", json!({ "number": "SHO-1" })).await.unwrap();
    assert_eq!((&epic["parts"], numbers(&epic["children"])), (&json!([0, 2]), vec!["SHO-2".into(), "SHO-4".into()]));
    let part = core.ask(&pay, "/tasks/read", json!({ "number": "SHO-3" })).await.unwrap();
    let place = json!([part["parent"]["number"], part["milestone"], part["milestone_from"]]);
    assert_eq!(place, json!(["SHO-2", "Beta", "SHO-1"]));
    // Only SHO-3 is work of its own there: the others have parts.
    assert_eq!(core.milestones(&pay).await, ["Beta 1/1", "Launch 0/1"]);
    assert_eq!(core.find(&pay, json!({ "parent": "sho-1" })).await, ["SHO-2", "SHO-4"]);
    assert_eq!(core.find(&pay, json!({ "parent": "none" })).await, ["SHO-1"]);

    for (number, parent) in [("SHO-1", "SHO-1"), ("SHO-1", "SHO-3")] {
        assert_eq!(core.edit(&pay, number, json!({ "parent": parent })).await.unwrap_err().0, 400);
    }
    let alone = core.edit(&pay, "SHO-3", json!({ "parent": "none" })).await.unwrap();
    assert_eq!((&alone["parent"], &alone["milestone"]), (&Value::Null, &Value::Null));
    assert_eq!(alone["changes"], json!([{ "field": "parent", "from": "SHO-2", "to": null }]));
    core.stop().await;
}

#[tokio::test]
async fn several_tasks_get_one_place_at_once_or_none_of_them_does() {
    let core = Core::start("tasks-several").await;
    let pay = core.chat("Pay", "shop").await;
    core.milestone(&pay, "new", json!({ "wanted": { "name": "Beta" } })).await.unwrap();
    for title in ["Payments", "Card numbers", "Receipts"] {
        core.add(&pay, json!({ "title": title })).await;
    }
    core.edit(&pay, "SHO-3", json!({ "milestone": "Beta" })).await.unwrap();
    let edit = json!({ "milestone": "Beta" });
    let done = core.edit_all(&pay, &["SHO-2", "sho-2", "SHO-3"], edit.clone()).await.unwrap();
    assert_eq!((numbers(&done["changed"]), &done["same"]), (vec!["SHO-2".to_owned()], &json!(["SHO-3"])));
    assert_eq!(done["changed"][0]["changes"], json!([{ "field": "milestone", "from": null, "to": "Beta" }]));
    let log = async |number: &str| {
        let task = core.ask(&pay, "/tasks/read", json!({ "number": number })).await.unwrap();
        task["log"].as_array().unwrap().len()
    };
    assert_eq!((log("SHO-2").await, log("SHO-3").await), (2, 2), "one line for each change");

    core.edit_all(&pay, &["SHO-2", "SHO-1"], json!({ "parent": "SHO-1" })).await.unwrap_err();
    core.edit_all(&pay, &["SHO-2", "SHO-9"], json!({ "priority": "low" })).await.unwrap_err();
    core.edit_all(&pay, &["SHO-2", "SHO-3"], json!({ "findings": "Slow" })).await.unwrap_err();
    let task = core.ask(&pay, "/tasks/read", json!({ "number": "SHO-2" })).await.unwrap();
    assert_eq!((&task["parent"], &task["priority"]), (&Value::Null, &json!("medium")));
    core.stop().await;
}

#[tokio::test]
async fn a_private_project_tells_nothing_through_parents_and_milestones() {
    let core = Core::start("tasks-private-place").await;
    let fields = json!({ "name": "safe", "private": true });
    core.change(&json!({ "op": "add", "id": "safe", "kind": "project", "parent": "shop", "fields": fields }));
    let (pay, safe) = (core.chat("Pay", "shop").await, core.chat("Safe", "safe").await);
    core.milestone(&pay, "new", json!({ "wanted": { "name": "Beta" } })).await.unwrap();
    core.milestone(&safe, "new", json!({ "wanted": { "name": "Vault" } })).await.unwrap();
    assert_eq!(core.milestones(&pay).await, ["Beta 0/0"]);
    core.add(&pay, json!({ "title": "Payments", "milestone": "Beta" })).await;
    core.add(&safe, json!({ "title": "The lock", "milestone": "Vault", "parent": "SHO-1" })).await;

    core.add(&safe, json!({ "title": "The key" })).await;
    let (_, message) = core.edit(&safe, "SHO-1", json!({ "parent": "SAF-2" })).await.unwrap_err();
    assert!(message.contains("private"), "{message}");
    core.edit(&safe, "SAF-1", json!({ "milestone": "Beta" })).await.unwrap_err();
    let seen = core.ask(&pay, "/tasks/read", json!({ "number": "SHO-1" })).await.unwrap();
    assert_eq!((&seen["parts"], numbers(&seen["children"]).len()), (&Value::Null, 0));
    assert_eq!(core.milestones(&pay).await, ["Beta 0/1"]);
    let user = core.send("GET", "/tasks/SHO-1", "").await.unwrap();
    assert_eq!(user["parts"], json!([0, 1]), "the user sees everything");
    core.stop().await;
}

#[tokio::test]
async fn a_milestone_from_an_older_host_becomes_one_by_itself() {
    let mut core = Core::start("tasks-older").await;
    let pay = core.chat("Pay", "shop").await;
    for title in ["Card numbers", "Receipts"] {
        core.add(&pay, json!({ "title": title })).await;
    }
    let work = rusqlite::Connection::open(core.folder.0.join("work.sqlite")).unwrap();
    work.execute("UPDATE tasks SET milestone = 'Beta'", []).unwrap();
    core.next_host().await;
    assert_eq!(core.milestones(&pay).await, ["Beta 0/2"]);
    core.stop().await;
}

#[tokio::test]
async fn a_task_has_what_its_chat_and_the_helpers_used_while_they_worked_on_it() {
    let mut core = Core::start("tasks-spent").await;
    let pay = core.chat("Pay", "shop").await;
    core.add(&pay, json!({ "title": "Card numbers" })).await;
    core.say(&pay, "Before the task say<<Done>>").await;
    core.take(&pay, "SHO-1").await.unwrap();
    core.say(&pay, "First part say<<Done>>").await;
    core.until_usage("SHO-1", &[(false, 7, 2, 3, 0.25)]).await;

    core.ask(&pay, "/tasks/leave", json!({})).await.unwrap();
    core.say(&pay, "Something else say<<Done>>").await;
    core.take(&pay, "SHO-1").await.unwrap();
    let helper = core.open(Some(&pay)).await;
    core.say(&helper, "Help say<<Done>>").await;
    core.until_usage("SHO-1", &[(false, 7, 2, 3, 0.25), (true, 7, 2, 3, 0.25)]).await;

    // The last answer comes after the end of the task, in the same turn.
    core.begin(&pay).await;
    core.ask(&pay, "/tasks/end", json!({ "as": "done", "verification": "It works" })).await.unwrap();
    core.reply(&pay, "accept").await;
    core.until_state(&pay, "idle").await;
    let all = [(false, 21, 6, 9, 0.75), (true, 7, 2, 3, 0.25)];
    core.until_usage("SHO-1", &all).await;
    core.say(&pay, "After the task say<<Done>>").await;

    core.next_host().await;
    core.until_usage("SHO-1", &all).await;
    let told = core.send("GET", "/tasks/statistics", "").await.unwrap();
    let task = &told["tasks"][0];
    assert_eq!((&task["number"], &task["usage"][0]["model"]), (&json!("SHO-1"), &json!("fake/small")));
    let (clock, worked) = (task["clock_ms"].as_i64().unwrap(), task["worked_ms"].as_i64().unwrap());
    assert!(0 < worked && worked <= clock, "{worked} of {clock}");
    assert!(task["started"].as_str() < task["ended"].as_str(), "{task}");
    core.stop().await;
}

#[tokio::test]
async fn an_epic_has_the_sum_of_its_parts_and_earlier_periods_come_once() {
    let core = Core::start("tasks-spent-earlier").await;
    let pay = core.chat("Pay", "shop").await;
    core.add(&pay, json!({ "title": "Payments" })).await;
    core.add(&pay, json!({ "title": "Card numbers", "parent": "SHO-1" })).await;
    let usage = json!([{ "agent": "pi", "model": "large", "input": 10, "cached": 4, "output": 2, "cost": 1.5 }]);
    let period = json!({
        "agent": "pi", "session": "old", "started": "2026-12-30T10:00:00Z", "ended": "2026-12-30T10:05:00Z",
        "worked_ms": 1000, "usage": usage,
    });
    let wanted = json!({ "wanted": { "tasks": [{ "number": "SHO-2", "periods": [period] }] } });
    assert_eq!(core.ask(&pay, "/tasks/restore", wanted.clone()).await.unwrap()["periods"], 1);
    assert_eq!(core.ask(&pay, "/tasks/restore", wanted).await.unwrap()["periods"], 0);

    core.until_usage("SHO-1", &[(false, 10, 4, 2, 1.5)]).await;
    let epic = core.send("GET", "/tasks/SHO-1", "").await.unwrap();
    assert_eq!((&epic["spent"]["clock_ms"], &epic["spent"]["worked_ms"]), (&json!(300_000), &json!(1000)));
    let told = core.send("GET", "/tasks/statistics", "").await.unwrap();
    assert_eq!(numbers(&told["tasks"]), ["SHO-2"], "the sum of an epic must not count twice");
    core.stop().await;
}
