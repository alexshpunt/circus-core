//! The tasks that come from Linear, and the copy that Linear gets. A script stands in for `circus linear`.

mod common;

use std::{fs, path::PathBuf, sync::Arc};

use agent_host::{
    clowns::{CLOWNS, Clowns},
    history::Store,
    journal::Journal,
    list::List,
    routines::ROUTINES,
    tasks::{CopyChange, CopyState, Edit, Filter, Full, Linear, TASKS, Tasks},
    work::Work,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use jiff::Timestamp;
use serde_json::{Value, json};

use common::hosts::Folder;

const FAKE: &str = include_str!("common/fake-linear.mjs");

/// The project `shop` and the private project `diary`.
struct Circus {
    folder: Folder,
    list: Arc<List>,
    tasks: Arc<Tasks>,
}

impl Circus {
    fn start(name: &'static str, issues: &[Value]) -> Self {
        let folder = Folder::new(name);
        let file = |name: &str| folder.0.join(name);
        fs::write(file("linear.mjs"), FAKE).unwrap();
        fs::write(file("linear.log"), "").unwrap();
        let journal = Arc::new(Journal::create(&file("journal")).unwrap());
        let store = Arc::new(Store::open(&file("history.sqlite")).unwrap());
        let list = Arc::new(List::new(file("list.sqlite")));
        let work = Arc::new(Work::new(file("work.sqlite"), &[TASKS, CLOWNS, ROUTINES], journal));
        let clowns = Arc::new(Clowns::new(work.clone(), file("clowns")));
        let tasks = Arc::new(Tasks::new(work, list.clone(), store, None, clowns, Linear::new(file("linear.mjs"))));
        let circus = Self { folder, list, tasks };
        circus.set_linear(&json!({ "issues": issues }));
        for (project, is_private) in [("shop", false), ("diary", true)] {
            let fields = json!({ "name": project, "private": is_private });
            circus.change(&json!({ "op": "add", "id": project, "kind": "project", "fields": fields }));
        }
        circus
    }

    fn file(&self, name: &str) -> PathBuf {
        self.folder.0.join(name)
    }

    fn change(&self, change: &Value) {
        let operation = json!({ "id": uuid::Uuid::now_v7().to_string(), "name": "test", "changes": [change] });
        self.list.change(serde_json::from_value(operation).unwrap()).unwrap();
    }

    fn set_linear(&self, linear: &Value) {
        fs::write(self.file("linear.json"), linear.to_string()).unwrap();
    }

    fn fail_with(&self, failure: Option<&str>) {
        let mut linear: Value = serde_json::from_str(&fs::read_to_string(self.file("linear.json")).unwrap()).unwrap();
        linear["failure"] = json!(failure);
        self.set_linear(&linear);
    }

    /// Somebody changes an issue there.
    fn in_linear(&self, id: &str, fields: &Value) {
        let mut linear: Value = serde_json::from_str(&fs::read_to_string(self.file("linear.json")).unwrap()).unwrap();
        let issues = linear["issues"].as_array_mut().unwrap();
        let issue = issues.iter_mut().find(|issue| issue["id"] == id).unwrap();
        for (name, value) in fields.as_object().unwrap() {
            issue[name] = value.clone();
        }
        self.set_linear(&linear);
    }

    /// As if the pause after a failure were over.
    fn try_now(&self) {
        let work = rusqlite::Connection::open(self.file("work.sqlite")).unwrap();
        work.execute("UPDATE task_linear SET later = NULL", []).unwrap();
    }

    /// The changes that Linear got since the last call.
    fn sent(&self) -> Vec<Value> {
        let log = fs::read_to_string(self.file("linear.log")).unwrap();
        fs::write(self.file("linear.log"), "").unwrap();
        let requests = log.lines().map(|line| serde_json::from_str::<Value>(line).unwrap());
        requests.filter(|request| request["query"].as_str().unwrap().starts_with("mutation")).collect()
    }

    async fn import(&self) -> (usize, usize, Vec<(String, String)>) {
        let done = self.tasks.clone().import(None, "Till".to_owned(), Some("shop".to_owned())).await.unwrap();
        (done.added, done.known, done.renumbered)
    }

    /// Confirms what the copy would send at first, as the user does.
    async fn copy(&self, mut change: Value) -> anyhow::Result<CopyState> {
        let first = self.ask_for_copy(change.clone()).await?;
        let Some(sends) = first.sends else { return Ok(first) };
        change["confirm"] = json!(sends.new.len() + sends.changed.len());
        self.ask_for_copy(change).await
    }

    async fn ask_for_copy(&self, change: Value) -> anyhow::Result<CopyState> {
        self.tasks.clone().change_copy(None, serde_json::from_value::<CopyChange>(change).unwrap()).await
    }

    fn add(&self, project: &str, title: &str) -> Full {
        let edit: Edit = serde_json::from_value(json!({ "title": title, "project": project })).unwrap();
        self.tasks.add(&self.tasks.user().unwrap(), &edit).unwrap()
    }

    fn edit(&self, number: &str, edit: Value) -> Full {
        self.tasks.edit(&self.tasks.user().unwrap(), number, &serde_json::from_value(edit).unwrap()).unwrap().task
    }

    fn milestones(&self) -> Value {
        json!(self.tasks.list().unwrap().milestones)
    }

    fn show(&self, number: &str) -> Value {
        serde_json::to_value(self.tasks.show(&self.tasks.user().unwrap(), number).unwrap()).unwrap()
    }

    fn is_kept_here(&self) -> bool {
        let shop: Filter = serde_json::from_value(json!({ "project": "shop" })).unwrap();
        self.tasks.find(&self.tasks.user().unwrap(), &shop).unwrap().kept_here
    }

    fn numbers(&self) -> Vec<String> {
        let all: Filter =
            serde_json::from_value(json!({ "all": true, "status": ["backlog", "next", "done"] })).unwrap();
        let found = self.tasks.find(&self.tasks.user().unwrap(), &all).unwrap();
        let mut numbers: Vec<_> = found.tasks.into_iter().map(|hit| hit.brief.number).collect();
        numbers.sort();
        numbers
    }
}

fn issue(number: u32, more: Value) -> Value {
    let empty = json!({ "nodes": [], "pageInfo": { "hasNextPage": false, "endCursor": null } });
    let mut issue = json!({
        "id": format!("issue-{number}"),
        "identifier": format!("SHO-{number}"),
        "url": format!("https://linear.app/shop/issue/SHO-{number}"),
        "title": format!("Task {number}"),
        "description": "",
        "priority": 0,
        "createdAt": format!("2026-01-0{number}T10:00:00.000Z"),
        "updatedAt": "2026-02-01T10:00:00.000Z",
        "completedAt": null,
        "canceledAt": null,
        "trashed": null,
        "state": { "id": "backlog", "name": "Backlog", "type": "backlog" },
        "team": { "id": "team" },
        "project": { "id": "till" },
        "parent": null,
        "projectMilestone": null,
        "labels": { "nodes": [] },
        "comments": empty,
        "relations": empty,
        "inverseRelations": empty,
    });
    for (name, value) in more.as_object().unwrap() {
        issue[name] = value.clone();
    }
    issue
}

fn opening() -> Value {
    let (text, date) = ("The doors open", "2026-03-01");
    json!({ "id": "opening", "name": "Opening", "description": text, "targetDate": date, "sortOrder": 2 })
}

fn page(nodes: Value) -> Value {
    json!({ "nodes": nodes, "pageInfo": { "hasNextPage": false, "endCursor": null } })
}

#[tokio::test]
async fn a_project_comes_from_linear_once_with_its_links_and_comments() {
    let comments = json!([
        { "createdAt": "2026-01-03T10:00:00.000Z", "body": "Second", "user": { "name": "Bob" }, "botActor": null },
        { "createdAt": "2026-01-02T10:00:00.000Z", "body": "First", "user": null, "botActor": { "name": "Robot" } },
    ]);
    let circus = Circus::start(
        "linear-import",
        &[
            issue(3, json!({ "parent": { "id": "issue-1" } })),
            issue(
                2,
                json!({
                    "state": { "id": "done", "name": "Done", "type": "completed" }, "completedAt": "2026-01-09T10:00:00.000Z",
                    "relations": page(json!([{ "type": "blocks", "relatedIssue": { "id": "issue-1" } }])),
                }),
            ),
            issue(
                1,
                json!({
                    "state": { "id": "in progress", "name": "In Progress", "type": "started" }, "priority": 2, "description": "Count the money",
                    "labels": { "nodes": [{ "name": "Bug" }] }, "projectMilestone": opening(),
                    "comments": page(comments),
                    "inverseRelations": page(json!([{ "type": "blocks", "issue": { "id": "issue-2" } }])),
                }),
            ),
            issue(4, json!({ "trashed": true })),
        ],
    );
    assert_eq!(circus.import().await, (3, 0, vec![]));
    assert_eq!(circus.import().await, (0, 3, vec![]));
    assert_eq!(circus.numbers(), ["SHO-1", "SHO-2", "SHO-3"]);

    let task = circus.show("SHO-1");
    let brief = [&task["status"], &task["priority"], &task["milestone"], &task["labels"], &task["description"]];
    assert_eq!(json!(brief), json!(["next", "high", "Opening", ["Bug"], "Count the money"]));
    assert_eq!([&task["created"], &task["changed"]], ["2026-01-01T10:00:00.000Z", "2026-02-01T10:00:00.000Z"]);
    assert_eq!([&task["blocked_by"][0]["number"], &task["children"][0]["number"]], ["SHO-2", "SHO-3"]);
    assert_eq!(task["related"], json!([]));
    let opening = &circus.milestones()[0];
    let texts = [&opening["name"], &opening["description"], &opening["date"]];
    assert_eq!(texts, ["Opening", "The doors open", "2026-03-01"]);
    let log: Vec<_> = task["log"].as_array().unwrap().iter().map(|line| json!([line["by"], line["text"]])).collect();
    assert_eq!(log[..2], [json!(["Robot", "First"]), json!(["Bob", "Second"])]);
    assert_eq!(circus.show("SHO-2")["ended"], "2026-01-09T10:00:00.000Z");
    assert!(circus.sent().is_empty(), "Linear stays as it is");
}

#[tokio::test]
async fn a_task_gets_its_texts_from_an_earlier_tool_and_keeps_newer_ones() {
    let line = |time: &str, body: &str| json!({ "createdAt": time, "body": body, "user": { "name": "Bob" }, "botActor": null });
    let comments = json!([
        line("2026-01-02T10:00:00.000Z", "Paint it red"),
        line("2026-01-04T10:00:00.000Z", "## State\n\nThe door is open\n\n_Mirror of the memory_"),
    ]);
    let circus =
        Circus::start("linear-restore", &[issue(1, json!({ "comments": page(comments) })), issue(2, json!({}))]);
    assert!(!circus.is_kept_here());
    circus.import().await;
    assert!(circus.is_kept_here());
    circus.edit("SHO-2", json!({ "findings": "The key is lost" }));
    circus.copy(json!({ "project": "shop", "copies": true })).await.unwrap();
    circus.tasks.clone().copy_changes(false).await.unwrap();
    circus.sent();
    let changed = circus.show("SHO-1")["changed"].clone();

    let milestone = json!({ "time": "2026-01-03T10:00:00.000Z", "author": "Ada", "text": "Chose red" });
    let earlier = json!({ "copies": ["_Mirror of the memory_"], "tasks": [
        { "number": "SHO-1", "state": "The door is open\n", "log": [milestone] },
        { "number": "SHO-2", "findings": "The key is here", "verification": "Looked" },
        { "number": "SHO-9", "state": "Nobody knows it" },
    ] });
    let restore = || {
        let earlier = serde_json::from_value(earlier.clone()).unwrap();
        json!(circus.tasks.restore(&circus.tasks.user().unwrap(), &earlier).unwrap())
    };
    let (different, missing) = (json!([["SHO-2", "findings"]]), json!(["SHO-9"]));
    let first =
        json!({ "texts": 2, "lines": 1, "periods": 0, "copies": 1, "different": different, "missing": missing });
    assert_eq!(restore(), first);
    let again =
        json!({ "texts": 0, "lines": 0, "periods": 0, "copies": 0, "different": different, "missing": missing });
    assert_eq!(restore(), again);

    let task = circus.show("SHO-1");
    assert_eq!([&task["state"], &task["changed"]], [&json!("The door is open"), &changed]);
    let log: Vec<_> = task["log"].as_array().unwrap().iter().map(|line| line["text"].clone()).collect();
    assert_eq!(log[..2], ["Paint it red", "Chose red"]);
    assert_eq!(circus.show("SHO-2")["findings"], "The key is lost");
    circus.tasks.clone().copy_changes(false).await.unwrap();
    assert!(circus.sent().is_empty(), "Linear has these texts already");
}

#[tokio::test]
async fn a_link_that_comes_with_a_later_import_is_no_change_for_linear() {
    let circus = Circus::start("linear-later-link", &[issue(1, json!({}))]);
    circus.import().await;
    let changed = circus.show("SHO-1")["changed"].clone();
    let blocks = page(json!([{ "type": "blocks", "relatedIssue": { "id": "issue-1" } }]));
    circus.set_linear(&json!({ "issues": [issue(1, json!({})), issue(2, json!({ "relations": blocks }))] }));
    assert_eq!(circus.import().await, (1, 1, vec![]));

    let task = circus.show("SHO-1");
    assert_eq!([&task["blocked_by"][0]["number"], &task["changed"]], [&json!("SHO-2"), &changed]);
    let first = circus.ask_for_copy(json!({ "project": "shop", "copies": true })).await.unwrap();
    assert!(first.sends.is_none_or(|sends| sends.new.is_empty() && sends.changed.is_empty()));
}

#[tokio::test]
async fn a_task_of_circus_gives_its_number_to_the_one_from_linear() {
    let circus = Circus::start("linear-numbers", &[issue(1, json!({})), issue(2, json!({}))]);
    for title in ["Paint the door", "Buy a lamp", "Clean the floor"] {
        circus.add("shop", title);
    }
    assert_eq!(circus.numbers(), ["SHO-1", "SHO-2", "SHO-3"]);

    let (added, _, renumbered) = circus.import().await;
    assert_eq!(added, 2);
    let pair = |before: &str, now: &str| (before.to_owned(), now.to_owned());
    assert_eq!(renumbered, [pair("SHO-1", "SHOP-1"), pair("SHO-2", "SHOP-2")]);
    assert_eq!(circus.show("SHO-1")["title"], "Task 1");
    assert_eq!(circus.show("SHOP-1")["title"], "Paint the door");
    assert_eq!(circus.show("SHO-3")["title"], "Clean the floor");
    assert_eq!(circus.add("shop", "Wash the window").brief.number, "SHOP-3");
}

#[tokio::test]
async fn a_task_of_the_github_receiver_comes_by_itself_and_once() {
    let circus = Circus::start("linear-receiver", &[issue(1, json!({}))]);
    circus.import().await;
    let now = Timestamp::now().to_string();
    let from_github =
        |project: Value| json!({ "createdAt": now, "description": "GitHub intake: shop#7.", "project": project });
    circus.set_linear(&json!({ "issues": [
        issue(1, json!({})),
        issue(2, from_github(json!({ "id": "till" }))),
        issue(3, from_github(Value::Null)),
        issue(4, from_github(json!({ "id": "not in Circus" }))),
        issue(5, json!({ "createdAt": now, "description": "Somebody wrote it in Linear" })),
    ] }));
    for _ in 0..2 {
        circus.tasks.clone().look_for_tasks().await.unwrap();
        assert_eq!(circus.numbers(), ["SHO-1", "SHO-2", "SHO-3"]);
    }
    assert_eq!([&circus.show("SHO-2")["project"], &circus.show("SHO-3")["project"]], [&json!("shop"), &Value::Null]);
}

#[tokio::test]
async fn linear_gets_a_copy_only_when_the_user_wants_it_and_one_request_for_many_changes() {
    let circus = Circus::start("linear-copy", &[issue(1, json!({})), issue(2, json!({}))]);
    circus.import().await;
    let number = circus.add("shop", "Paint the door").brief.number;
    circus.tasks.clone().copy_changes(false).await.unwrap();
    assert!(circus.sent().is_empty(), "the copy is off at first");

    assert!(circus.copy(json!({ "project": "shop", "copies": true })).await.unwrap().copies);
    circus.edit(&number, json!({ "state": "The paint is here", "priority": "urgent" }));
    circus.edit(&number, json!({ "title": "Paint the red door", "blocked_by": ["SHO-1"] }));
    circus.tasks.clone().copy_changes(false).await.unwrap();
    let sent = circus.sent();
    // The link changed SHO-1 too, and nobody changed SHO-2.
    assert_eq!(sent.len(), 2);
    let new =
        sent.iter().map(|request| &request["variables"]["fields"]).find(|fields| fields["id"].is_string()).unwrap();
    let head = json!([new["title"], new["stateId"], new["projectId"]]);
    assert_eq!(head, json!([format!("{number} Paint the red door"), "unstarted", "till"]));
    assert_eq!(new["priority"], 1);
    let text = new["description"].as_str().unwrap();
    assert!(text.contains("## State\n\nThe paint is here") && text.contains("SHO-1 Task 1"), "{text}");
    let changed = sent.iter().find(|request| request["variables"]["id"] == "issue-1").unwrap();
    let fields: Vec<_> = changed["variables"]["fields"].as_object().unwrap().keys().collect();
    assert_eq!(fields, ["description"], "only the text of SHO-1 is another one now");
    assert!(circus.show(&number)["linear"]["url"].is_string());

    circus.tasks.clone().copy_changes(false).await.unwrap();
    assert!(circus.sent().is_empty(), "nothing changed since then");
    circus.edit(&number, json!({ "priority": "low" }));
    circus.tasks.clone().copy_changes(false).await.unwrap();
    let sent = circus.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["variables"]["id"], new["id"], "it changes the copy that is there");
}

