//! An index of the searched texts, so that a search does not read the whole file. It has each three letters that follow
//! each other, so it also finds a part of a word. It only tells where the words can be: the search reads these texts and
//! everything that is not in the index yet. So the hits are the same with and without it.

use std::{
    collections::BTreeSet,
    sync::{Arc, Weak},
    thread,
    time::{Duration, Instant},
};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{
    search::searched_text,
    store::{Conversation, Store, item_of},
};

/// Each message and each call has a row in `searchable`. The triggers keep the rows right, so a host that does not know the
/// index does it too: a text that changes gets a new row, which waits for the next step of [`Store::index_waiting`].
/// The number of a row that goes is in `forgotten_words` until the index removes its words. That takes too long for the
/// change of a chat, and the search does not find a row that is not there. No number comes twice.
/// A change of [`searched_text`] or [`fold`] must give the tables new names, or the search misses old texts.
const TABLES: &str = "
    CREATE TABLE searchable (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        agent TEXT NOT NULL,
        session TEXT NOT NULL,
        key TEXT NOT NULL,
        is_indexed INTEGER NOT NULL DEFAULT 0,
        UNIQUE (agent, session, key)
    ) STRICT;
    CREATE INDEX waiting_for_index ON searchable (id) WHERE NOT is_indexed;
    CREATE VIRTUAL TABLE search_words USING fts5(
        text, content = '', contentless_delete = 1, detail = none, tokenize = 'trigram case_sensitive 1'
    );
    CREATE TABLE forgotten_words (id INTEGER PRIMARY KEY) STRICT;
    CREATE TABLE searched_terminals (
        agent TEXT NOT NULL,
        session TEXT NOT NULL,
        terminal TEXT NOT NULL,
        key TEXT NOT NULL,
        PRIMARY KEY (agent, session, terminal, key)
    ) STRICT;

    CREATE TRIGGER searchable_leaves AFTER DELETE ON searchable WHEN OLD.is_indexed BEGIN
        INSERT INTO forgotten_words VALUES (OLD.id);
    END;

    CREATE TRIGGER searchable_comes AFTER INSERT ON items
    WHEN NEW.key GLOB 'messageId/*' OR NEW.key GLOB 'toolCallId/*' BEGIN
        INSERT INTO searchable (agent, session, key) VALUES (NEW.agent, NEW.session, NEW.key);
    END;
    CREATE TRIGGER searchable_changes AFTER UPDATE OF item ON items
    WHEN OLD.item != NEW.item AND (NEW.key GLOB 'messageId/*' OR NEW.key GLOB 'toolCallId/*') BEGIN
        DELETE FROM searchable WHERE agent = NEW.agent AND session = NEW.session AND key = NEW.key AND is_indexed;
        INSERT INTO searchable (agent, session, key) VALUES (NEW.agent, NEW.session, NEW.key) ON CONFLICT DO NOTHING;
    END;
    CREATE TRIGGER searchable_goes AFTER DELETE ON items BEGIN
        DELETE FROM searchable WHERE agent = OLD.agent AND session = OLD.session AND key = OLD.key;
    END;

    CREATE TRIGGER terminal_comes AFTER INSERT ON items WHEN NEW.key GLOB 'terminalId/*' BEGIN
        DELETE FROM searchable WHERE is_indexed AND (agent, session, key) IN (
            SELECT agent, session, key FROM searched_terminals
            WHERE agent = NEW.agent AND session = NEW.session AND terminal = NEW.key
        );
        INSERT INTO searchable (agent, session, key)
        SELECT agent, session, key FROM searched_terminals JOIN items USING (agent, session, key)
        WHERE agent = NEW.agent AND session = NEW.session AND terminal = NEW.key
        ON CONFLICT DO NOTHING;
    END;
    CREATE TRIGGER terminal_changes AFTER UPDATE OF item ON items WHEN NEW.key GLOB 'terminalId/*' BEGIN
        DELETE FROM searchable WHERE is_indexed AND (agent, session, key) IN (
            SELECT agent, session, key FROM searched_terminals
            WHERE agent = NEW.agent AND session = NEW.session AND terminal = NEW.key
        );
        INSERT INTO searchable (agent, session, key)
        SELECT agent, session, key FROM searched_terminals JOIN items USING (agent, session, key)
        WHERE agent = NEW.agent AND session = NEW.session AND terminal = NEW.key
        ON CONFLICT DO NOTHING;
    END;

    INSERT INTO searchable (agent, session, key)
    SELECT agent, session, key FROM items WHERE key GLOB 'messageId/*' OR key GLOB 'toolCallId/*';
