//! The routines of the clowns: when they start, how their runs end, and what the clown and the user get from them.

mod common;

use std::{
    fs,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use agent_host::{
    agents::Protocol,
    clowns::{CLOWNS, Clowns},
    history::{Conversation, Item, Store},
    journal::Journal,
    keeper::Keepers,
    list::{Access, Caller, Chat, List},
    routines::{ROUTINES, Routines},
    schema::Schema,
    server::{self, Host, runs::Runner},
    summaries::SettingsFile,
    tasks::{Linear, TASKS, Tasks},
    work::Work,
};
use jiff::{ToSpan, ZonedDateTime};
use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::{
    net::TcpListener,
    time::{sleep, timeout},
};

use common::{
    ask, exchange,
    hosts::{Folder, Hosts},
    records, update,
};

/// A Wednesday.
const NOON: &str = "2026-12-30T12:00:00+01:00[Europe/Berlin]";
const QUESTION: &str = "say<<```question\nTea?\n```>>";
/// Each run waits some seconds for the end of its work.
const PATIENCE: Duration = Duration::from_secs(40);

/// A clown with a chat, in a host whose clock only the test moves.
struct Circus {
    hosts: Hosts,
    folder: Folder,
    now: Arc<Mutex<ZonedDateTime>>,
    running: Running,
    clown: Value,
    /// The one of the chat of the clown.
    terminal: String,
}

struct Running {
    address: SocketAddr,
    journal: Arc<Journal>,
    host: Arc<Host>,
    clowns: Arc<Clowns>,
    list: Arc<List>,
    routines: Arc<Routines>,
    keepers: Keepers,
    runner: Arc<Runner>,
}

impl Running {
    async fn start(number: usize, hosts: &Hosts, folder: &Folder, now: &Arc<Mutex<ZonedDateTime>>) -> Self {
        let path = |name: &str| folder.0.join(name);
        let journal = Arc::new(Journal::create(&path(&format!("journal-{number}"))).unwrap());
        let work = Arc::new(Work::new(path("work.sqlite"), &[TASKS, CLOWNS, ROUTINES], journal.clone()));
        let clowns = Arc::new(Clowns::new(work.clone(), path("clowns")));
        let list = Arc::new(List::new(path("list.sqlite")));
        let tasks_work = work.clone();
        let clock = now.clone();
        let routines = Arc::new(Routines::new(work, Arc::new(move || clock.lock().unwrap().clone())));
        let agent = hosts.agent().with_clowns(clowns.clone()).with_routines(routines.clone());
        let keepers = agent.keepers.clone().unwrap();
        let settings = Arc::new(SettingsFile::open(&path("settings.json")).unwrap());
        let store = Arc::new(Store::open(&path("history.sqlite")).unwrap());
        let schema = Arc::new(Schema::pinned());
        let linear = Linear::new(path("no-linear"));
        let (known, own) = (store.clone(), clowns.clone());
        let tasks = Arc::new(Tasks::new(tasks_work, list.clone(), known, Some(keepers.clone()), own, linear));
        let host = Arc::new(Host::new(vec![agent], Default::default(), journal.clone(), schema, store, settings));
        let runner = Runner::new(host.clone(), clowns.clone(), routines.clone(), keepers.clone());
        let router = server::router(host.clone())
            .merge(server::clowns::router(clowns.clone(), keepers.clone(), runner.clone()))
            .merge(server::clowns::makers(tasks, list.clone(), keepers.clone(), runner.clone()))
            .merge(server::routines::router(clowns.clone(), routines.clone(), runner.clone(), keepers.clone()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, server::service(router)).await });
        Self { address, journal, host, clowns, list, routines, keepers, runner }
    }

    async fn ask(&self, method: &str, path: &str, body: Value) -> Value {
        let answer = ask(self.address, method, path, &body.to_string()).await;
        serde_json::from_str(&answer).unwrap_or_else(|_| panic!("{method} {path}: {answer}"))
    }
}

