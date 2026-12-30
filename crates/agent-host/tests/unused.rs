//! Pieces of a deleted chat leave the unused parts of the file.

mod common;

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    slice,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

use agent_host::history::{About, Conversation, Item, Store};
use rusqlite::{Connection, params, types::Value as Cell};
use serde_json::{Value, json};

use common::hosts::Folder;

const DELETED: &str = "secretword";
const FREED: &str = "freedword";
const FORMER: &str = "formerword";

fn chat(session: &str) -> Conversation<'_> {
    Conversation { agent: "fake", session }
}

fn item(id: &str, text: &str) -> Item {
    let content = json!([{ "type": "text", "text": text }]);
    let update = json!({ "sessionUpdate": "agent_message", "messageId": id, "content": content });
    Item::new(format!("messageId/{id}"), &update, None)
}

/// Different sizes, so that rows fit on a page, fill it and need further ones.
fn text(word: &str, number: usize) -> String {
    let words = if number.is_multiple_of(40) { 3000 } else { 1 + number * 7 % 60 };
    format!("{word} ").repeat(words)
}

/// A file that an older host wrote: without `secure_delete`, many chats at the same time.
fn old_history(path: &Path) -> Store {
    drop(Store::open(path).unwrap());
    let mut database = Connection::open(path).unwrap();
    database.pragma_update(None, "synchronous", "OFF").unwrap();
    let change = database.transaction().unwrap();
    change.execute_batch("CREATE TABLE of_an_older_host (id INTEGER PRIMARY KEY, text TEXT)").unwrap();
    for number in 0..6000_usize {
        let session = format!("chat {}", number * 7919 % 20);
        let word = if session == "chat 3" { DELETED } else { "otherword" };
        let key = format!("messageId/{}", number * 6007 % 6000);
        let position = i64::try_from(number).unwrap();
        let update = |word| json!({ "content": text(word, number) }).to_string();
        let mut put = change.prepare_cached("INSERT OR REPLACE INTO items VALUES ('fake', ?, ?, ?, ?)").unwrap();
        if number % 5 == 0 {
            put.execute(params![session, key, position, update(FORMER)]).unwrap();
        }
        put.execute(params![session, key, position, update(word)]).unwrap();
        let entry = json!({ "text": text(word, number) }).to_string();
        change.execute("INSERT INTO entries VALUES ('fake', ?, ?, ?)", params![session, key, entry]).unwrap();
        // The deletion makes an index, which takes a part of the free pages.
        for _ in 0..3 {
            change.execute("INSERT INTO of_an_older_host (text) VALUES (?)", [text(FREED, number)]).unwrap();
        }
    }
    change.commit().unwrap();
    database.execute_batch("DROP TABLE of_an_older_host").unwrap();
    drop(database);
    Store::open(path).unwrap()
}

fn delete(store: &Store, session: &str) {
    store.close(chat(session), &About::default()).unwrap();
    store.delete(chat(session), &[], None).unwrap();
}

/// How often the word is in the file and in its log.
fn count(path: &Path, word: &str) -> usize {
    let in_file = |path: PathBuf| {
        let bytes = fs::read(path).unwrap_or_default();
        bytes.windows(word.len()).filter(|bytes| *bytes == word.as_bytes()).count()
    };
    in_file(path.to_owned()) + in_file(path.with_extension("sqlite-wal"))
}

/// All rows of all tables, in the order in which SQLite reads them.
fn rows(path: &Path) -> BTreeMap<String, Vec<String>> {
    let database = Connection::open(path).unwrap();
    let mut names = database.prepare("SELECT name FROM sqlite_schema WHERE type = 'table'").unwrap();
    let names: Vec<String> = names.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
    names
        .into_iter()
        .filter(|name| name != "unused_to_clear")
        .map(|name| {
            let mut query = database.prepare(&format!("SELECT * FROM {name} NOT INDEXED")).unwrap();
            let width = query.column_count();
            let cells = |row: &rusqlite::Row| (0..width).map(|at| row.get(at)).collect::<Result<Vec<Cell>, _>>();
            let rows = query.query_map([], cells).unwrap().map(|row| format!("{:?}", row.unwrap())).collect();
            (name, rows)
        })
        .collect()
}

