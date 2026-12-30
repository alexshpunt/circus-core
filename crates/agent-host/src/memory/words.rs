//! The search by words. It compares only the start of each word, so that it finds the other forms of a word too. This
//! works for each language that puts its endings at the end, such as English and Russian.

use anyhow::Result;
use rusqlite::params;

use super::{Place, Record, tables};
use crate::work::Change;

const WORD_CHARS: usize = 5;
/// The name, the summary and the text.
const SEARCH: &str = "
    SELECT rowid FROM memory_words WHERE memory_words MATCH ? ORDER BY bm25(memory_words, 2.0, 3.0, 1.0), rowid
";

fn words(text: &str) -> impl Iterator<Item = String> {
    let words = text.split(|letter: char| !letter.is_alphanumeric()).filter(|word| !word.is_empty());
    words.map(str::to_lowercase)
}

/// What to look for. The start of a short word has its ending too, so `test` finds `tests`, and `tests` finds `test`.
fn wanted(word: &str) -> Vec<String> {
    let letters: Vec<char> = word.chars().collect();
    let start = |count: usize| format!("\"{}\"", letters.iter().take(count).collect::<String>());
    match letters.len() {
        3 => vec![start(3) + "*"],
        4 => vec![start(4) + "*", start(3)],
        5 => vec![start(5), start(4)],
        _ => vec![start(WORD_CHARS)],
    }
}

pub fn add(change: &Change, record: &Record) -> Result<()> {
    let line = |text: &str| {
        let starts = words(text).map(|word| word.chars().take(WORD_CHARS).collect::<String>());
        starts.collect::<Vec<_>>().join(" ")
    };
    let content = &record.content;
    change.execute(
        "INSERT INTO memory_words (rowid, name, summary, text) VALUES (?, ?, ?, ?)",
        params![record.number, line(&content.name), line(&content.summary), line(&content.text)],
    )?;
    Ok(())
}

pub fn search(
    database: &rusqlite::Connection,
    text: &str,
    reads: impl Fn(&Place) -> bool,
    limit: usize,
) -> Result<Vec<Record>> {
    let any: Vec<_> = words(text).flat_map(|word| wanted(&word)).collect();
    if any.is_empty() {
        return Ok(Vec::new());
    }
    let mut find = database.prepare_cached(SEARCH)?;
    let mut rows = find.query([any.join(" OR ")])?;
    let mut found = Vec::new();
    while let Some(row) = rows.next()? {
        let record = tables::record(database, row.get(0)?)?;
        found.extend(record.filter(|record| reads(&record.project)));
        if found.len() == limit {
            break;
        }
    }
    Ok(found)
}