impl Circus {
    async fn new(name: &'static str) -> Self {
        let hosts = Hosts::new(name, Protocol::PiRpc, "fake-pi.mjs");
        let folder = Folder::new(name);
        let now = Arc::new(Mutex::new(NOON.parse().unwrap()));
        let running = Running::start(1, &hosts, &folder, &now).await;
        let clown = running.ask("POST", "/clowns", json!({ "name": "Ada", "agent": "fake" })).await;
        let home = clown["folder"].as_str().unwrap();
        // So each fork has a name of its own.
        fs::write(format!("{home}/keeps-sessions"), "").unwrap();
        let chat = running.ask("POST", "/helpers", json!({ "folder": home, "agent": "fake" })).await;
        let change = json!({ "version": clown["version"], "changes": { "session": chat["session"] } });
        let path = format!("/clowns/{}", clown["id"].as_str().unwrap());
        let clown = running.ask("PATCH", &path, change).await;
        let terminal = chat["terminal"].as_str().unwrap().to_owned();
        Self { hosts, folder, now, running, clown, terminal }
    }

    async fn ask(&self, method: &str, path: &str, body: Value) -> Value {
        self.running.ask(method, path, body).await
    }

    async fn status(&self, method: &str, path: &str, body: Value) -> String {
        let answer = exchange(self.running.address, method, path, "", &body.to_string()).await;
        answer.split(' ').nth(1).unwrap().to_owned()
    }

    /// A routine for each day at 18:00, as the clown makes it.
    async fn add(&self, name: &str, task: &str, more: Value) -> String {
        let mut routine = json!({ "name": name, "task": task });
        routine["when"] = json!({ "kind": "days", "days": [0, 1, 2, 3, 4, 5, 6], "time": "18:00" });
        routine.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let made = self.ask("POST", "/routines", json!({ "terminal": self.terminal, "routine": routine })).await;
        made["id"].as_str().unwrap().to_owned()
    }

    async fn routine(&self, id: &str) -> Value {
        let list = self.ask("GET", "/routines", Value::Null).await;
        list.as_array().unwrap().iter().find(|routine| routine["id"] == id).cloned().unwrap_or_default()
    }

    /// All records that changed together with this one, the last time.
    fn last_change(&self, id: &Value) -> Vec<Value> {
        let changes = records(&self.running.journal).into_iter().rev();
        let mut changed = changes.filter_map(|record| record["message"]["params"]["ids"].as_array().cloned());
        changed.find(|ids| ids.contains(id)).unwrap()
    }

    async fn run(&self, id: &str) {
        self.ask("POST", &format!("/routines/{id}/run"), Value::Null).await;
    }

    async fn pass(&self, hours: i64) {
        {
            let mut now = self.now.lock().unwrap();
            *now = now.checked_add(hours.hours()).unwrap();
        }
        self.running.runner.start_due().await.unwrap();
    }

    /// Waits until the newest run has this state and until the routine has so many runs.
    async fn until(&self, id: &str, runs: usize, state: &str) -> Value {
        let looks = async {
            loop {
                let run = self.routine(id).await["runs"].clone();
                if run.as_array().is_some_and(|all| all.len() == runs) && run[0]["state"] == state {
                    return run[0].clone();
                }
                sleep(Duration::from_millis(50)).await;
            }
        };
        match timeout(PATIENCE, looks).await {
            Ok(run) => run,
            Err(_) => panic!("no run {runs} is {state}: {:#}", self.routine(id).await),
        }
    }

    /// The texts of the rows in the chat of the clown, after this many are there.
    async fn rows(&self, count: usize) -> Vec<String> {
        let session = self.clown["session"].as_str().unwrap();
        let path = format!("/entries?agent=fake&session={session}&type=routine-result");
        let looks = async {
            loop {
                let rows = self.ask("GET", &path, Value::Null).await;
                let texts = rows.as_array().unwrap().iter().map(|row| row["data"]["text"].as_str().unwrap().to_owned());
                let texts: Vec<_> = texts.collect();
                if texts.len() >= count {
                    return texts;
                }
                sleep(Duration::from_millis(50)).await;
            }
        };
        timeout(PATIENCE, looks).await.expect("the row does not come")
    }

    /// Opens the chat as a window does.
    async fn open(&self, session: &Value) {
        let params = json!({ "sessionId": session, "cwd": self.clown["folder"], "mcpServers": [] });
        let resume = json!({ "jsonrpc": "2.0", "id": "open", "method": "session/resume", "params": params });
        assert_eq!(self.status("POST", "/agents/fake/messages", resume).await, "202");
        self.heard("the chat does not open", |record| {
            record["message"]["id"] == "open" && record["message"]["result"].is_object()
        })
        .await;
    }