";
/// The trigram index knows nothing about a shorter word.
const LETTERS: usize = 3;
/// More letters of a very long word do not make the candidates fewer.
const MOST_PARTS: usize = 64;
/// With a larger share of the texts, it is faster to read everything in its order. In a short history nothing is slow.
const SHARE_OF_CANDIDATES: i64 = 8;
const FEW_CANDIDATES: i64 = 1000;
/// From this length on, the repeated parts of a text cost more than the look for them.
const LONG_TEXT: usize = 50_000;
/// So many of the last parts of a long text are known.
const KNOWN_PARTS: usize = 1 << 16;
/// The chats write between two of these changes.
const LONGEST_CHANGE: Duration = Duration::from_millis(10);
const PAUSE: Duration = Duration::from_millis(5);
/// What waits is searched too, so there is no hurry.
const LOOK_AGAIN: Duration = Duration::from_secs(30);
/// How many pages of the index one step writes again.
const PAGES_OF_A_STEP: i64 = 64;

/// A message or a call that can have the words.
pub(super) struct Candidate {
    pub agent: String,
    pub session: String,
    pub key: String,
}

impl Store {
    /// Keeps the index complete until the store ends. The caller does not wait.
    pub fn index_soon(self: &Arc<Self>) {
        let store = Arc::downgrade(self);
        thread::spawn(move || {
            while let Some(store) = Weak::upgrade(&store) {
                if let Err(error) = store.index_waiting() {
                    eprintln!("The index of the history is not complete, so a search is slower: {error:#}");
                }
                drop(store);
                thread::sleep(LOOK_AGAIN);
            }
        });
    }

    /// Takes everything into the index that waits for it and does not change any more. If the process ends first, the next
    /// host goes on.
    pub fn index_waiting(&self) -> Result<()> {
        self.remove_forgotten()?;
        let mut last = 0;
        while let Some(id) = self.index_some(last)? {
            last = id;
            thread::sleep(PAUSE);
        }
        Ok(())
    }