#[tokio::test]
async fn the_copy_waits_until_the_user_saw_what_it_sends() {
    let circus = Circus::start("linear-confirm", &[issue(1, json!({})), issue(2, json!({}))]);
    circus.import().await;
    circus.edit("SHO-2", json!({ "state": "Half done" }));
    let number = circus.add("shop", "Paint the door").brief.number;
    let on = |count: Option<usize>| circus.ask_for_copy(json!({ "project": "shop", "copies": true, "confirm": count }));
    let waits = on(None).await.unwrap();
    let sends = waits.sends.unwrap();
    assert!(!waits.copies);
    assert_eq!((sends.new, sends.changed), (vec![format!("{number} Paint the door")], vec!["SHO-2 Task 2".to_owned()]));
    circus.add("shop", "Paint the wall");
    assert!(!on(Some(2)).await.unwrap().copies, "the user did not see the new task");
    circus.tasks.clone().copy_changes(false).await.unwrap();
    assert!(circus.sent().is_empty());
    assert!(on(Some(3)).await.unwrap().copies);
    circus.tasks.clone().copy_changes(false).await.unwrap();
    assert_eq!(circus.sent().len(), 3);
}

#[tokio::test]
async fn an_issue_that_linear_sends_to_github_gets_no_copy() {
    let circus = Circus::start("linear-public", &[issue(1, json!({ "syncedWith": [{ "service": "github" }] }))]);
    circus.import().await;
    circus.copy(json!({ "project": "shop", "copies": true })).await.unwrap();
    circus.edit("SHO-1", json!({ "state": "The key is under the mat", "status": "backlog" }));
    circus.tasks.clone().copy_changes(false).await.unwrap();
    assert!(circus.sent().is_empty());
    assert!(circus.show("SHO-1")["linear"]["fault"].as_str().unwrap().contains("github"));
}