    async fn say(&self, session: &Value, text: &str) {
        let prompt = json!([{ "type": "text", "text": text }]);
        let message = json!({
            "jsonrpc": "2.0", "id": format!("say {text}"), "method": "session/prompt",
            "params": { "sessionId": session, "prompt": prompt },
        });
        assert_eq!(self.status("POST", "/agents/fake/messages", message).await, "202");
    }

    /// Says yes to the question that the fake Pi asks in each work.
    async fn answer(&self, session: &Value) {
        let asks = |record: &Value| {
            record["message"]["method"] == "elicitation/create" && record["message"]["params"]["sessionId"] == *session
        };
        self.heard("the agent does not ask", asks).await;
        let asked = records(&self.running.journal).into_iter().rfind(asks).unwrap();
        let accept = json!({ "action": "accept", "content": { "answer": true } });
        let answer = json!({ "jsonrpc": "2.0", "id": asked["message"]["id"], "result": accept });
        assert_eq!(self.status("POST", "/agents/fake/messages", answer).await, "202");
    }

    /// Changes the file of the routines as a host would leave it that ends in the middle of a step.
    fn leave(&self, run: &Value, change: &str) {
        let file = Connection::open(self.folder.0.join("work.sqlite")).unwrap();
        let changed = file.execute(&format!("UPDATE runs SET {change} WHERE id = ?"), [run["id"].as_str().unwrap()]);
        assert_eq!(changed.unwrap(), 1);
    }

    async fn heard(&self, what: &str, is_it: impl Fn(&Value) -> bool) {
        let looks = async {
            while !records(&self.running.journal).iter().any(&is_it) {
                sleep(Duration::from_millis(50)).await;
            }
        };
        timeout(PATIENCE, looks).await.expect(what);
    }

    async fn closed(&self) -> Vec<Value> {
        let closed = self.ask("GET", "/helpers/closed", Value::Null).await;
        closed.as_array().unwrap().iter().map(|chat| chat["session"].clone()).collect()
    }

    async fn until_closed(&self, session: &Value) {
        let looks = async {
            while !self.closed().await.contains(session) {
                sleep(Duration::from_millis(50)).await;
            }
        };
        timeout(PATIENCE, looks).await.expect("the chat stays open");
    }

    /// The prompts that the agent got in its own protocol.
    fn prompts(&self) -> Vec<String> {
        let native = records(&self.running.journal).into_iter().map(|mut record| record["native"].take());
        let prompts = native.filter(|native| native["type"] == "prompt");
        prompts.filter_map(|native| native["message"].as_str().map(str::to_owned)).collect()
    }

    async fn restart(&mut self) {
        self.end_host().await;
        self.start_host().await;
    }

    async fn end_host(&self) {
        self.running.runner.leave_all();
        self.running.host.leave_all().await;
    }

    async fn start_host(&mut self) {
        self.running = Running::start(2, &self.hosts, &self.folder, &self.now).await;
        self.running.runner.go_on().await.unwrap();
    }

    async fn stop(self) {
        self.running.runner.leave_all();
        ask(self.running.address, "POST", "/agents/fake/stop", "").await;
    }
}