    /// Works for some milliseconds. Returns the last row that it looked at, or nothing at the end.
    fn index_some(&self, after: i64) -> Result<Option<i64>> {
        // The other work moves pages while this one looks for old pieces in them.
        let _not_now = self.clearing.lock().expect("no code panics while it clears the file");
        let mut database = self.database();
        let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let start = Instant::now();
        let mut last = None;
        while start.elapsed() < LONGEST_CHANGE {
            let next: Option<(i64, String, String, String)> = change
                .prepare_cached(
                    "SELECT id, agent, session, key FROM searchable WHERE NOT is_indexed AND id > ? ORDER BY id LIMIT 1",
                )?
                .query_row([last.unwrap_or(after)], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
                .optional()?;
            let Some((id, agent, session, key)) = next else { break };
            last = Some(id);
            let of = Conversation { agent: &agent, session: &session };
            let Some(item) = item_of(&change, of, &key)? else { continue };
            if item.is_call() && !item.has_ended() {
                continue;
            }
            for terminal in item.terminals() {
                change
                    .prepare_cached("INSERT INTO searched_terminals VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING")?
                    .execute(params![agent, session, terminal, key])?;
            }
            let text = searched_text(&change, of, &item)?.unwrap_or_default();
            change
                .prepare_cached("INSERT INTO search_words (rowid, text) VALUES (?, ?)")?
                .execute(params![id, without_repeats(fold(&text))])?;
            change.prepare_cached("UPDATE searchable SET is_indexed = 1 WHERE id = ?")?.execute([id])?;
        }
        change.commit()?;
        Ok(last)
    }

    /// Marks the words of the rows that are gone as deleted.
    fn remove_forgotten(&self) -> Result<()> {
        loop {
            {
                let mut database = self.database();
                let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let start = Instant::now();
                while start.elapsed() < LONGEST_CHANGE {
                    let next: Option<i64> = change
                        .prepare_cached("SELECT id FROM forgotten_words LIMIT 1")?
                        .query_row([], |row| row.get(0))
                        .optional()?;
                    let Some(id) = next else {
                        return Ok(change.commit()?);
                    };
                    change.prepare_cached("DELETE FROM search_words WHERE rowid = ?")?.execute([id])?;
                    change.prepare_cached("DELETE FROM forgotten_words WHERE id = ?")?.execute([id])?;
                }
                change.commit()?;
            }
            thread::sleep(PAUSE);
        }
    }

    /// The index only marks what leaves it. This writes the rest of it again, without the marked parts.
    pub(super) fn forget_words(&self) -> Result<()> {
        self.remove_forgotten()?;
        // The first step joins all parts of the index, and the next ones go on with it.
        let mut pages = -PAGES_OF_A_STEP;
        loop {
            {
                let database = self.database();
                let before = database.total_changes();
                database
                    .prepare_cached("INSERT INTO search_words (search_words, rank) VALUES ('merge', ?)")?
                    .execute([pages])?;
                // The command itself is one change.
                if database.total_changes() - before < 2 {
                    return Ok(());
                }
            }
            pages = PAGES_OF_A_STEP;
            thread::sleep(PAUSE);
        }
    }
}

pub(super) fn prepare(database: &mut Connection) -> Result<()> {
    if !database.table_exists(None, "searchable")? {
        // All or nothing, because the triggers and the rows belong together.
        let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        change.execute_batch(TABLES)?;
        change.commit()?;
    }
    Ok(())
}

/// Everything that can have all the words. Nothing if the index does not help with them.
pub(super) fn candidates(database: &Connection, words: &[String], with_steps: bool) -> Result<Option<Vec<Candidate>>> {
    let Some(parts) = parts_of(words) else { return Ok(None) };
    let count: i64 = database.query_row("SELECT count(*) FROM searchable", [], |row| row.get(0))?;
    let most = FEW_CANDIDATES.max(count / SHARE_OF_CANDIDATES);
    // One query, so that no text goes from one part of it to the other meanwhile.
    let mut query = database.prepare_cached(
        "SELECT agent, session, key FROM (
            SELECT rowid AS id FROM search_words WHERE search_words MATCH ?1
            UNION ALL SELECT id FROM searchable WHERE NOT is_indexed
        ) CROSS JOIN searchable USING (id)
        WHERE ?2 OR key GLOB 'messageId/*'
        LIMIT ?3",
    )?;
    let rows = query.query_map(params![parts, with_steps, most + 1], |row| {
        Ok(Candidate { agent: row.get(0)?, session: row.get(1)?, key: row.get(2)? })
    })?;
    let candidates = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((candidates.len() <= usize::try_from(most)?).then_some(candidates))
}

