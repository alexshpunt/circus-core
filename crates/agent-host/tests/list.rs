//! The list of projects and chats, as the windows of several apps use it.

mod common;

use std::{fs, net::SocketAddr, path::PathBuf, sync::Arc};

use agent_host::{
    journal::Journal,
    list::List,
    server::{self, service},
};
use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use common::{ask, empty_history, exchange, hosts::Folder, records};

struct Core {
    list: List,
    folder: Folder,
}

impl Core {
    fn new(name: &str) -> Self {
        let folder = Folder::new(&format!("list-{name}"));
        Self { list: List::new(folder.0.join("list.sqlite")), folder }
    }

    fn file(&self) -> PathBuf {
        self.folder.0.join("list.sqlite")
    }

    /// The host ends, something happens to the file, and the next host starts.
    fn restart(&mut self, happens: impl FnOnce(&PathBuf)) {
        self.list = List::new(self.folder.0.join("nothing"));
        happens(&self.file());
        self.list = List::new(self.file());
    }

    fn run(&self, id: &str, changes: Value) -> Value {
        let operation = json!({ "id": id, "window": "w1", "name": "test", "changes": changes });
        to_json(self.list.change(serde_json::from_value(operation).unwrap()).unwrap())
    }

    /// The result of one change.
    fn change(&self, change: Value) -> Value {
        let id = uuid::Uuid::now_v7().to_string();
        self.run(&id, json!([change]))["results"][0].clone()
    }

    fn add(&self, id: &str, parent: Option<&str>) {
        let added = self.change(json!({ "op": "add", "id": id, "kind": "chat", "parent": parent }));
        assert_eq!(added, json!({ "id": id }));
    }

    fn read(&self) -> Value {
        self.read_after(0)
    }

    fn read_after(&self, rev: i64) -> Value {
        to_json(self.list.read(rev).unwrap())
    }

    fn rev(&self) -> i64 {
        self.read()["rev"].as_i64().unwrap()
    }

    /// The IDs in their order.
    fn order(&self, parent: Option<&str>) -> Vec<String> {
        let list = self.read();
        let rows = list["rows"].as_array().unwrap().iter().filter(|row| row["parent"].as_str() == parent);
        rows.map(|row| row["id"].as_str().unwrap().to_owned()).collect()
    }

    fn row(&self, id: &str) -> Value {
        self.read()["rows"].as_array().unwrap().iter().find(|row| row["id"] == id).cloned().unwrap_or_default()
    }

    fn part(&self, row: &str, key: &str) -> Value {
        let list = self.read();
        let mut parts = list["parts"].as_array().unwrap().iter();
        parts.find(|part| part["row"] == row && part["key"] == key).cloned().unwrap_or_default()
    }

    fn import(&self, import: &Value) -> Value {
        to_json(self.list.import(serde_json::from_value(import.clone()).unwrap()).unwrap())
    }

    fn restore(&self, copy: &Value) -> Value {
        to_json(self.list.restore(serde_json::from_value(copy.clone()).unwrap()).unwrap())
    }

    fn backups(&self) -> Vec<PathBuf> {
        let Ok(files) = fs::read_dir(self.folder.0.join("list-backups")) else { return Vec::new() };
        let mut files: Vec<_> = files.map(|file| file.unwrap().path()).collect();
        files.sort();
        files
    }

    /// Looks into the file from the outside.
    fn query(&self, sql: &str) -> Value {
        let database = Connection::open(self.file()).unwrap();
        database.query_row(sql, [], |row| row.get::<_, Option<String>>(0)).unwrap().into()
    }
}

fn to_json(value: impl serde::Serialize) -> Value {
    serde_json::to_value(value).unwrap()
}

fn draft(row: &str, value: &str, from: Option<i64>) -> Value {
    json!({ "op": "part", "row": row, "key": "draft", "value": value, "from": from })
}

#[test]
fn a_window_reads_only_what_changed() {
    let core = Core::new("changes");
    core.add("shop", None);
    core.add("pay", Some("shop"));
    let before = core.rev();
    core.change(json!({ "op": "set", "id": "pay", "fields": { "name": "Pay" } }));
    core.change(draft("shop", "Hello", None));
    core.add("old", None);
    core.change(json!({ "op": "remove", "id": "old" }));

    let news = core.read_after(before);
    assert_eq!(news["rows"].as_array().unwrap().len(), 1);
    assert_eq!((&news["rows"][0]["id"], &news["rows"][0]["fields"]), (&json!("pay"), &json!({ "name": "Pay" })));
    assert_eq!((&news["parts"][0]["value"], &news["removed"]), (&json!("Hello"), &json!(["old"])));
    assert_eq!(core.read_after(core.rev())["rows"], json!([]));
}