#[tokio::test]
async fn a_run_puts_its_result_into_the_chat_and_the_model_gets_it_with_the_next_message() {
    let circus = Circus::new("routine-run").await;
    let id = circus.add("Mail", "say<<Two letters.>>", json!({})).await;
    circus.pass(5).await;
    assert_eq!(circus.routine(&id).await["runs"], json!([]), "it is not 18:00 yet");

    circus.pass(1).await;
    let run = circus.until(&id, 1, "done").await;
    assert_eq!(run["text"], "Two letters.");
    assert_eq!(run["session"], format!("{}-fork", circus.clown["session"].as_str().unwrap()));
    assert_eq!(circus.rows(1).await, ["Two letters."]);
    circus.until_closed(&run["session"]).await;
    assert_eq!(circus.routine(&id).await["next"], "2026-12-31T17:00:00Z");
    assert!(circus.prompts().iter().any(|prompt| prompt.starts_with("<hc from=\"Routine Mail\">")));

    circus.pass(1).await;
    assert_eq!(circus.routine(&id).await["runs"].as_array().unwrap().len(), 1, "it starts once each day");

    let before = circus.prompts().len();
    circus.say(&circus.clown["session"], "Hello say<<Hi.>>").await;
    circus.say(&circus.clown["session"], "Again").await;
    let is_there = async {
        while circus.prompts().iter().skip(before).filter(|prompt| prompt.starts_with(['H', 'A'])).count() < 2 {
            sleep(Duration::from_millis(50)).await;
        }
    };
    timeout(PATIENCE, is_there).await.expect("the messages do not come");
    let told: Vec<_> =
        circus.prompts().into_iter().filter(|prompt| prompt.contains("<hc from=\"Routines\">")).collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].starts_with("Hello") && told[0].contains("Two letters."), "{told:?}");
    let is_shown =
        |record: &Value| update(record)["sessionUpdate"] == "user_message" && record.to_string().contains("Hello");
    circus.heard("the user does not see the message", is_shown).await;
    let shown = records(&circus.running.journal);
    let shown = shown.iter().filter(|record| update(record)["sessionUpdate"] == "user_message");
    let mut messages = shown.map(|record| record["message"].to_string());
    assert!(!messages.any(|message| message.contains("Your routines had these results")), "the user sees no block");
    circus.stop().await;
}

#[tokio::test]
async fn a_routine_never_runs_twice_at_the_same_time_and_once_after_a_sleep() {
    let circus = Circus::new("routine-once").await;
    let id = circus.add("Tea", QUESTION, json!({})).await;
    circus.pass(24 * 3).await;
    let run = circus.until(&id, 1, "waiting").await;
    assert_eq!(circus.routine(&id).await["next"], "2027-01-02T17:00:00Z", "three days are one run");
    circus.pass(24).await;
    assert_eq!(circus.status("POST", &format!("/routines/{id}/run"), Value::Null).await, "400");
    assert_eq!(circus.routine(&id).await["runs"].as_array().unwrap().len(), 1);
    assert!(!circus.closed().await.contains(&run["session"]), "the user has to find it");

    circus.say(&run["session"], "Yes, say<<Tea it is.>>").await;
    assert_eq!(circus.until(&id, 1, "done").await["text"], "Tea it is.");
    circus.stop().await;
}

#[tokio::test]
async fn three_failures_in_a_row_pause_a_routine() {
    let circus = Circus::new("routine-failures").await;
    let id = circus.add("Mail", "say<<Fine.>>", json!({ "tell": "failures" })).await;
    circus.run(&id).await;
    circus.until(&id, 1, "done").await;
    let broken = format!("{}/crashes-in-fork", circus.clown["folder"].as_str().unwrap());
    fs::write(&broken, "").unwrap();
    for number in 2..=4 {
        circus.pass(24).await;
        let run = circus.until(&id, number, "failed").await;
        assert!(circus.last_change(&run["id"]).contains(&json!(id)), "the end of a run also counts its failure");
    }
    let routine = circus.routine(&id).await;
    assert_eq!((&routine["paused"], &routine["next"]), (&json!("failures"), &Value::Null));
    assert_eq!(circus.rows(3).await.len(), 3, "only the failures are in the chat");

    fs::remove_file(broken).unwrap();
    let on = json!({ "version": routine["version"], "on": true });
    let routine = circus.ask("PATCH", &format!("/routines/{id}"), on).await;
    assert_eq!((&routine["paused"], &routine["failures"]), (&Value::Null, &json!(0)));
    circus.stop().await;
}

#[tokio::test]
async fn only_an_important_result_comes_when_the_user_wants_so() {
    let circus = Circus::new("routine-important").await;
    let id = circus.add("Tea", QUESTION, json!({ "tell": "important", "clean": true })).await;
    for (number, mark) in [(1, Value::Null), (2, json!({})), (3, json!({ "failed": "No kettle" }))] {
        circus.run(&id).await;
        let run = circus.until(&id, number, "waiting").await;
        assert!(!run["session"].as_str().unwrap().contains("fork"), "a clean run does not know the chat");
        if let Value::Object(mut mark) = mark {
            let path = format!("/sessions/{}/terminal", run["session"].as_str().unwrap());
            let terminal = circus.ask("GET", &path, Value::Null).await["terminal"].clone();
            mark.insert("terminal".to_owned(), terminal);
            assert_eq!(circus.status("POST", "/routines/mark", mark.into()).await, "204");
        }
        circus.say(&run["session"], &format!("say<<Result {number}>>")).await;
        circus.until(&id, number, if number == 3 { "failed" } else { "done" }).await;
    }
    assert_eq!(circus.rows(2).await, ["Result 2", "No kettle"]);
    circus.stop().await;
}