#[tokio::test]
async fn a_text_that_mentions_a_person_stays_as_it_is() {
    // The first bytes of such a text as Linear keeps it.
    let state = STANDARD.encode(b"\x01\x02suggestion_userMentions(");
    let mention = json!({ "description": "Ask @ada", "documentContent": { "contentState": state } });
    let circus = Circus::start("linear-mention", &[issue(1, mention)]);
    circus.import().await;
    circus.copy(json!({ "project": "shop", "copies": true })).await.unwrap();
    circus.edit("SHO-1", json!({ "state": "Asked", "priority": "low" }));
    circus.tasks.clone().copy_changes(false).await.unwrap();
    assert_eq!(circus.sent()[0]["variables"]["fields"], json!({ "priority": 4 }));
    assert!(circus.show("SHO-1")["linear"]["fault"].as_str().unwrap().contains("mentions a person"));
}

#[tokio::test]
async fn the_copy_leaves_what_somebody_changed_in_linear() {
    let started = json!({ "id": "review", "name": "In Review", "type": "started" });
    let circus = Circus::start("linear-newer", &[issue(1, json!({ "state": started }))]);
    circus.import().await;
    circus.copy(json!({ "project": "shop", "copies": true })).await.unwrap();
    circus.edit("SHO-1", json!({ "findings": "The door is red" }));
    circus.tasks.clone().copy_changes(false).await.unwrap();
    let sent = circus.sent();
    let fields: Vec<_> = sent[0]["variables"]["fields"].as_object().unwrap().keys().collect();
    assert_eq!(fields, ["description"], "the status of Linear is more exact, and nobody changed it here");

    circus.in_linear("issue-1", &json!({ "title": "A title from the phone" }));
    circus.edit("SHO-1", json!({ "title": "A title of an agent", "priority": "urgent" }));
    circus.tasks.clone().copy_changes(false).await.unwrap();
    let sent = circus.sent();
    assert_eq!(sent[0]["variables"]["fields"], json!({ "priority": 1 }));
    let fault = circus.show("SHO-1")["linear"]["fault"].clone();
    assert!(fault.as_str().unwrap().contains("title"), "{fault}");
    circus.edit("SHO-1", json!({ "priority": "low" }));
    circus.tasks.clone().copy_changes(false).await.unwrap();
    assert_eq!(circus.sent()[0]["variables"]["fields"], json!({ "priority": 4 }), "the title stays newer");
}