#[test]
fn an_operation_has_an_effect_only_once_and_completely() {
    let core = Core::new("once");
    core.add("shop", None);
    let changes = json!([
        { "op": "add", "id": "pay", "kind": "chat", "parent": "shop" },
        { "op": "set", "id": "shop", "fields": { "archived": true } },
    ]);
    let first = core.run("same", changes.clone());
    core.change(json!({ "op": "set", "id": "shop", "fields": { "archived": false } }));
    let again = core.run("same", changes);
    assert_eq!(again["results"], first["results"]);
    assert_eq!(core.row("shop")["fields"], json!({ "archived": false }));
    assert_eq!(again["rev"], json!(core.rev()), "the answer has the state of now");
}

#[test]
fn a_change_keeps_what_an_older_app_does_not_know() {
    let core = Core::new("unknown");
    let fields = json!({ "name": "Shop", "future": { "deep": [1] } });
    core.change(json!({ "op": "add", "id": "shop", "kind": "future-kind", "fields": fields }));
    core.change(json!({ "op": "set", "id": "shop", "fields": { "name": null, "icon": "bag" } }));
    let row = core.row("shop");
    assert_eq!(row["kind"], "future-kind");
    assert_eq!(row["fields"], json!({ "future": { "deep": [1] }, "icon": "bag" }));
}

#[test]
fn two_windows_add_the_same_session_once() {
    let core = Core::new("identity");
    let add = |id: &str| core.change(json!({ "op": "add", "id": id, "kind": "chat", "identity": "/codex/s1" }));
    assert_eq!(add("a"), json!({ "id": "a" }));
    assert_eq!(add("b"), json!({ "id": "a" }));
    assert_eq!(core.order(None), ["a"]);

    core.add("c", None);
    let taken = core.change(json!({ "op": "set", "id": "c", "identity": "/codex/s1", "fields": { "name": "C" } }));
    assert_eq!(taken, json!({ "skipped": "identity", "id": "a" }));
    core.change(json!({ "op": "set", "id": "c", "identity": "/codex/s2" }));
    core.change(json!({ "op": "set", "id": "c", "fields": { "name": "C" } }));
    assert_eq!(core.row("c")["identity"], "/codex/s2", "a later change keeps it");
}

#[test]
fn a_move_keeps_the_order_of_all_others() {
    let core = Core::new("move");
    for id in ["a", "b", "c", "d"] {
        core.add(id, None);
    }
    let to = |id: &str, parent: Option<&str>, before: Option<&str>| {
        core.change(json!({ "op": "move", "id": id, "parent": parent, "before": before }))
    };
    let before = core.rev();
    assert_eq!(to("d", None, Some("b")), json!({}));
    assert_eq!(core.order(None), ["a", "d", "b", "c"]);
    assert_eq!(core.read_after(before)["rows"].as_array().unwrap().len(), 1, "only the moved row");
    to("a", None, None);
    to("c", None, Some("d"));
    assert_eq!(core.order(None), ["c", "d", "b", "a"]);

    // So often that no number is left between two rows. As one operation it is one write to the disk.
    let moves = ["b", "a"].map(|id| json!({ "op": "move", "id": id, "parent": null, "before": "d" }));
    core.run("many-moves", vec![moves; 60].concat().into());
    assert_eq!(core.order(None), ["c", "b", "a", "d"]);

    assert_eq!(to("a", Some("d"), Some("gone")), json!({}));
    to("b", Some("d"), Some("c"));
    assert_eq!(core.order(Some("d")), ["a", "b"], "a neighbor that is not there means the end");
    assert_eq!(to("a", Some("gone"), None), json!({ "skipped": "no_parent" }));
    assert_eq!(to("d", Some("a"), None), json!({ "skipped": "cycle" }));
    assert_eq!(to("d", Some("d"), None), json!({ "skipped": "cycle" }));
    assert_eq!(to("gone", None, None), json!({ "skipped": "no_row" }));
}