#[tokio::test]
async fn a_run_goes_on_in_the_next_host() {
    let mut circus = Circus::new("routine-restart").await;
    let id = circus.add("Tea", QUESTION, json!({})).await;
    circus.run(&id).await;
    let run = circus.until(&id, 1, "waiting").await;
    circus.restart().await;
    // The window opens the chat again too.
    circus.open(&run["session"]).await;
    let known = circus.running.clowns.instructions("fake", run["session"].as_str(), &json!({})).await;
    assert!(known.is_some(), "the agent of a run does not learn again that it is a clown");
    circus.say(&run["session"], "say<<Tea it is.>>").await;
    assert_eq!(circus.until(&id, 1, "done").await["text"], "Tea it is.");
    assert_eq!(circus.rows(1).await, ["Tea it is."]);

    // Its time passed while no host ran.
    circus.restart().await;
    circus.pass(24).await;
    circus.until(&id, 2, "waiting").await;

    // The host ended before it deleted the routines of a deleted clown.
    let clown = &circus.running.ask("GET", "/clowns", Value::Null).await[0];
    circus.running.clowns.remove(clown["id"].as_str().unwrap(), clown["version"].as_i64().unwrap()).unwrap();
    circus.restart().await;
    assert_eq!(circus.routine(&id).await, Value::Null);
    circus.stop().await;
}

#[tokio::test]
async fn a_run_waits_for_its_helper_over_a_restart() {
    let mut circus = Circus::new("routine-helper").await;
    let id = circus.add("Tea", "Go", json!({})).await;
    circus.run(&id).await;
    let run = circus.until(&id, 1, "waiting").await;
    let owner = circus.running.keepers.terminal_of(run["session"].as_str().unwrap()).await.unwrap();
    let helper = json!({ "folder": circus.folder.0, "agent": "fake", "owner": owner });
    let helper = circus.ask("POST", "/helpers", helper).await["session"].clone();
    circus.say(&helper, "Go").await;
    circus
        .heard("the helper does not work", |record| {
            record["message"]["method"] == "elicitation/create" && record["message"]["params"]["sessionId"] == helper
        })
        .await;
    circus.answer(&run["session"]).await;
    circus.until(&id, 1, "running").await;

    circus.restart().await;
    // Longer than a run rests before its end.
    sleep(Duration::from_secs(6)).await;
    assert_eq!(circus.routine(&id).await["runs"][0]["state"], "running", "the run left its helper");
    circus.answer(&helper).await;
    circus.until(&id, 1, "done").await;
    assert_eq!(circus.rows(1).await.len(), 1);
    circus.stop().await;
}

#[tokio::test]
async fn the_next_host_shows_a_result_once_and_closes_the_chat() {
    let mut circus = Circus::new("routine-settle").await;
    let id = circus.add("Tea", QUESTION, json!({})).await;
    circus.run(&id).await;
    let run = circus.until(&id, 1, "waiting").await;
    circus.end_host().await;
    circus.running.routines.finish(run["id"].as_str().unwrap(), Ok("Green tea.".to_owned())).unwrap();
    circus.start_host().await;
    circus.until_closed(&run["session"]).await;
    assert_eq!(circus.rows(1).await, ["Green tea."]);

    // This host ended after the row and before it closed the chat.
    circus.end_host().await;
    circus.leave(&run, "unsettled = 1");
    circus.start_host().await;
    let settled = async {
        while !circus.running.routines.unsettled().unwrap().is_empty() {
            sleep(Duration::from_millis(50)).await;
        }
    };
    timeout(PATIENCE, settled).await.expect("the run has no end");
    assert_eq!(circus.rows(1).await, ["Green tea."]);
    let session = circus.clown["session"].clone();
    circus.open(&session).await;
    circus.say(&session, "say<<Thanks.>>").await;
    circus.heard("the clown does not answer", |record| record["native"]["type"] == "prompt").await;
    let prompts = circus.prompts();
    assert_eq!(prompts.last().unwrap().matches("Green tea.").count(), 1, "{prompts:?}");
    circus.stop().await;
}