#[tokio::test]
async fn a_task_of_an_inner_project_goes_to_the_nearest_project_in_linear() {
    let circus = Circus::start("linear-inner", &[]);
    let add = |id: &str, parent: &str, is_private: bool| {
        let fields = json!({ "name": id, "private": is_private });
        circus.change(&json!({ "op": "add", "id": id, "kind": "project", "parent": parent, "fields": fields }));
    };
    add("window", "shop", false);
    add("safe", "shop", true);
    circus.add("window", "Clean the glass");
    circus.add("safe", "Change the lock");
    circus.copy(json!({ "project": "shop", "copies": true, "to": "Till" })).await.unwrap();
    circus.tasks.clone().copy_changes(false).await.unwrap();
    let sent = circus.sent();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].to_string().contains("Clean the glass"));
}

#[tokio::test]
async fn a_task_says_why_linear_did_not_take_it_and_a_lost_answer_makes_no_second_copy() {
    let circus = Circus::start("linear-refusal", &[]);
    let number = circus.add("shop", "Paint the door").brief.number;
    circus.copy(json!({ "project": "shop", "copies": true, "to": "Till" })).await.unwrap();
    circus.fail_with(Some("The title is too long"));
    circus.tasks.clone().copy_changes(false).await.unwrap();
    assert_eq!(circus.show(&number)["linear"]["fault"], "The title is too long");
    circus.sent();
    circus.tasks.clone().copy_changes(false).await.unwrap();
    assert!(circus.sent().is_empty(), "it does not try again at once");

    circus.fail_with(Some("lost"));
    circus.try_now();
    circus.tasks.clone().copy_changes(false).await.unwrap_err();
    circus.fail_with(None);
    circus.try_now();
    circus.sent();
    circus.tasks.clone().copy_changes(false).await.unwrap();
    assert!(circus.sent().is_empty(), "the first try made the issue already, with the same texts");
    assert!(circus.show(&number)["linear"]["copied"].is_string());
    assert_eq!(circus.show(&number)["linear"]["fault"], Value::Null);
}