#[test]
fn a_removed_chat_leaves_nothing_and_does_not_come_back() {
    let core = Core::new("remove");
    core.add("shop", None);
    core.add("pay", Some("shop"));
    core.add("other", None);
    core.change(json!({ "op": "set", "id": "pay", "fields": { "name": "Secret" } }));
    core.change(draft("pay", "Secret", None));
    let removed = core.change(json!({ "op": "remove", "id": "shop" }));
    assert_eq!(removed, json!({ "removed": ["shop", "pay"] }));
    assert_eq!((core.order(None), &core.read()["parts"]), (vec!["other".to_owned()], &json!([])));
    let log = core.query("SELECT group_concat(change) FROM changes");
    assert!(!log.as_str().unwrap().contains("Secret"), "{log}");

    let add = json!({ "op": "add", "id": "pay", "kind": "chat" });
    assert_eq!(core.change(add), json!({ "skipped": "removed" }));
    assert_eq!(core.change(draft("pay", "Late", None)), json!({ "skipped": "no_row" }));
    let set = json!({ "op": "set", "id": "pay", "fields": { "name": "Late" } });
    assert_eq!(core.change(set), json!({ "skipped": "no_row" }));
    assert_eq!(core.change(json!({ "op": "remove", "id": "pay" })), json!({ "skipped": "no_row" }));
}

#[test]
fn a_draft_does_not_take_the_place_of_a_newer_one() {
    let core = Core::new("draft");
    core.add("pay", None);
    assert_eq!(core.change(draft("pay", "One", Some(0))), json!({}));
    let first = core.part("pay", "draft")["rev"].as_i64().unwrap();
    assert_eq!(core.change(draft("pay", "Two", Some(first))), json!({}));
    let second = core.part("pay", "draft")["rev"].as_i64().unwrap();
    assert_eq!(core.change(draft("pay", "Three", Some(first))), json!({ "conflict": second }));
    assert_eq!(core.change(draft("pay", "Two", Some(first))), json!({}), "the same text is no conflict");
    assert_eq!(core.part("pay", "draft")["value"], "Two");

    core.change(json!({ "op": "part", "row": "pay", "key": "draft", "value": null }));
    let gone = core.part("pay", "draft");
    assert_eq!(gone["value"], Value::Null, "the other windows learn that it is gone");
    assert_eq!(core.change(draft("pay", "Three", Some(second))), json!({ "conflict": gone["rev"] }));
}

#[test]
fn a_part_with_an_end_goes_away() {
    let core = Core::new("expires");
    core.add("pay", None);
    core.change(json!({ "op": "part", "row": "pay", "key": "sent/1", "value": "Hi", "keep_days": 30 }));
    core.change(draft("pay", "Stays", None));
    assert!(core.part("pay", "sent/1")["expires"].is_string());
    let past = "UPDATE parts SET expires = '2020-01-01T00:00:00.000Z' WHERE expires IS NOT NULL";
    Connection::open(core.file()).unwrap().execute(past, []).unwrap();
    core.add("other", None);
    assert_eq!(core.part("pay", "sent/1"), Value::Null);
    assert_eq!(core.part("pay", "draft")["value"], "Stays");
}

#[test]
fn the_log_has_the_values_from_before_and_stays_small() {
    let core = Core::new("log");
    core.add("shop", None);
    core.change(json!({ "op": "set", "id": "shop", "fields": { "name": "Shop" } }));
    core.change(json!({ "op": "set", "id": "shop", "fields": { "name": "Store" } }));
    let last = "SELECT change FROM changes ORDER BY operation DESC LIMIT 1";
    let expected = json!({ "op": "set", "before": { "name": "Shop" }, "after": { "name": "Store" } });
    assert_eq!(serde_json::from_str::<Value>(core.query(last).as_str().unwrap()).unwrap(), expected);

    let picture = "x".repeat(510_000);
    core.change(json!({ "op": "set", "id": "shop", "fields": { "icon": picture } }));
    core.change(draft("shop", &picture, None));
    let bytes = "SELECT CAST(sum(length(change)) AS TEXT) FROM changes";
    assert!(core.query(bytes).as_str().unwrap().parse::<usize>().unwrap() < 1000);

    // Old operations and too many of them.
    let database = Connection::open(core.file()).unwrap();
    database.execute("UPDATE operations SET time = '2020-01-01T00:00:00.000Z' WHERE seq = 1", []).unwrap();
    let many = "WITH RECURSIVE n(i) AS (SELECT 100 UNION ALL SELECT i + 1 FROM n WHERE i < 5200)
        INSERT INTO operations SELECT i, i, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), NULL, 'many' FROM n";
    database.execute(many, []).unwrap();
    database.execute("INSERT INTO changes SELECT seq, 'shop', '{}' FROM operations WHERE seq >= 100", []).unwrap();
    drop(database);
    core.add("a", None);
    assert_eq!(core.query("SELECT CAST(count(*) AS TEXT) FROM operations"), "5000");
    assert_eq!(core.query("SELECT CAST(max(seq) AS TEXT) FROM operations"), "5201", "the newest stay");

    let database = Connection::open(core.file()).unwrap();
    let large = "UPDATE changes SET change = printf('%.*c', 1000000, 'x') WHERE operation > 5190";
    database.execute(large, []).unwrap();
    drop(database);
    core.add("b", None);
    assert!(core.query(bytes).as_str().unwrap().parse::<usize>().unwrap() <= 5_000_000);
}