#[tokio::test]
async fn a_run_gets_its_task_once_when_the_host_ends_at_its_begin() {
    let mut circus = Circus::new("routine-begin").await;
    let id = circus.add("Tea", QUESTION, json!({})).await;
    circus.run(&id).await;
    let run = circus.until(&id, 1, "waiting").await;
    circus.end_host().await;
    circus.leave(&run, "state = '\"opening\"'");
    circus.start_host().await;
    circus.until(&id, 1, "waiting").await;
    assert!(circus.prompts().is_empty(), "the agent had the task already");
    circus.say(&run["session"], "say<<Tea it is.>>").await;
    circus.until(&id, 1, "done").await;

    // The next one has a chat, but no task yet.
    let run = circus.running.routines.begin(&id, "fake").unwrap().unwrap();
    let chat = circus.ask("POST", "/helpers", json!({ "folder": circus.folder.0, "agent": "fake" })).await;
    let session = chat["session"].as_str().unwrap();
    circus.running.routines.opened(&run.id, session).unwrap();
    circus.restart().await;
    let run = circus.until(&id, 2, "waiting").await;
    assert_eq!(run["session"], session);
    assert_eq!(circus.prompts().iter().filter(|prompt| prompt.contains("This is your routine Tea")).count(), 1);
    circus.stop().await;
}

#[tokio::test]
async fn an_agent_that_ended_in_a_restart_goes_on_with_its_run() {
    let mut circus = Circus::new("routine-broken").await;
    let id = circus.add("Tea", "Go", json!({})).await;
    circus.run(&id).await;
    let run = circus.until(&id, 1, "waiting").await;
    circus.end_host().await;
    circus.running.keepers.close(run["session"].as_str().unwrap()).await.unwrap();
    circus.start_host().await;
    let goes_on = |record: &Value| {
        record["native"]["message"].as_str().is_some_and(|text| text.contains("Circus restarted, and your work"))
    };
    circus.heard("the agent does not go on", goes_on).await;
    circus.answer(&run["session"]).await;
    assert_eq!(circus.until(&id, 1, "done").await["text"], "Done");
    assert_eq!(records(&circus.running.journal).iter().filter(|record| goes_on(record)).count(), 1);
    assert_eq!(circus.rows(1).await, ["Done"]);
    circus.stop().await;
}

#[tokio::test]
async fn the_user_takes_a_change_back_and_deletes_a_routine_with_its_run() {
    let circus = Circus::new("routine-undo").await;
    let id = circus.add("Tea", QUESTION, json!({})).await;
    let path = format!("/routines/{id}");
    let made = circus.routine(&id).await;
    let change = json!({
        "version": made["version"], "changes": { "task": "Coffee" }, "terminal": circus.terminal, "reason": "Better",
    });
    let changed = circus.ask("PATCH", &path, change.clone()).await;
    assert_eq!((&changed["task"], &changed["edit"]["reason"]), (&json!("Coffee"), &json!("Better")));
    assert_eq!(circus.status("PATCH", &path, change).await, "409", "it is an old version");
    let undone = circus.ask("POST", &format!("{path}/undo?version={}", changed["version"]), Value::Null).await;
    assert_eq!((&undone["task"], &undone["edit"]), (&json!(QUESTION), &Value::Null));

    let rename = json!({ "version": undone["version"], "changes": { "name": "Drink" }, "terminal": circus.terminal });
    let renamed = circus.ask("PATCH", &path, rename).await;
    let second = circus.add("Tea", "Coffee", json!({})).await;
    let undo = format!("{path}/undo?version={}", renamed["version"]);
    assert_eq!(circus.status("POST", &undo, Value::Null).await, "400", "another routine has the old name");

    // The user deletes it before its chat is open.
    circus.run(&second).await;
    let version = circus.routine(&second).await["version"].clone();
    let delete = format!("/routines/{second}?version={version}");
    assert_eq!(circus.status("DELETE", &delete, Value::Null).await, "204");
    circus.until_closed(&json!(format!("{}-fork", circus.clown["session"].as_str().unwrap()))).await;

    let other = circus.add("Other", "Coffee", json!({})).await;
    let version = circus.routine(&other).await["version"].clone();
    circus.ask("POST", &format!("/routines/{other}/undo?version={version}"), Value::Null).await;
    assert_eq!(circus.routine(&other).await, Value::Null, "the clown made it by itself");

    circus.run(&id).await;
    let run = circus.until(&id, 1, "waiting").await;
    let version = circus.routine(&id).await["version"].clone();
    assert_eq!(circus.status("DELETE", &format!("{path}?version={version}"), Value::Null).await, "204");
    circus.until_closed(&run["session"]).await;
    circus.stop().await;
}