#[tokio::test]
async fn linear_gets_nothing_of_a_private_project() {
    let circus = Circus::start("linear-private", &[issue(1, json!({}))]);
    let error = circus.copy(json!({ "project": "diary", "copies": true, "to": "Till" })).await.err().unwrap();
    assert!(error.to_string().contains("no project diary"), "{error}");

    circus.import().await;
    circus.copy(json!({ "project": "shop", "copies": true })).await.unwrap();
    let secret = circus.add("diary", "A secret").brief.number;
    circus.edit("SHO-1", json!({ "state": "Open", "related": [secret] }));
    circus.tasks.clone().copy_changes(false).await.unwrap();
    let sent = circus.sent();
    assert_eq!(sent.len(), 1);
    assert!(!sent[0].to_string().contains("A secret"));

    let set_private = |is_private: bool| {
        circus.change(&json!({ "op": "set", "id": "shop", "fields": { "private": is_private } }));
    };
    set_private(true);
    circus.edit("SHO-1", json!({ "findings": "Private" }));
    circus.tasks.clone().copy_changes(false).await.unwrap();
    set_private(false);
    circus.tasks.clone().copy_changes(false).await.unwrap();
    assert!(circus.sent().is_empty(), "the copy stays off until the user turns it on again");
    assert!(!circus.copy(json!({ "project": "shop" })).await.unwrap().copies);
}

