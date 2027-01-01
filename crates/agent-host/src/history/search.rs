//! Finds words in the stored conversations. It reads the texts themselves, so it also finds a part of a word. The index
//! tells which texts can have the words, if they are not in too many of them.

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    thread,
};

use anyhow::{Result, ensure};
use jiff::Timestamp;
use pulldown_cmark::{Event, Options, Parser, TagEnd};
use regex::{Regex, RegexBuilder};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    Conversation, Store,
    forks::{self, Part, Spot},
    index::{self, Candidate},
    item::{Item, Role},
    store::{core_messages, read},
};
use crate::convert::meta::TIME;

/// With more, they wait for each other: all threads share one heap, and a common word needs much memory.
const MAX_READERS: usize = 4;
/// So many items take about a tenth of a second. Smaller pieces only cost more queries.
const PIECE_ITEMS: i64 = 1000;
/// These stand in different places of the file, so each one takes longer.
const PIECE_CANDIDATES: usize = 50;
/// A quote fills two lines of a list, and its first word stands near its start.
const QUOTE_CHARS: usize = 160;
const LEAD_CHARS: usize = 34;

/// What to find in which conversations.
#[derive(Clone, Debug, Deserialize)]
pub struct Search {
    /// Each of them has to be in the text, in any order. Capital letters do not matter.
    pub words: Vec<String>,
    /// What the user, the agent and Core wrote.
    pub messages: bool,
    /// The thoughts and the calls of the agent.
    pub steps: bool,
    pub sessions: Vec<Place>,
    /// How many hits of each conversation come back. The numbers count all of them.
    pub limit: usize,
    /// Only what began at this time or later. An item without a time does not count then.
    #[serde(default)]
    pub since: Option<Timestamp>,
    /// Only what began before this time.
    #[serde(default)]
    pub until: Option<Timestamp>,
    /// Only the calls that failed.
    #[serde(default)]
    pub failed: bool,
    /// Leaves out the calls that search the history. An agent would find its own search first, and then the former ones.
    #[serde(skip)]
    pub without_searches: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Place {
    pub agent: String,
    pub session: String,
    /// Only the items before the one with this key.
    pub before: Option<String>,
}

/// What one conversation has.
#[derive(Debug, PartialEq, Serialize)]
pub struct Found {
    pub agent: String,
    pub session: String,
    /// The messages and steps with the words.
    pub count: usize,
    /// How often one of the words is in them.
    pub places: usize,
    /// The newest one is the first.
    pub hits: Vec<Hit>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Hit {
    /// The ID that the agent gave to the message or the call.
    pub id: String,
    pub from: Writer,
    /// The text around the first word, in one line and without the signs of Markdown.
    pub quote: String,
    /// Nothing if the agent did not tell it.
    pub time: Value,
    /// Only a call has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub failed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Writer {
    User,
    Agent,
    Step,
    /// Core or an extension wrote it in the name of the user.
    Circus,
    /// The summary that took the place of the older part of the conversation for the agent.
    Compaction,
}

/// The commands that an agent searches the history with.
const HISTORY_COMMAND: &str = "circus history ";

const ONLY_MESSAGES: &str = "AND key GLOB 'messageId/*'";
/// The messages are a fiftieth of the file and stand between the long results of the calls. This copy has them
/// together. A host that does not know it keeps it up to date too.
pub(super) const MESSAGES_INDEX: &str = "
    CREATE INDEX IF NOT EXISTS messages ON items (agent, session, position, key, item) WHERE key GLOB 'messageId/*'
";

struct Words {
    each: Vec<Regex>,
    any: Regex,
    /// The same words as they stand in JSON.
    each_in_json: Vec<Regex>,
}

impl Words {
    /// Without words, everything that the rest of the search wants has them.
    fn new(words: &[String], can_be_none: bool) -> Result<Self> {
        ensure!(can_be_none || words.iter().any(|word| !word.is_empty()), "a search needs a word");
        let words: Vec<_> = words.iter().filter(|word| !word.is_empty()).collect();
        let pattern = |text: &str| RegexBuilder::new(text).case_insensitive(true).build();
        let in_json = |word: &str| {
            let json = Value::from(word).to_string();
            pattern(&regex::escape(&json[1..json.len() - 1]))
        };
        let escaped: Vec<_> = words.iter().map(|word| regex::escape(word)).collect();
        Ok(Self {
            each: escaped.iter().map(|word| pattern(word)).collect::<Result<_, _>>()?,
            any: pattern(&escaped.join("|"))?,
            each_in_json: words.iter().map(|word| in_json(word)).collect::<Result<_, _>>()?,
        })
    }