#[test]
fn a_move_beside_a_large_comment_is_small() {
    let core = Core::new("size");
    core.add("a", None);
    core.add("b", None);
    let picture = json!({ "shot": "x".repeat(510_000) });
    core.change(json!({ "op": "part", "row": "a", "key": "comment/1", "value": picture }));
    let before = core.rev();
    let answer = core.run("move", json!([{ "op": "move", "id": "b", "parent": null, "before": "a" }]));
    assert!(answer.to_string().len() < 300, "{answer}");
    let news = core.read_after(before).to_string();
    assert!(news.len() < 500, "{news}");
}

/// The list of a window from before the host had one.
fn old_window(import: &str, session: &str, text: &str) -> Value {
    json!({
        "id": import,
        "rows": [
            { "id": "n1", "kind": "project", "parent": null, "fields": { "name": import }, "identity": null },
            { "id": "n157", "kind": "chat", "parent": "n1", "fields": {}, "identity": session },
        ],
        "parts": [{ "row": "n157", "key": "draft", "value": text }],
    })
}

#[test]
fn an_import_comes_only_once_and_can_bring_more_later() {
    let core = Core::new("import");
    let mut window = old_window("app/1", "s1", "Hello");
    assert_eq!(core.import(&window)["ids"], json!({ "n1": "n1", "n157": "n157" }));
    core.change(json!({ "op": "set", "id": "n1", "fields": { "name": "New name" } }));
    core.change(json!({ "op": "remove", "id": "n157" }));

    let row = json!({ "id": "n158", "kind": "chat", "parent": "n1", "fields": {}, "identity": "s2" });
    window["rows"].as_array_mut().unwrap().push(row);
    core.import(&window);
    assert_eq!(core.read()["imports"], json!(["app/1"]));
    assert_eq!(core.row("n1")["fields"]["name"], "New name");
    assert_eq!(core.order(Some("n1")), ["n158"], "a removed chat stays away");
}

#[test]
fn two_imports_with_the_same_ids_stay_separate() {
    let core = Core::new("imports");
    core.import(&old_window("app/1", "s1", "One"));
    let second = core.import(&old_window("app/2", "s2", "Two"));
    let (project, chat) = (second["ids"]["n1"].as_str().unwrap(), second["ids"]["n157"].as_str().unwrap());
    assert_ne!(project, "n1");
    assert_eq!(core.order(None), ["n1", project], "its rows come after the others");
    assert_eq!(core.order(Some(project)), [chat]);
    assert_eq!(core.part("n157", "draft")["value"], "One");
    assert_eq!(core.part(chat, "draft")["value"], "Two");

    // The same chat in a third window.
    let third = core.import(&old_window("app/3", "s1", "Three"));
    assert_eq!(third["ids"]["n157"], "n157");
    assert_eq!(third["conflicts"], json!([{ "row": "n157", "key": "draft" }]));
    assert_eq!(core.part("n157", "draft")["value"], "One");
}

#[test]
fn an_import_goes_back_only_if_nothing_came_after_it() {
    let core = Core::new("take-back");
    core.add("mine", None);
    core.import(&old_window("app/1", "s1", "One"));
    assert!(core.list.take_back("app/2").unwrap().is_none());
    assert!(core.list.take_back("app/1").unwrap().is_some());
    let list = core.read();
    assert_eq!((core.order(None), &list["parts"], &list["imports"]), (vec!["mine".to_owned()], &json!([]), &json!([])));

    // It can come again.
    let again = core.import(&old_window("app/1", "s1", "One"));
    let chat = again["ids"]["n157"].as_str().unwrap();
    assert_eq!(core.part(chat, "draft")["value"], "One");
    core.add("later", None);
    assert!(core.list.take_back("app/1").unwrap().is_none());
    assert_eq!(core.order(None).len(), 3);
}