#[tokio::test]
async fn linear_gets_the_changes_in_rounds_and_a_failed_round_loses_nothing() {
    let circus = Circus::start("linear-rounds", &[]);
    let round = || circus.tasks.clone().make_due_round();
    let copy = |change: Value| circus.ask_for_copy(change);
    let numbers = ["Paint the door", "Paint the wall"].map(|title| circus.add("shop", title).brief.number);
    round().await.unwrap();
    let state = copy(json!({ "project": "shop" })).await.unwrap();
    assert_eq!((state.rounds.minutes.get(), state.rounds.ended), (30, None), "nobody uses Linear");

    circus.copy(json!({ "project": "shop", "copies": true, "to": "Till" })).await.unwrap();
    assert_eq!(copy(json!({ "project": "shop" })).await.unwrap().waits, 2);
    let all = circus.tasks.copies().unwrap();
    assert_eq!((all.len(), all[0].project.as_str(), all[0].waits), (1, "shop", 2));
    round().await.unwrap();
    assert_eq!(circus.sent().len(), 2);
    circus.edit(&numbers[0], json!({ "priority": "low" }));
    round().await.unwrap();
    assert!(circus.sent().is_empty(), "the last round was a moment ago");

    circus.fail_with(Some("lost"));
    let failed = copy(json!({ "project": "shop", "now": true })).await.unwrap();
    assert!(failed.rounds.fault.is_some());
    assert_eq!((failed.waits, failed.refused), (1, Vec::new()), "the task has no fault");
    assert_eq!(circus.show(&numbers[0])["linear"]["fault"], Value::Null);
    circus.fail_with(None);
    circus.edit(&numbers[1], json!({ "priority": "low" }));
    circus.sent();
    let done = copy(json!({ "project": "shop", "now": true, "minutes": 5 })).await.unwrap();
    assert_eq!((done.waits, done.rounds.fault, done.rounds.minutes.get()), (0, None, 5));

    circus.edit(&numbers[1], json!({ "priority": "high" }));
    let work = rusqlite::Connection::open(circus.file("work.sqlite")).unwrap();
    let ago = format!("{:.3}", Timestamp::now() - jiff::SignedDuration::from_mins(6));
    work.execute("UPDATE task_linear_rounds SET ended = ?", [ago]).unwrap();
    circus.sent();
    round().await.unwrap();
    assert_eq!(circus.sent().len(), 1, "the pause of five minutes is over");
}