    fn are_in(&self, text: &str) -> bool {
        self.each.iter().all(|word| word.is_match(text))
    }

    fn can_be_in(&self, json: &str) -> bool {
        self.each_in_json.iter().all(|word| word.is_match(json))
    }

    fn quote(&self, text: &str) -> String {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let first = self.any.find(&text).map_or(0, |word| word.start());
        let lead = text[..first].char_indices().rev().nth(LEAD_CHARS - 1).map_or(0, |(at, _)| at);
        // The quote begins with a whole word if there is one.
        let start = if lead == 0 { 0 } else { text[lead..first].find(' ').map_or(lead, |space| lead + space + 1) };
        let quote: String = text[start..].chars().take(QUOTE_CHARS).collect();
        if start == 0 { quote } else { format!("…{quote}") }
    }
}

impl Search {
    /// Most items end here, before anything reads their JSON.
    fn can_be(&self, key: &str, json: &str, words: &Words) -> bool {
        if key.starts_with("messageId/") {
            return !self.failed;
        }
        key.starts_with("toolCallId/")
            && (!self.failed || json.contains(r#""failed""#))
            && !(self.without_searches && json.contains(HISTORY_COMMAND) && is_history_search(json))
            // The output of a terminal is in another item.
            && (words.can_be_in(json) || json.contains(r#""terminalId""#))
    }

    fn wants(&self, item: &Item, from: Writer) -> bool {
        let is_wanted = if from == Writer::Step { self.steps } else { self.messages };
        let is_in_time = (self.since.is_none() && self.until.is_none())
            || item.time().is_some_and(|time| {
                self.since.is_none_or(|since| time >= since) && self.until.is_none_or(|until| time < until)
            });
        is_wanted && is_in_time && (!self.failed || item.has_failed())
    }
}

fn is_history_search(json: &str) -> bool {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Call {
        #[serde(default)]
        raw_input: Value,
    }
    let mut texts = Vec::new();
    if let Ok(call) = serde_json::from_str::<Call>(json) {
        add_texts(&call.raw_input, &mut texts);
    }
    texts.iter().any(|text| text.contains(HISTORY_COMMAND))
}

/// Items of one conversation that stand together. One chat can have a third of the whole file, so it is no work for
/// only one reader.
struct Piece {
    /// The place of the conversation in the search.
    place: usize,
    /// The session that has the items. A fork also has items of its source.
    session: String,
    from: i64,
    /// The first position behind it.
    end: i64,
    /// Only these, the newest one first. Without them, all items.
    keys: Option<Vec<String>>,
}

impl Store {
    /// The conversations that have the words, in the order of the search. Ends early after a cancellation.
    pub fn search(&self, search: &Search, is_cancelled: &AtomicBool) -> Result<Vec<Found>> {
        self.search_in(search, index::candidates(&self.reader()?, &search.words, search.steps)?, is_cancelled)
    }

    /// Without candidates, it looks at everything.
    pub(super) fn search_in(
        &self,
        search: &Search,
        candidates: Option<Vec<Candidate>>,
        is_cancelled: &AtomicBool,
    ) -> Result<Vec<Found>> {
        let words = Words::new(&search.words, search.failed)?;
        self.database().execute_batch(MESSAGES_INDEX)?;
        let pieces = pieces_of(&self.reader()?, search, candidates)?;
        let readers = thread::available_parallelism().map_or(1, usize::from).min(MAX_READERS).min(pieces.len());
        let next = AtomicUsize::new(0);
        // Each reader has a connection of its own, so nobody waits with a message for the search.
        let read = || -> Result<Vec<(usize, Found)>> {
            let database = self.reader()?;
            let mut found = Vec::new();
            loop {
                let index = next.fetch_add(1, Relaxed);
                let Some(piece) = pieces.get(index) else {
                    return Ok(found);
                };
                let one = look_in(&database, piece, search, &words, is_cancelled)?;
                if one.count > 0 {
                    found.push((index, one));
                }
            }
        };
        let parts = thread::scope(|scope| {
            let readers: Vec<_> = (0..readers).map(|_| scope.spawn(read)).collect();
            let parts = readers.into_iter().map(|reader| reader.join().expect("no code panics while it searches"));
            parts.collect::<Result<Vec<_>>>()
        })?;
        let mut found: Vec<_> = parts.into_iter().flatten().collect();
        found.sort_by_key(|(index, _)| *index);

        // The pieces of a conversation follow each other, and the newest one is the first.
        let mut whole: Vec<(usize, Found)> = Vec::new();
        for (index, one) in found {
            let place = pieces[index].place;
            match whole.last_mut() {
                Some((last, found)) if *last == place => {
                    found.count += one.count;
                    found.places += one.places;
                    found.hits.extend(one.hits);
                    found.hits.truncate(search.limit);
                }
                _ => whole.push((place, one)),
            }
        }
        Ok(whole.into_iter().map(|(_, one)| one).collect())
    }
}

fn pieces_of(database: &Connection, search: &Search, candidates: Option<Vec<Candidate>>) -> Result<Vec<Piece>> {
    let by_session = candidates.map(|candidates| {
        let mut by_session: HashMap<_, Vec<_>> = HashMap::new();
        for Candidate { agent, session, key } in candidates {
            by_session.entry((agent, session)).or_default().push(key);
        }
        by_session
    });
    let mut place_of =
        database.prepare("SELECT position FROM items WHERE agent = ? AND session = ? AND key = ? AND position < ?")?;
    let mut borders = database.prepare(
        "SELECT position FROM (
            SELECT position, row_number() OVER (ORDER BY position DESC) AS number FROM items
            WHERE agent = ? AND session = ? AND position <= ? AND position < ?
        ) WHERE number % ? = 0 ORDER BY position DESC",
    )?;
    let mut pieces = Vec::new();
    for (place, Place { agent, session, before }) in search.sessions.iter().enumerate() {
        let of = Conversation { agent, session };
        let parts = forks::parts(database, of)?;
        let end = match before {
            None => Some(Spot::END),
            Some(key) => forks::spot_of(database, of, &parts, key)?,
        };
        let Some(end) = end else {
            continue;
        };
        // A source that is searched too shows what it shares, also what it shares with its own source.
        let is_searched = |session: &str| search.sessions.iter().any(|of| of.agent == *agent && of.session == session);
        for (index, Part { session, until }) in parts.iter().enumerate().skip(end.part) {
            if index > 0 && is_searched(session) {
                break;
            }
            let mut end = end.end_in(index).min(until.saturating_add(1));
            if let Some(by_session) = &by_session {
                // Several forks can read the same source.
                let mut keys = Vec::new();
                for key in by_session.get(&(agent.clone(), session.clone())).into_iter().flatten() {
                    let position =
                        place_of.query_row(params![agent, session, key, end], |row| row.get(0)).optional()?;
                    keys.extend(position.map(|position: i64| (Reverse(position), key.clone())));
                }
                keys.sort();
                let keys: Vec<_> = keys.into_iter().map(|(_, key)| key).collect();
                pieces.extend(keys.chunks(PIECE_CANDIDATES).map(|keys| Piece {
                    place,
                    session: session.clone(),
                    from: i64::MIN,
                    end,
                    keys: Some(keys.to_vec()),
                }));
                continue;
            }
            let froms = borders.query_map(params![agent, session, until, end, PIECE_ITEMS], |row| row.get(0))?;
            for from in froms.chain([Ok(i64::MIN)]) {
                let from = from?;
                pieces.push(Piece { place, session: session.clone(), from, end, keys: None });
                end = from;
            }
        }
    }
    Ok(pieces)
}

fn look_in(
    database: &Connection,
    piece: &Piece,
    search: &Search,
    words: &Words,
    is_cancelled: &AtomicBool,
) -> Result<Found> {
    let Place { agent, session, .. } = &search.sessions[piece.place];
    let mut found = Found { agent: agent.clone(), session: session.clone(), count: 0, places: 0, hits: Vec::new() };
    let part = Conversation { agent, session: &piece.session };
    let from_core = core_messages(database, part)?;
    let mut look_at = |key: &str, json: &str| -> Result<()> {
        if !search.can_be(key, json, words) {
            return Ok(());
        }
        let item = read(key.to_owned(), json)?;
        let from = writer_of(&item, &from_core);
        if !search.wants(&item, from) {
            return Ok(());
        }
        let Some(text) = searched_text(database, part, &item)?.filter(|text| words.are_in(text)) else {
            return Ok(());
        };
        found.count += 1;
        found.places += words.any.find_iter(&text).count();
        if found.hits.len() < search.limit {
            let time = item.update["_meta"][TIME].clone();
            found.hits.push(Hit {
                id: item.id().to_owned(),
                from,
                quote: words.quote(&text),
                time,
                title: item.title().map(str::to_owned),
                failed: item.has_failed(),
            });
        }
        Ok(())
    };

    if let Some(keys) = &piece.keys {
        let mut query =
            database.prepare_cached("SELECT item FROM items WHERE agent = ? AND session = ? AND key = ?")?;
        for key in keys {
            if is_cancelled.load(Relaxed) {
                break;
            }
            let mut rows = query.query(params![agent, piece.session, key])?;
            if let Some(row) = rows.next()? {
                look_at(key, row.get_ref(0)?.as_str()?)?;
            }
        }
        return Ok(found);
    }
    // SQLite takes the index only for a query with the same condition.
    let only = if search.steps { "" } else { ONLY_MESSAGES };
    let mut query = database.prepare_cached(&format!(
        "SELECT key, item FROM items
        WHERE agent = ?1 AND session = ?2 AND position >= ?3 AND position < ?4 {only}
        ORDER BY position DESC"
    ))?;
    let mut rows = query.query(params![agent, piece.session, piece.from, piece.end])?;
    while let Some(row) = rows.next()? {
        if is_cancelled.load(Relaxed) {
            break;
        }
        look_at(row.get_ref(0)?.as_str()?, row.get_ref(1)?.as_str()?)?;
    }
    Ok(found)
}

/// What the terminal with this key showed. Nothing if the history does not have it.
pub(super) fn output_of(database: &Connection, of: super::Conversation, terminal: &str) -> Result<String> {
    let mut query = database.prepare_cached("SELECT item FROM items WHERE agent = ? AND session = ? AND key = ?")?;
    let text: Option<String> = query.query_row(params![of.agent, of.session, terminal], |row| row.get(0)).optional()?;
    Ok(text.map(|text| read(terminal.to_owned(), &text)).transpose()?.map(|item| item.output()).unwrap_or_default())
}

pub(super) fn writer_of(item: &Item, from_core: &HashSet<String>) -> Writer {
    match item.role() {
        Role::Request if item.is_from_extension() || from_core.contains(item.text().trim()) => Writer::Circus,
        Role::Request => Writer::User,
        Role::Reply => Writer::Agent,
        _ if item.is_compaction() => Writer::Compaction,
        Role::Step | Role::Detail => Writer::Step,
    }
}

/// What the screen shows of the item. Nothing if it is no message and no step.
pub(super) fn searched_text(database: &Connection, of: Conversation, item: &Item) -> Result<Option<String>> {
    let mut text = match item.role() {
        Role::Detail => return Ok(None),
        Role::Step if item.is_call() => {
            let mut parts = vec![item.title().unwrap_or_default().to_owned()];
            add_texts(&item.update["rawInput"], &mut parts);
            parts.push(item.text());
            parts.join("\n")
        }
        Role::Request | Role::Reply | Role::Step => plain(&item.text()),
    };
    for terminal in item.terminals() {
        text.push('\n');
        text.push_str(&output_of(database, of, &terminal)?);
    }
    Ok(Some(text))
}

fn add_texts(value: &Value, texts: &mut Vec<String>) {
    match value {
        Value::String(text) => texts.push(text.clone()),
        Value::Array(values) => values.iter().for_each(|value| add_texts(value, texts)),
        Value::Object(fields) => fields.values().for_each(|value| add_texts(value, texts)),
        _ => {}
    }
}

/// The text without the signs of Markdown, because the screen does not show them. A word can begin in bold.
fn plain(markdown: &str) -> String {
    let mut text = String::with_capacity(markdown.len());
    for event in Parser::new_ext(markdown, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH) {
        match event {
            Event::Text(part) | Event::Code(part) => text.push_str(&part),
            Event::SoftBreak => text.push(' '),
            Event::HardBreak | Event::Rule => text.push('\n'),
            Event::End(TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Link) => {}
            Event::End(_) => text.push('\n'),
            _ => {}
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_chat_is_searched_in_pieces_as_one_chat() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(&folder.path().join("history.sqlite")).unwrap();
        let add = |session: &str, position: i64| {
            let id = format!("{session}-{position}");
            let item = serde_json::json!({
                "sessionUpdate": "agent_message",
                "messageId": id,
                "content": [{ "type": "text", "text": "lamp and lamp" }],
            });
            store
                .database()
                .execute(
                    "INSERT INTO items (agent, session, key, position, item) VALUES ('pi', ?, ?, ?, ?)",
                    params![session, format!("messageId/{id}"), position, item.to_string()],
                )
                .unwrap();
        };
        // The end of a piece is also the end of the first chat, and the second one ends in the middle of a piece.
        (0..2 * PIECE_ITEMS).for_each(|position| add("even", position));
        (0..PIECE_ITEMS + 2).for_each(|position| add("odd", position));

        let find = |before: Option<&str>, limit: i64| {
            let place = |session: &str, before: Option<&str>| Place {
                agent: "pi".to_owned(),
                session: session.to_owned(),
                before: before.map(str::to_owned),
            };
            let search = Search {
                words: vec!["lamp".to_owned()],
                messages: true,
                steps: true,
                sessions: vec![place("odd", None), place("even", before)],
                limit: usize::try_from(limit).unwrap(),
                since: None,
                until: None,
                failed: false,
                without_searches: false,
            };
            let found = store.search(&search, &AtomicBool::new(false)).unwrap();
            let number = |count: usize| i64::try_from(count).unwrap();
            found
                .into_iter()
                .map(|one| {
                    let ids: Vec<_> = one.hits.into_iter().map(|hit| hit.id).collect();
                    (one.session, number(one.count), number(one.places), ids)
                })
                .collect::<Vec<_>>()
        };
        let ids = |session: &str, end: i64, count: i64| -> Vec<String> {
            (end - count..end).rev().map(|position| format!("{session}-{position}")).collect()
        };

        let (odd, even): (i64, i64) = (PIECE_ITEMS + 2, 2 * PIECE_ITEMS);
        let limit = PIECE_ITEMS + 1;
        assert_eq!(
            find(None, limit),
            [
                ("odd".to_owned(), odd, 2 * odd, ids("odd", odd, limit)),
                ("even".to_owned(), even, 2 * even, ids("even", even, limit)),
            ]
        );
        let cut = find(Some("messageId/even-5"), limit).pop().unwrap();
        assert_eq!(cut, ("even".to_owned(), 5, 10, ids("even", 5, 5)));
    }

    #[test]
    fn screen_text_has_no_signs_of_markdown() {
        assert_eq!(plain("Switch to **Year**ly in [the page](a.html)").trim(), "Switch to Yearly in the page");
        assert_eq!(plain("| A | B |\n| - | - |\n| one | two |").trim().replace("\n\n", "\n"), "A\nB\none\ntwo");
    }

    #[test]
    fn quote_begins_with_a_whole_word_near_the_first_hit() {
        let words = Words::new(&["ПЛАН".to_owned()], false).unwrap();
        assert_eq!(words.quote("Новый план"), "Новый план");
        let long = format!("{} план {}", "слово ".repeat(20), "конец ".repeat(60));
        let quote = words.quote(&long);
        assert!(quote.starts_with("…слово слово"), "{quote}");
        assert!(quote.contains("план"), "{quote}");
        assert_eq!(quote.chars().count(), QUOTE_CHARS + 1);
        // A long line without a space.
        assert!(words.quote(&format!("{}план", "ё".repeat(90))).ends_with("ёплан"));
    }
}