/// A list with a backup from before the last changes, and the copy that a window has of the last state.
fn with_old_backup(name: &str) -> (Core, Value) {
    let core = Core::new(name);
    let changes = json!([
        { "op": "add", "id": "shop", "kind": "project", "fields": { "name": "Old" } },
        { "op": "add", "id": "pay", "kind": "chat", "parent": "shop", "identity": "s1" },
        { "op": "add", "id": "gone", "kind": "chat", "parent": "shop" },
    ]);
    core.run("first", changes);
    assert_eq!(core.backups().len(), 1, "the first change of a day makes one");
    core.add("late", Some("shop"));
    core.change(json!({ "op": "set", "id": "shop", "fields": { "name": "New" } }));
    core.change(draft("pay", "Text", None));
    core.change(json!({ "op": "remove", "id": "gone" }));
    let copy = core.read();
    (core, copy)
}

/// The list has everything of the window, and nothing twice.
fn check_restored(core: &Core, copy: &Value) {
    assert_eq!(core.row("shop")["fields"]["name"], "New");
    let chats = core.order(Some("shop"));
    assert_eq!(chats.iter().filter(|id| *id != "gone").collect::<Vec<_>>(), ["pay", "late"]);
    assert_eq!(core.part("pay", "draft")["value"], "Text");
    let list = core.read();
    assert_ne!(list["generation"], copy["generation"]);
    assert!(list["rev"].as_i64() > copy["rev"].as_i64());
}

#[test]
fn a_missing_damaged_or_empty_file_comes_back_from_the_backup() {
    type Damage = fn(&PathBuf);
    let damages: [(&str, Damage); 3] = [
        ("missing", |file| fs::remove_file(file).unwrap()),
        ("damaged", |file| fs::write(file, "This is no database. ".repeat(500)).unwrap()),
        ("empty", |file| fs::write(file, "").unwrap()),
    ];
    for (name, damage) in damages {
        let (mut core, copy) = with_old_backup(name);
        core.restart(damage);
        let list = core.read();
        assert_eq!(list["list"], copy["list"], "{name}");
        assert_eq!(core.row("shop")["fields"]["name"], "Old");
        let files = fs::read_dir(&core.folder.0).unwrap().map(|file| file.unwrap().file_name());
        let aside = files.filter(|file| file.to_str().unwrap().contains(".damaged-")).count();
        assert_eq!(aside, usize::from(name != "missing"), "{name}: the damaged file stays");

        core.restore(&copy);
        check_restored(&core, &copy);
        // The second window had the same copy, and the user already renamed the project again.
        core.change(json!({ "op": "set", "id": "shop", "fields": { "name": "Newest" } }));
        let rows = core.read()["rows"].as_array().unwrap().len();
        core.restore(&copy);
        assert_eq!(core.row("shop")["fields"]["name"], "Newest", "{name}");
        assert_eq!(core.read()["rows"].as_array().unwrap().len(), rows, "{name}");
    }
}

#[test]
fn a_damage_during_the_work_does_not_need_a_restart() {
    let (core, copy) = with_old_backup("damage");
    let mut bytes = fs::read(core.file()).unwrap();
    bytes.fill(b'x');
    fs::write(core.file(), bytes).unwrap();
    assert!(core.list.read(0).is_err());
    assert_eq!(core.row("shop")["fields"]["name"], "Old");
    core.restore(&copy);
    check_restored(&core, &copy);
}

#[test]
fn the_newer_copy_of_two_windows_wins() {
    let (mut core, newer) = with_old_backup("two-copies");
    let mut older = newer.clone();
    let shop = older["rows"].as_array_mut().unwrap().iter_mut().find(|row| row["id"] == "shop").unwrap();
    shop["fields"]["name"] = "Between".into();
    shop["rev"] = (shop["rev"].as_i64().unwrap() - 1).into();
    for (first, second) in [(&older, &newer), (&newer, &older)] {
        core.restart(|file| fs::remove_file(file).unwrap());
        for backup in core.backups().iter().skip(1) {
            fs::remove_file(backup).unwrap();
        }
        core.restore(first);
        core.restore(second);
        check_restored(&core, &newer);
    }
}