#[tokio::test]
async fn a_linear_project_names_the_project_that_has_its_tasks() {
    let circus = Circus::start("linear-id", &[issue(1, json!({}))]);
    let find = |project: &str| {
        let filter: Filter = serde_json::from_value(json!({ "project": project })).unwrap();
        circus.tasks.find(&circus.tasks.user().unwrap(), &filter)
    };
    assert!(find("till").is_err(), "its tasks are still there");
    circus.import().await;
    let found = find("till").unwrap();
    assert!(found.kept_here && found.count == 1);
    assert!(circus.add("till", "Paint the door").brief.number.starts_with("SHO"));
}

#[tokio::test]
async fn a_project_from_before_the_milestones_gets_its_parents_once_and_linear_no_change() {
    let related = page(json!([{ "type": "related", "relatedIssue": { "id": "issue-1" } }]));
    let issues = json!([
        issue(1, json!({ "projectMilestone": opening() })),
        issue(2, json!({ "parent": { "id": "issue-1" } })),
        issue(3, json!({ "parent": { "id": "issue-1" }, "relations": related })),
        issue(4, json!({ "parent": { "id": "issue-1" } })),
    ]);
    let circus = Circus::start("linear-parents", issues.as_array().unwrap());
    circus.import().await;
    circus.copy(json!({ "project": "shop", "copies": true })).await.unwrap();
    // As the host from before left it.
    let work = rusqlite::Connection::open(circus.file("work.sqlite")).unwrap();
    work.execute_batch(
        "INSERT OR IGNORE INTO task_links SELECT id, 'related', parent FROM tasks WHERE parent IS NOT NULL;
        UPDATE tasks SET parent = NULL; DELETE FROM task_milestones;
        UPDATE tasks SET milestone = 'Opening' WHERE number = 'SHO-3';
        UPDATE task_linear SET known = json_remove(known, '$.placed');",
    )
    .unwrap();
    circus.edit("SHO-2", json!({ "title": "Paint the door" }));
    circus.edit("SHO-4", json!({ "parent": "SHO-2" }));
    circus.tasks.clone().copy_changes(false).await.unwrap();
    circus.sent();
    let before = circus.show("SHO-2")["changed"].clone();
    let empty = json!({ "id": "closing", "name": "Closing", "sortOrder": 1 });
    circus.set_linear(&json!({ "issues": issues, "milestones": [opening(), empty] }));

    for parents in [2, 0] {
        let done = circus.tasks.clone().import(None, "Till".to_owned(), Some("shop".to_owned())).await.unwrap();
        assert_eq!((done.added, done.parents), (0, parents));
    }
    let names: Vec<_> = circus.milestones().as_array().unwrap().iter().map(|one| one["name"].clone()).collect();
    assert_eq!(names, ["Closing", "Opening"]);
    assert_eq!(circus.milestones()[1]["description"], "The doors open");
    let epic = circus.show("SHO-1");
    let numbers =
        |tasks: &Value| tasks.as_array().unwrap().iter().map(|task| task["number"].clone()).collect::<Vec<_>>();
    assert_eq!(
        (numbers(&epic["children"]), numbers(&epic["related"])),
        (vec![json!("SHO-2"), json!("SHO-3")], vec![json!("SHO-3"), json!("SHO-4")])
    );
    assert_eq!(
        (&circus.show("SHO-4")["parent"]["number"], &circus.show("SHO-2")["changed"]),
        (&json!("SHO-2"), &before)
    );
    circus.tasks.clone().copy_changes(false).await.unwrap();
    let sent: Vec<_> = circus.sent().iter().map(|request| request["variables"].clone()).collect();
    let [sent] = &sent[..] else { panic!("Linear knows all the rest: {sent:?}") };
    assert_eq!([&sent["id"], &sent["fields"]["projectMilestoneId"]], ["issue-3", "opening"]);
}