/// The query for all three letters that follow each other in the words. Nothing if all words are too short.
fn parts_of(words: &[String]) -> Option<String> {
    let mut parts = BTreeSet::new();
    for word in words {
        let letters: Vec<_> = fold(word).chars().collect();
        parts.extend(letters.windows(LETTERS).map(|part| part.iter().collect::<String>()));
    }
    let parts: Vec<_> =
        parts.into_iter().take(MOST_PARTS).map(|part| format!(r#""{}""#, part.replace('"', r#""""#))).collect();
    (!parts.is_empty()).then(|| parts.join(" AND "))
}

/// The index only tells whether a text has three letters, not how often. The repeated parts of a long output cost up to
/// a second for nothing. This leaves most of them out. The rest can get some parts that the text does not have, and the
/// search looks at the text itself.
fn without_repeats(text: String) -> String {
    if text.len() < LONG_TEXT {
        return text;
    }
    let letters: Vec<_> = text.chars().collect();
    let mut known = vec![['\0'; LETTERS]; KNOWN_PARTS];
    let mut rest = String::new();
    let mut end = 0;
    for (start, part) in letters.windows(LETTERS).enumerate() {
        let number = part.iter().fold(0, |number: usize, letter| number.wrapping_mul(1031) + *letter as usize);
        let place = &mut known[number % KNOWN_PARTS];
        if place != part {
            place.copy_from_slice(part);
            rest.extend(&letters[start.max(end)..start + LETTERS]);
            end = start + LETTERS;
        }
    }
    rest
}

/// Gives all letters that a search takes for the same one the same form. The folding of SQLite is another one than the
/// one of the search. The number of the letters stays.
fn fold(text: &str) -> String {
    text.chars()
        .map(|letter| match letter {
            // SQLite reads no text behind it.
            '\0' => '\u{1}',
            // Their capital letters have several signs, and these are the same letters once more.
            '\u{1fd3}' => '\u{390}',
            '\u{1fe3}' => '\u{3b0}',
            '\u{fb05}' => '\u{fb06}',
            _ if letter.is_ascii() => letter.to_ascii_lowercase(),
            _ => {
                let capital = only(letter, letter.to_uppercase());
                only(capital, capital.to_lowercase())
            }
        })
        .collect()
}

/// The other case of the letter if it is one letter too.
fn only(letter: char, mut other: impl Iterator<Item = char>) -> char {
    match (other.next(), other.next()) {
        (Some(other), None) => other,
        _ => letter,
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf, sync::atomic::AtomicBool};

    use regex::RegexBuilder;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::{
        super::{
            item::{Item, key_of},
            search::{Found, Place, Search},
            store::About,
        },
        *,
    };

    const CHAT: Conversation = Conversation { agent: "pi", session: "chat" };

    fn store() -> (TempDir, Store) {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(&file_in(&folder)).unwrap();
        (folder, store)
    }

    fn file_in(folder: &TempDir) -> PathBuf {
        folder.path().join("history.sqlite")
    }

    fn item(update: &Value) -> Item {
        Item::new(key_of(update).unwrap(), update, None)
    }

    fn message(id: &str, text: &str) -> Item {
        let content = json!([{ "type": "text", "text": text }]);
        item(&json!({ "sessionUpdate": "agent_message", "messageId": id, "content": content }))
    }

    fn call(id: &str, status: &str, command: &str, content: &Value) -> Item {
        item(&json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": id,
            "title": "Bash",
            "status": status,
            "rawInput": { "command": command },
            "content": content,
        }))
    }

    fn terminal(output: &str) -> Item {
        let mut terminal = item(&json!({ "sessionUpdate": "terminal_update", "terminalId": "t" }));
        terminal.update["output"] = json!({ "data": base64_of(output) });
        terminal
    }

    fn base64_of(text: &str) -> String {
        use base64::{Engine, prelude::BASE64_STANDARD};
        BASE64_STANDARD.encode(text)
    }

    fn search(words: &[&str]) -> Search {
        let place = |session: &str| Place { agent: "pi".to_owned(), session: session.to_owned(), before: None };
        Search {
            words: words.iter().map(|word| (*word).to_owned()).collect(),
            messages: true,
            steps: true,
            sessions: vec![place("other"), place("chat")],
            limit: 100,
            since: None,
            until: None,
            failed: false,
            without_searches: false,
        }
    }

    /// Finds the same with and without the index.
    fn find(store: &Store, words: &[&str]) -> Vec<String> {
        let search = search(words);
        let found = store.search(&search, &AtomicBool::new(false)).unwrap();
        let without: Vec<Found> = store.search_in(&search, None, &AtomicBool::new(false)).unwrap();
        assert_eq!(found, without, "{words:?}");
        found.into_iter().flat_map(|chat| chat.hits).map(|hit| hit.id).collect()
    }

    /// How many texts the search reads for the words.
    fn looked_at(store: &Store, words: &[&str]) -> Option<usize> {
        candidates(&store.reader().unwrap(), &search(words).words, true).unwrap().map(|candidates| candidates.len())
    }

    /// Whether the index still has the three letters somewhere, also in a part that is marked as deleted.
    fn has_letters(store: &Store, letters: &str) -> bool {
        let query = "SELECT 1 FROM search_words_data WHERE instr(block, CAST(? AS BLOB)) > 0";
        store.database().prepare(query).unwrap().exists([letters]).unwrap()
    }

    #[test]
    fn a_search_finds_the_same_with_the_index() {
        let (_folder, store) = store();
        let shows_terminal = json!([{ "type": "terminal", "terminalId": "t" }]);
        let items = [
            message("m1", "Switch to **Year**ly, the ПЛАН of Straße 5\0 and then some"),
            message("m2", "the plan costs 5 €: \"C:\\shop\\plan.md\""),
            call("c1", "completed", "cat /home/ada/shop/план.md", &json!([])),
            call("c2", "completed", "psql --port 5432", &shows_terminal),
            terminal("the server\nlistens on 5432"),
        ];
        store.save(CHAT, &items).unwrap();
        for number in 0..50 {
            store.save(Conversation { session: "other", ..CHAT }, &[message(&number.to_string(), "the lamp")]).unwrap();
        }
        store.index_waiting().unwrap();

        for (words, ids) in [
            (&["yearly"][..], &["m1"][..]),
            (&["EARL"], &["m1"]),
            (&["план"], &["c1", "m1"]),
            (&["strasse"], &[]),
            (&["STRAẞE"], &["m1"]),
            (&["then some"], &["m1"]),
            (&[r"shop\plan"], &["m2"]),
            (&["\"c:"], &["m2"]),
            (&["ada/shop"], &["c1"]),
            (&["port 5432"], &["c2"]),
            (&["psql", "listens"], &["c2"]),
            (&["plan", "5"], &["m2"]),
            (&["zxqvbn"], &[]),
        ] {
            assert_eq!(find(&store, words), ids, "{words:?}");
            assert!(looked_at(&store, words).unwrap() <= 2, "the index does not help to find {words:?}");
        }
        assert_eq!(find(&store, &["the"]).len(), 53);
        assert_eq!(find(&store, &["5"]).len(), 3);
        assert_eq!(looked_at(&store, &["5"]), None);
    }

    #[test]
    fn what_changes_is_found_at_once() {
        let (folder, store) = store();
        let shows_terminal = json!([{ "type": "terminal", "terminalId": "t" }]);
        store.save(CHAT, &[message("m", "a lamp"), call("c", "completed", "serve", &shows_terminal)]).unwrap();
        store.save(CHAT, &[terminal("starts"), call("open", "in_progress", "long work", &json!([]))]).unwrap();
        store.index_waiting().unwrap();
        assert_eq!(looked_at(&store, &["nothing"]), Some(1), "a call that did not end can still change");

        // As a host does it that does not know the index.
        let other = Connection::open(file_in(&folder)).unwrap();
        other.execute("UPDATE items SET item = replace(item, 'lamp', 'chair')", []).unwrap();
        store.save(CHAT, &[terminal("starts and fails"), call("open", "completed", "long work", &json!([]))]).unwrap();
        for _ in 0..2 {
            assert_eq!(find(&store, &["chair"]), ["m"]);
            assert_eq!(find(&store, &["lamp"]), Vec::<String>::new());
            assert_eq!(find(&store, &["fails"]), ["c"]);
            assert_eq!(find(&store, &["long"]), ["open"]);
            store.index_waiting().unwrap();
        }
        assert_eq!(looked_at(&store, &["nothing"]), Some(0));

        other.execute("DELETE FROM items WHERE key = 'messageId/m'", []).unwrap();
        assert_eq!(looked_at(&store, &["chair"]), Some(0));
    }

    #[test]
    fn the_index_of_an_old_history_goes_on_after_a_restart() {
        let (folder, store) = store();
        let items: Vec<_> = (0..400).map(|number| message(&number.to_string(), &"some words ".repeat(300))).collect();
        store.save(CHAT, &items).unwrap();
        store.save(CHAT, &[message("last", "a lamp")]).unwrap();
        let remove = "SELECT group_concat(format('DROP %s IF EXISTS %s;', type, name), ' ') FROM sqlite_schema
            WHERE name LIKE 'searchable%' AND type = 'trigger' OR name LIKE 'terminal_%'
                OR name IN ('searchable', 'searched_terminals', 'forgotten_words', 'search_words')";
        let remove: String = store.database().query_row(remove, [], |row| row.get(0)).unwrap();
        store.database().execute_batch(&remove).unwrap();
        drop(store);

        let store = Store::open(&file_in(&folder)).unwrap();
        assert_eq!(looked_at(&store, &["lamp"]), Some(401));
        assert!(store.index_some(0).unwrap().is_some());
        let left = looked_at(&store, &["lamp"]).unwrap();
        assert!(1 < left && left < 401, "one step takes {left}, so this test shows nothing");
        assert_eq!(find(&store, &["lamp"]), ["last"]);
        drop(store);

        let store = Store::open(&file_in(&folder)).unwrap();
        assert_eq!(looked_at(&store, &["lamp"]), Some(left));
        store.index_waiting().unwrap();
        assert_eq!(looked_at(&store, &["lamp"]), Some(1));
        assert_eq!(find(&store, &["lamp"]), ["last"]);
    }

    #[test]
    fn deleted_words_leave_the_index() {
        let (folder, store) = store();
        let gone = Conversation { session: "other", ..CHAT };
        store.save(gone, &[message("gone", "zxqvbn")]).unwrap();
        store.save(CHAT, &[message("stays", "a lamp")]).unwrap();
        store.index_waiting().unwrap();
        assert_eq!(find(&store, &["zxqvbn"]), ["gone"]);
        store.close(gone, &About::default()).unwrap();
        store.delete(gone, &[], None).unwrap();
        assert!(has_letters(&store, "xqv"), "SQLite removes them itself, so this test shows nothing");

        store.clear_unused().unwrap();

        assert!(!has_letters(&store, "xqv"));
        let bytes = fs::read(file_in(&folder)).unwrap();
        assert!(!bytes.windows(3).any(|letters| letters == b"xqv"));
        assert!(has_letters(&store, "lam"));
        assert_eq!(find(&store, &["lamp"]), ["stays"]);
    }

    #[test]
    fn closed_chat_without_its_pictures_is_found() {
        let (_folder, store) = store();
        let picture = json!([
            { "type": "content", "content": { "type": "text", "text": "a lamp" } },
            { "type": "content", "content": { "type": "image", "mimeType": "image/png", "data": "AAAA" } },
        ]);
        store.save(CHAT, &[call("c", "completed", "look", &picture)]).unwrap();
        store.index_waiting().unwrap();
        store.close(CHAT, &About::default()).unwrap();
        store.empty_pictures().unwrap();
        for _ in 0..2 {
            assert_eq!(find(&store, &["lamp"]), ["c"]);
            store.index_waiting().unwrap();
        }
        assert_eq!(looked_at(&store, &["nothing"]), Some(0));
    }

    #[test]
    fn letters_that_are_the_same_for_a_search_have_one_form() {
        let has_case = |letter: &char| !letter.to_lowercase().eq([*letter]) || !letter.to_uppercase().eq([*letter]);
        let letters: String = (char::MIN..=char::MAX).filter(has_case).collect();
        assert!(letters.contains('ẞ') && letters.contains('\u{212a}'));
        for letter in letters.chars() {
            let same = RegexBuilder::new(&letter.to_string()).case_insensitive(true).build().unwrap();
            for other in same.find_iter(&letters) {
                assert_eq!(fold(other.as_str()), fold(&letter.to_string()), "{letter} and {}", other.as_str());
            }
        }
    }

    #[test]
    fn long_text_keeps_each_part_and_loses_the_repeats() {
        let lines: String = (0..20_000).map(|line| format!("line {line} of the план\n")).collect();
        let rest = without_repeats(lines.clone());
        assert!(rest.len() * 3 < lines.len(), "{} of {}", rest.len(), lines.len());
        let parts = |text: &str| {
            let letters: Vec<_> = text.chars().collect();
            letters.windows(LETTERS).map(<[char]>::to_vec).collect::<BTreeSet<_>>()
        };
        assert!(parts(&rest).is_superset(&parts(&lines)));
    }

    /// With many hits in the steps, a search of the messages still finds its few ones.
    #[test]
    fn limit_of_the_candidates_counts_only_what_is_searched() {
        let (_folder, store) = store();
        let calls: Vec<_> = (0..=FEW_CANDIDATES)
            .map(|number| call(&number.to_string(), "completed", "lamp", &json!([])))
            .chain([message("m", "a lamp")])
            .collect();
        store.save(CHAT, &calls).unwrap();
        store.index_waiting().unwrap();
        assert_eq!(looked_at(&store, &["lamp"]), None);
        let messages = Search { steps: false, ..search(&["lamp"]) };
        let found = store.search(&messages, &AtomicBool::new(false)).unwrap();
        assert_eq!(found, store.search_in(&messages, None, &AtomicBool::new(false)).unwrap());
        assert_eq!(found[0].count, 1);
        let found = candidates(&store.reader().unwrap(), &messages.words, false).unwrap().unwrap();
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn query_has_the_parts_of_all_words_that_are_long_enough() {
        let parts = |words: &[&str]| parts_of(&words.iter().map(|word| (*word).to_owned()).collect::<Vec<_>>());
        assert_eq!(parts(&["План", "of", "a\"b"]).unwrap(), r#""a""b" AND "лан" AND "пла""#);
        assert_eq!(parts(&["of", "ы"]), None);
    }
}