#[test]
fn a_list_without_a_backup_comes_back_from_the_windows() {
    let (mut core, copy) = with_old_backup("no-backup");
    core.restart(|file| {
        fs::remove_file(file).unwrap();
        fs::remove_dir_all(file.with_file_name("list-backups")).unwrap();
    });
    let empty = core.read();
    assert_ne!(empty["list"], copy["list"]);
    assert_eq!(empty["rows"], json!([]));
    core.restore(&copy);
    assert_eq!(core.read()["list"], copy["list"], "the first window brings back the ID");
    check_restored(&core, &copy);
    core.change(json!({ "op": "set", "id": "shop", "fields": { "name": "Newest" } }));
    core.restore(&copy);
    assert_eq!(core.row("shop")["fields"]["name"], "Newest");
}

#[test]
fn a_window_from_another_core_adds_only_what_is_missing() {
    let (_other, copy) = with_old_backup("other-core");
    let core = Core::new("this-core");
    core.change(json!({ "op": "add", "id": "shop", "kind": "project", "fields": { "name": "Mine" } }));
    core.change(json!({ "op": "add", "id": "mine", "kind": "chat", "parent": "shop", "identity": "s1" }));
    let id = core.read()["list"].clone();
    for _ in 0..2 {
        assert_eq!(core.restore(&copy)["ids"], json!({ "pay": "mine" }));
        assert_eq!(core.read()["list"], id);
        assert_eq!(core.row("shop")["fields"]["name"], "Mine");
        assert_eq!(core.part("mine", "draft")["value"], "Text", "the same chat has another ID here");
        assert_eq!(core.read()["rows"].as_array().unwrap().len(), 3);
    }
}

#[test]
fn seven_backups_stay_and_an_empty_list_makes_none() {
    let core = Core::new("backups");
    core.import(&json!({ "id": "empty", "rows": [], "parts": [] }));
    assert_eq!(core.backups().len(), 0);
    core.add("shop", None);
    let first = core.backups();
    for number in 0..9 {
        core.import(&old_window(&format!("app/{number}"), &format!("s{number}"), "Text"));
    }
    let backups = core.backups();
    assert_eq!(backups.len(), 7);
    assert!(backups[0] > first[0], "the newest stay");

    for id in core.order(None) {
        core.change(json!({ "op": "remove", "id": id }));
    }
    core.import(&json!({ "id": "empty", "rows": [], "parts": [] }));
    assert_eq!(core.backups(), backups);
}

#[tokio::test]
async fn the_windows_hear_of_each_change() {
    let folder = Folder::new("list-requests");
    let journal = Arc::new(Journal::create(&folder.0.join("journal")).unwrap());
    let router =
        server::list::router(Arc::new(List::new(folder.0.join("list.sqlite"))), journal.clone(), empty_history());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, service(router)).await });
    let read = async |query: &str| -> Value {
        serde_json::from_str(&ask(address, "GET", &format!("/list{query}"), "").await).unwrap()
    };

    let empty = read("").await;
    let change = json!({ "op": "add", "id": "pay", "kind": "chat", "fields": { "name": "Secret" } });
    let operation = json!({ "id": "1", "name": "new chat", "changes": [change] }).to_string();
    for _ in 0..2 {
        let answer: Value = serde_json::from_str(&ask(address, "POST", "/list/changes", &operation).await).unwrap();
        assert_eq!((&answer["list"], &answer["results"]), (&empty["list"], &json!([{ "id": "pay" }])));
    }
    assert_eq!(read(&format!("?after={}", empty["rev"])).await["rows"][0]["id"], "pay");

    let import = old_window("C:/apps/one 1", "s1", "Hello").to_string();
    ask(address, "POST", "/list/imports", &import).await;
    let take_back = "/list/imports/C:/apps/one%201";
    assert!(exchange(address, "DELETE", take_back, "", "").await.starts_with("HTTP/1.1 200"));
    assert!(exchange(address, "DELETE", take_back, "", "").await.starts_with("HTTP/1.1 409"));
    ask(address, "POST", "/list/restore", &read("").await.to_string()).await;

    let notes = records(&journal);
    let numbers: Vec<_> = notes.iter().map(|note| note["message"]["params"].clone()).collect();
    let first = empty["rev"].as_i64().unwrap() + 1;
    let expected: Vec<_> = (first..first + 4).map(|rev| json!({ "rev": rev })).collect();
    assert_eq!(numbers, expected, "one note for each change, with only its number");
    assert!(notes.iter().all(|note| note["message"]["method"] == "_circus/list_changed"));
}