fn check(path: &Path) -> String {
    let database = Connection::open(path).unwrap();
    database.query_row("PRAGMA integrity_check", [], |row| row.get(0)).unwrap()
}

#[test]
fn no_piece_of_a_deleted_chat_stays() {
    let folder = Folder::new("unused-pieces");
    let path = folder.0.join("history.sqlite");
    let store = old_history(&path);
    delete(&store, "chat 3");
    for word in [DELETED, FREED, FORMER] {
        assert!(
            count(&path, word) > 0,
            "without the work, SQLite leaves nothing of {word}, so this test shows nothing"
        );
    }
    assert!(store.is_clearing().unwrap());
    let before = rows(&path);

    store.clear_unused().unwrap();

    for word in [DELETED, FREED, FORMER] {
        assert_eq!(count(&path, word), 0, "{word}");
    }
    assert!(!store.is_clearing().unwrap());
    assert!(rows(&path) == before, "a row changed");
    assert_eq!(check(&path), "ok");
}

#[test]
fn the_chats_go_on_meanwhile() {
    let folder = Folder::new("unused-writes");
    let path = folder.0.join("history.sqlite");
    let store = old_history(&path);
    let is_over = AtomicBool::new(false);
    let write = |session: &'static str| {
        let (store, is_over) = (&store, &is_over);
        move || {
            let mut stored = Vec::new();
            while !is_over.load(Ordering::Relaxed) {
                let id = format!("{session} {}", stored.len() * 7919 % 10007);
                let item = item(&id, &text("streamedword", stored.len()));
                store.save(chat(session), slice::from_ref(&item)).unwrap();
                stored.push(item);
                thread::sleep(Duration::from_millis(1));
            }
            stored
        }
    };
    let stored = thread::scope(|scope| {
        let writers = ["chat 1", "chat 4", "new"].map(|session| (session, scope.spawn(write(session))));
        for session in ["chat 3", "chat 5"] {
            delete(&store, session);
        }
        let result = store.clear_unused();
        is_over.store(true, Ordering::Relaxed);
        let stored = writers.map(|(session, writer)| (session, writer.join().unwrap()));
        result.unwrap();
        stored
    });

    assert_eq!(count(&path, DELETED), 0);
    for (session, items) in stored {
        assert!(items.len() > 20, "{session} wrote only {} items", items.len());
        for item in items {
            let found = store.find(chat(session), &item.key).unwrap().unwrap();
            assert_eq!(found.update, item.update);
        }
    }
    assert_eq!(check(&path), "ok");
}

#[test]
fn the_next_host_goes_on() {
    let folder = Folder::new("unused-next");
    let path = folder.0.join("history.sqlite");
    delete(&old_history(&path), "chat 3");
    let store = Store::open(&path).unwrap();
    assert!(store.is_clearing().unwrap());
    store.clear_unused().unwrap();
    assert_eq!(count(&path, DELETED), 0);
    drop(store);

    // A host from before this work deleted a chat.
    Connection::open(&path).unwrap().execute_batch("DROP TABLE unused_to_clear").unwrap();
    assert!(Store::open(&path).unwrap().is_clearing().unwrap());
}

#[test]
fn a_reader_of_the_log_delays_the_end() {
    let folder = Folder::new("unused-reader");
    let path = folder.0.join("history.sqlite");
    let store = Store::open(&path).unwrap();
    let nothing: Value = json!(null);
    store.keep_waiting(chat("gone"), Some(&nothing), "x").unwrap();
    let reader = Connection::open(&path).unwrap();
    reader.execute_batch("BEGIN; SELECT * FROM items").unwrap();
    delete(&store, "gone");
    assert!(store.clear_unused().is_err());
    assert!(store.is_clearing().unwrap(), "the user still sees that the text is there");
    drop(reader);
    store.clear_unused().unwrap();
    assert!(!store.is_clearing().unwrap());
}
