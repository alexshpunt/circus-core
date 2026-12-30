//! Finds words in the stored conversations. It reads the texts themselves, so it also finds a part of a word.

use std::{
    collections::HashSet,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    thread,
};

use anyhow::{Result, ensure};
use pulldown_cmark::{Event, Options, Parser, TagEnd};
use regex::{Regex, RegexBuilder};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    Conversation, Store,
    forks::{self, Part, Spot},
    item::{Item, Role},
    store::{core_messages, read},
};
use crate::convert::meta::TIME;

/// The disk and the memory do not get faster with more.
const MAX_READERS: usize = 8;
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Writer {
    User,
    Agent,
    Step,
    /// Core or an extension wrote it in the name of the user.
    Circus,
}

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
    fn new(words: &[String]) -> Result<Self> {
        ensure!(words.iter().any(|word| !word.is_empty()), "a search needs a word");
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

    /// Most steps end here, before anything reads their JSON.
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

impl Store {
    /// The conversations that have the words, in the order of the search. Ends early after a cancellation.
    pub fn search(&self, search: &Search, is_cancelled: &AtomicBool) -> Result<Vec<Found>> {
        let words = Words::new(&search.words)?;
        self.database().execute_batch(MESSAGES_INDEX)?;
        let readers =
            thread::available_parallelism().map_or(1, usize::from).min(MAX_READERS).min(search.sessions.len());
        let next = AtomicUsize::new(0);
        // Each reader has a connection of its own, so nobody waits with a message for the search.
        let read = || -> Result<Vec<(usize, Found)>> {
            let database = self.reader()?;
            let mut found = Vec::new();
            loop {
                let index = next.fetch_add(1, Relaxed);
                let Some(place) = search.sessions.get(index) else {
                    return Ok(found);
                };
                let one = look_in(&database, place, search, &words, is_cancelled)?;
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
        Ok(found.into_iter().map(|(_, one)| one).collect())
    }
}

fn look_in(
    database: &Connection,
    Place { agent, session, before }: &Place,
    search: &Search,
    words: &Words,
    is_cancelled: &AtomicBool,
) -> Result<Found> {
    let mut found = Found { agent: agent.clone(), session: session.clone(), count: 0, places: 0, hits: Vec::new() };
    let of = Conversation { agent, session };
    let parts = forks::parts(database, of)?;
    let end = match before {
        None => Some(Spot::END),
        Some(key) => forks::spot_of(database, of, &parts, key)?,
    };
    let Some(end) = end else {
        return Ok(found);
    };
    // SQLite takes the index only for a query with the same condition.
    let only = if search.steps { "" } else { ONLY_MESSAGES };
    let mut query = database.prepare_cached(&format!(
        "SELECT key, item FROM items
        WHERE agent = ?1 AND session = ?2 AND position <= ?3 AND position < ?4 {only}
        ORDER BY position DESC"
    ))?;
    // A source that is searched too shows what it shares, also what it shares with its own source.
    let is_searched = |session: &str| search.sessions.iter().any(|of| of.agent == *agent && of.session == session);
    for (index, Part { session, until }) in parts.iter().enumerate().skip(end.part) {
        if index > 0 && is_searched(session) {
            break;
        }
        let from_core = core_messages(database, Conversation { agent, session })?;
        let mut rows = query.query(params![agent, session, until, end.end_in(index)])?;
        while let Some(row) = rows.next()? {
            if is_cancelled.load(Relaxed) {
                return Ok(found);
            }
            let (key, json) = (row.get_ref(0)?.as_str()?, row.get_ref(1)?.as_str()?);
            if !key.starts_with("messageId/") && !words.can_be_in(json) {
                continue;
            }
            let item = read(key.to_owned(), json)?;
            let Some((from, text)) = text_of(&item, &from_core) else {
                continue;
            };
            let is_wanted = if from == Writer::Step { search.steps } else { search.messages };
            if !is_wanted || !words.are_in(&text) {
                continue;
            }
            found.count += 1;
            found.places += words.any.find_iter(&text).count();
            if found.hits.len() < search.limit {
                let time = item.update["_meta"][TIME].clone();
                found.hits.push(Hit { id: item.id().to_owned(), from, quote: words.quote(&text), time });
            }
        }
    }
    Ok(found)
}

/// What the screen shows of the item. Nothing if it is no message and no step.
fn text_of(item: &Item, from_core: &HashSet<String>) -> Option<(Writer, String)> {
    match item.role() {
        Role::Request => {
            let text = item.text();
            let is_ours = item.is_from_extension() || from_core.contains(text.trim());
            Some((if is_ours { Writer::Circus } else { Writer::User }, plain(&text)))
        }
        Role::Reply => Some((Writer::Agent, plain(&item.text()))),
        Role::Step if item.is_call() => {
            let mut parts = vec![item.update["title"].as_str().unwrap_or_default().to_owned()];
            add_texts(&item.update["rawInput"], &mut parts);
            parts.push(item.text());
            Some((Writer::Step, parts.join("\n")))
        }
        Role::Step => Some((Writer::Step, plain(&item.text()))),
        Role::Detail => None,
    }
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
    fn screen_text_has_no_signs_of_markdown() {
        assert_eq!(plain("Switch to **Year**ly in [the page](a.html)").trim(), "Switch to Yearly in the page");
        assert_eq!(plain("| A | B |\n| - | - |\n| one | two |").trim().replace("\n\n", "\n"), "A\nB\none\ntwo");
    }

    #[test]
    fn quote_begins_with_a_whole_word_near_the_first_hit() {
        let words = Words::new(&["ПЛАН".to_owned()]).unwrap();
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