#[tokio::test]
async fn an_agent_makes_a_clown_that_works_in_its_project_as_each_other_agent_there() {
    let circus = Circus::new("routine-project").await;
    let shop = circus.folder.0.join("shop");
    fs::create_dir(&shop).unwrap();
    let files = || {
        let mut names: Vec<_> = fs::read_dir(&shop).unwrap().map(|file| file.unwrap().file_name()).collect();
        names.sort();
        names
    };
    let maker = circus.ask("POST", "/helpers", json!({ "folder": shop, "agent": "fake" })).await;
    let make = |more: Value| {
        let mut asked = json!({ "terminal": maker["terminal"], "name": "Bob", "task": "say<<Swept.>>" });
        asked.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        asked
    };
    let identity = json!(["", "fake", maker["session"]]).to_string();
    let changes = json!([
        { "op": "add", "id": "shop", "kind": "project", "parent": null, "fields": { "name": "Shop", "private": true } },
        { "op": "add", "id": "other", "kind": "project", "parent": null, "fields": { "name": "Other" } },
        { "op": "add", "id": "maker", "kind": "chat", "parent": null, "identity": identity },
    ]);
    let operation = json!({ "id": "1", "name": "test", "changes": changes });
    circus.running.list.change(serde_json::from_value(operation).unwrap()).unwrap();
    assert_eq!(circus.status("POST", "/clowns/new", make(json!({}))).await, "400", "the maker is in no project");
    let operation =
        json!({ "id": "2", "name": "test", "changes": [{ "op": "move", "id": "maker", "parent": "shop" }] });
    circus.running.list.change(serde_json::from_value(operation).unwrap()).unwrap();
    assert_eq!(circus.status("POST", "/clowns/new", make(json!({ "project": "Other" }))).await, "400", "no folder");
    let before = files();

    let bob = circus.ask("POST", "/clowns/new", make(json!({}))).await;
    assert_eq!((&bob["project"], &bob["works_in"]), (&json!("shop"), &json!(shop)));
    let home = circus.folder.0.join("clowns").join("Bob");
    assert_eq!(bob["folder"], json!(home));
    assert!(fs::read_to_string(home.join("AGENTS.md")).unwrap().contains("Swept."));
    let begin = async {
        while !circus.prompts().iter().any(|prompt| {
            prompt.contains("made you just now") && prompt.contains("Your name is Bob.") && prompt.contains("Swept.")
        }) {
            sleep(Duration::from_millis(50)).await;
        }
    };
    timeout(PATIENCE, begin).await.expect("the clown does not begin");

    // No window gave it a row yet.
    let running = &circus.running;
    let chat = |session: &Value| Chat { agent: "fake".to_owned(), session: session.as_str().unwrap().to_owned() };
    let caller = |session: &Value| Caller::in_chat(&running.clowns, chat(session)).unwrap();
    let view = || running.list.view(Vec::new(), Vec::new()).unwrap().with_homes(running.clowns.homes().unwrap());
    assert_eq!(caller(&bob["session"]), Caller::Agent(chat(&bob["session"])));
    assert_eq!(view().project(&caller(&bob["session"]), "shop"), Access::Open);
    assert_eq!(view().project_of(&chat(&bob["session"])), Some(("shop", "Shop")));
    assert_eq!(view().chat(&Caller::Unknown, &chat(&bob["session"])), Access::Private);

    // Its routine works there too, also after it moved.
    let terminal = running.keepers.address_of(bob["session"].as_str().unwrap()).unwrap();
    let when = json!({ "kind": "every", "count": 1, "unit": "hours" });
    let routine = json!({ "name": "Sweep", "task": "say<<Clean.>>", "when": when, "clean": true });
    let made = circus.ask("POST", "/routines", json!({ "terminal": terminal, "routine": routine })).await;
    let id = made["id"].as_str().unwrap();
    circus.pass(1).await;
    let run = circus.until(id, 1, "done").await;
    assert_eq!(run["text"], "Clean.");
    assert_eq!(view().project_of(&chat(&run["session"])), Some(("shop", "Shop")));
    circus.until_closed(&run["session"]).await;
    let closed = circus.ask("GET", "/chats/closed", Value::Null).await;
    let about = closed.as_array().unwrap().iter().find(|chat| chat["session"] == run["session"]).unwrap();
    assert_eq!(about["folder"], json!(shop), "{about}");
    let own = |name: &std::ffi::OsString| !before.contains(name) && name.to_string_lossy().ends_with(".md");
    assert!(!files().iter().any(own), "the project has files of the clown: {:?}", files());

    let path = format!("/clowns/{}", bob["id"].as_str().unwrap());
    let change = |project: Value| json!({ "version": bob["version"], "changes": { "project": project } });
    assert_ne!(circus.status("PATCH", &path, change(Value::Null)).await, "200", "it has no work above the projects");
    let moved = circus.ask("PATCH", &path, change(json!("other"))).await;
    assert_eq!((&moved["project"], &moved["works_in"]), (&json!("other"), &json!(shop)));
    assert_eq!(view().project_of(&chat(&bob["session"])), Some(("other", "Other")));
    circus.stop().await;
}