#[tokio::test]
async fn linear_gets_the_parent_and_the_milestone_of_a_task() {
    let circus = Circus::start("linear-place", &[issue(1, json!({}))]);
    circus.import().await;
    circus.copy(json!({ "project": "shop", "copies": true })).await.unwrap();
    let user = circus.tasks.user().unwrap();
    let milestone = |fields: Value| serde_json::from_value(fields).unwrap();
    let beta = milestone(json!({ "name": "Beta", "description": "It sells" }));
    circus.tasks.add_milestone(&user, Some("shop"), &beta).unwrap();
    let door = circus.add("shop", "Paint the door").brief.number;
    let epic = circus.add("shop", "Paint").brief.number;
    circus.edit(&door, json!({ "parent": epic, "milestone": "Beta" }));
    circus.edit("SHO-1", json!({ "parent": epic }));
    circus.tasks.clone().copy_changes(false).await.unwrap();
    let sent: Vec<_> = circus.sent().into_iter().map(|request| request["variables"].clone()).collect();
    assert_eq!(sent.len(), 4, "{sent:?}");
    let (beta, epic_there) = (&sent[0]["fields"], &sent[1]["fields"]);
    assert_eq!(json!([beta["name"], beta["description"], beta["projectId"]]), json!(["Beta", "It sells", "till"]));
    let of = |title: &str| {
        sent.iter()
            .map(|one| &one["fields"])
            .find(|fields| fields["title"].as_str().is_some_and(|text| text.ends_with(title)))
    };
    let door_there = of("Paint the door").unwrap();
    assert_eq!([&door_there["parentId"], &door_there["projectMilestoneId"]], [&epic_there["id"], &beta["id"]]);
    let first = sent.iter().find(|one| one["id"] == "issue-1").unwrap();
    assert_eq!(first["fields"]["parentId"], epic_there["id"]);

    let renamed = milestone(json!({ "name": "First shop" }));
    let named = serde_json::from_value(json!({ "name": "Beta", "project": "shop" })).unwrap();
    circus.tasks.edit_milestone(&user, &named, &renamed).unwrap();
    circus.edit(&door, json!({ "parent": "none" }));
    circus.tasks.clone().copy_changes(false).await.unwrap();
    let sent: Vec<_> = circus.sent().iter().map(|request| request["variables"]["fields"].clone()).collect();
    assert_eq!(sent, [json!({ "name": "First shop" }), json!({ "parentId": null })]);
    circus.tasks.clone().copy_changes(false).await.unwrap();
    assert!(circus.sent().is_empty());
}