fn chat(session: &Value) -> Conversation<'_> {
    Conversation { agent: "fake", session: session.as_str().unwrap() }
}

#[tokio::test]
async fn ten_runs_do_not_store_the_chat_of_the_clown_again_and_keep_their_pictures() {
    let circus = Circus::new("routine-ten").await;
    circus.say(&circus.clown["session"], "say<<The only answer.>>").await;
    let page = json!({ "session": circus.clown["session"] });
    let has_answer = async {
        while !circus.ask("POST", "/agents/fake/history", page.clone()).await.to_string().contains("The only answer.") {
            sleep(Duration::from_millis(50)).await;
        }
    };
    timeout(PATIENCE, has_answer).await.expect("the clown does not answer");

    let id = circus.add("Mail", "say<<Nothing new.>>", json!({})).await;
    let store = Store::open(&circus.folder.0.join("history.sqlite")).unwrap();
    let content =
        json!([{ "type": "content", "content": { "type": "image", "mimeType": "image/png", "data": "iVBORw0KGgo=" } }]);
    let step = json!({ "sessionUpdate": "tool_call_update", "toolCallId": "look", "content": content });
    let step = Item::new("toolCallId/look".to_owned(), &step, None);
    let mut first = Value::Null;
    for number in 1..=10 {
        circus.run(&id).await;
        let run = circus.until(&id, number, "done").await;
        circus.until_closed(&run["session"]).await;
        if number == 1 {
            first = run["session"].clone();
            store.save(chat(&first), std::slice::from_ref(&step)).unwrap();
        }
        let page = circus.ask("POST", "/agents/fake/history", json!({ "session": run["session"] })).await.to_string();
        assert!(page.contains("The only answer.") && page.contains("Nothing new."), "{page}");
    }
    let history = Connection::open(circus.folder.0.join("history.sqlite")).unwrap();
    let count = "SELECT count(DISTINCT session) FROM items WHERE item LIKE '%The only answer.%'";
    let count: i64 = history.query_row(count, [], |row| row.get(0)).unwrap();
    assert_eq!(count, 1);

    let has_picture = || store.find(chat(&first), "toolCallId/look").unwrap().unwrap() == step;
    assert!(has_picture());
    let version = circus.routine(&id).await["version"].clone();
    assert_eq!(circus.status("DELETE", &format!("/routines/{id}?version={version}"), Value::Null).await, "204");
    let is_gone = async {
        while has_picture() {
            sleep(Duration::from_millis(50)).await;
        }
    };
    timeout(PATIENCE, is_gone).await.expect("the run of a deleted routine keeps its picture");
    circus.stop().await;
}
