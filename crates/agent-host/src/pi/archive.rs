//! The usage of the entries that are not in the session file any more. The extension pi-compact cuts the entries before
//! a compaction out of the file and adds them to an archive beside it, and Pi counts only what is in the file.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, BufRead, BufReader, Seek, SeekFrom},
    mem,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::Value;
use tokio::task::spawn_blocking;

use crate::json_line;

/// The archive of one session. It can have hundreds of megabytes and only grows, so each part is read once.
#[derive(Default)]
pub struct Archive {
    session: PathBuf,
    /// The sizes of both files at the last look.
    archive_size: u64,
    session_size: u64,
    /// The end of the last whole line that was read.
    read: u64,
    /// By the ID of the entry. The archive has an entry twice if the extension changed it between two cuts.
    archived: BTreeMap<String, Usage>,
    /// Of the archived entries that are not in the session file.
    cut: Usage,
}

/// What one or more answers of a model took, with the names of Pi.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Usage {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    cost: Cost,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct Cost {
    total: f64,
}

impl Archive {
    /// Reads what is new, and tells whether [`Self::cut`] can be different now. Then an answer that Pi gave before this
    /// look can be from the time before the cut.
    pub async fn follow(&mut self, session: PathBuf) -> Result<bool> {
        let mut archive = mem::take(self);
        let look = spawn_blocking(move || {
            let is_changed = archive.look(&session);
            (archive, is_changed)
        });
        let (archive, is_changed) = look.await.context("look at the archive of the session")?;
        *self = archive;
        is_changed
    }

    /// Waits for the disk.
    fn look(&mut self, session: &Path) -> Result<bool> {
        let archive = session.with_extension("archive.jsonl");
        let archive_size = size(&archive)?;
        if self.session != session || archive_size < self.archive_size {
            *self = Self { session: session.to_owned(), ..Self::default() };
        }
        if archive_size == 0 {
            return Ok(false);
        }

        // The extension adds to the archive first and then replaces the session file with a shorter one.
        let session_size = size(session)?;
        let is_changed = archive_size != self.archive_size || session_size < self.session_size;
        if is_changed {
            let (added, end) = usages(&archive, self.read)?;
            self.archived.extend(added);
            self.read = end;
            let (kept, _) = usages(session, 0)?;
            let cut = self.archived.iter().filter(|(id, _)| !kept.contains_key(*id));
            self.cut = cut.fold(Usage::default(), |sum, (_, usage)| sum.plus(usage));
        }
        self.archive_size = archive_size;
        self.session_size = session_size;
        Ok(is_changed)
    }

    pub fn cut(&self) -> Usage {
        self.cut
    }
}

impl Usage {
    fn plus(self, other: &Self) -> Self {
        Self {
            input: self.input + other.input,
            output: self.output + other.output,
            cache_read: self.cache_read + other.cache_read,
            cache_write: self.cache_write + other.cache_write,
            cost: Cost { total: self.cost.total + other.cost.total },
        }
    }

    /// Adds this to the session statistics of Pi.
    pub fn add_to(&self, stats: &mut Value) {
        let Self { input, output, cache_read, cache_write, cost } = *self;
        let total = input + output + cache_read + cache_write;
        let counts = [
            ("input", input),
            ("output", output),
            ("cacheRead", cache_read),
            ("cacheWrite", cache_write),
            ("total", total),
        ];
        for (name, count) in counts {
            let counted = &mut stats["tokens"][name];
            *counted = (counted.as_u64().unwrap_or_default() + count).into();
        }
        stats["cost"] = (stats["cost"].as_f64().unwrap_or_default() + cost.total).into();
    }
}

/// A file that does not exist has no bytes.
fn size(path: &Path) -> Result<u64> {
    match fs::metadata(path) {
        Ok(facts) => Ok(facts.len()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error).with_context(|| format!("look at {}", path.display())),
    }
}

/// The usage of the entries from this place on, by their IDs, and the end of the last whole line.
fn usages(path: &Path, start: u64) -> Result<(BTreeMap<String, Usage>, u64)> {
    let read = || -> io::Result<_> {
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(start))?;
        let mut lines = BufReader::new(file);
        let (mut found, mut end, mut line) = (BTreeMap::new(), start, Vec::new());
        // Pi or the extension can be in the middle of the last line.
        while lines.read_until(b'\n', &mut line)? > 0 && line.ends_with(b"\n") {
            end += line.len() as u64;
            found.extend(usage_of(&line));
            line.clear();
        }
        Ok((found, end))
    };
    read().with_context(|| format!("read the usage in {}", path.display()))
}

/// Counts the same entries as the session statistics of Pi. Pi skips a line that it cannot read, too.
fn usage_of(line: &[u8]) -> Option<(String, Usage)> {
    #[derive(Deserialize)]
    struct Entry {
        id: String,
        r#type: String,
        usage: Option<Usage>,
        message: Option<Message>,
    }
    #[derive(Deserialize)]
    struct Message {
        role: String,
        usage: Option<Usage>,
    }
    // Most of the bytes are results of tools, which have no usage.
    let line = str::from_utf8(line).ok().filter(|line| line.contains("\"usage\""))?;
    let entry: Entry = json_line::parse_as(line).ok()?;
    let usage = match entry.r#type.as_str() {
        "usage" | "compaction" | "branch_summary" => entry.usage,
        "message" => entry.message.filter(|message| ["assistant", "toolResult"].contains(&&*message.role))?.usage,
        _ => None,
    };
    Some((entry.id, usage?))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use serde_json::json;
    use tempfile::TempDir;

    use super::*;

    struct Files {
        folder: TempDir,
        archive: Archive,
    }

    impl Files {
        fn new() -> Self {
            Self { folder: TempDir::new().unwrap(), archive: Archive::default() }
        }

        fn session(&self) -> PathBuf {
            self.folder.path().join("2026-12-31_a.b.jsonl")
        }

        fn keep(&self, lines: &[String]) {
            fs::write(self.session(), lines.concat()).unwrap();
        }

        fn archive(&self, text: &str) {
            let path = self.folder.path().join("2026-12-31_a.b.archive.jsonl");
            File::options().create(true).append(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
        }

        /// Whether the look found a change, and the output tokens of the entries that were cut.
        fn look(&mut self) -> (bool, u64) {
            let session = self.session();
            (self.archive.look(&session).unwrap(), self.archive.cut().output)
        }
    }

    fn answer(id: &str, parent: &str, output: u64) -> String {
        let message = json!({ "role": "assistant", "usage": { "output": output, "cost": { "total": 0.5 } } });
        format!("{}\n", json!({ "type": "message", "id": id, "parentId": parent, "message": message }))
    }

    #[test]
    fn session_without_an_archive_has_no_cut() {
        let mut files = Files::new();
        assert_eq!(files.look(), (false, 0));
        files.keep(&[answer("a", "", 1)]);
        assert_eq!(files.look(), (false, 0));
    }

    #[test]
    fn entry_in_both_files_or_twice_in_the_archive_counts_once() {
        let mut files = Files::new();
        files.archive(&[answer("a", "", 1), answer("b", "a", 10)].concat());
        files.keep(&[answer("b", "", 10), answer("c", "b", 100)]);
        assert_eq!(files.look(), (true, 1));
        assert_eq!(files.look(), (false, 1));

        files.archive(&[answer("b", "", 10), answer("c", "b", 100)].concat());
        files.keep(&[answer("d", "", 1000)]);
        assert_eq!(files.look(), (true, 111));
    }

    #[test]
    fn look_in_the_middle_of_a_cut_is_corrected() {
        let mut files = Files::new();
        let (first, second) = (answer("a", "", 1), answer("b", "a", 10));
        files.keep(&[first.clone(), second.clone()]);
        files.archive(&first);
        assert_eq!(files.look(), (true, 0));
        files.keep(&[second]);
        assert_eq!(files.look(), (true, 1));
    }

    #[test]
    fn unfinished_line_counts_when_it_is_whole() {
        let mut files = Files::new();
        let (first, second) = (answer("a", "", 1), answer("b", "a", 10));
        let (start, rest) = second.split_at(20);
        files.archive(&format!("\0\0\n\n{first}{start}"));
        assert_eq!(files.look(), (true, 1));
        files.archive(rest);
        assert_eq!(files.look(), (true, 11));
    }

    #[test]
    fn each_kind_of_entry_that_pi_counts_is_added_to_its_statistics() {
        let usage = json!({ "input": 1, "output": 2, "cacheRead": 3, "cacheWrite": 4, "cost": { "total": 0.25 } });
        let message = |role: &str| json!({ "type": "message", "message": { "role": role, "usage": usage } });
        let entry = |kind: &str| json!({ "type": kind, "usage": usage });
        let counted = [message("assistant"), message("toolResult"), entry("usage"), entry("compaction")];
        let other = [message("user"), entry("custom"), json!({ "type": "custom", "data": { "usage": usage } })];
        let mut files = Files::new();
        for (number, mut entry) in counted.into_iter().chain([entry("branch_summary")]).chain(other).enumerate() {
            entry["id"] = number.to_string().into();
            files.archive(&format!("{entry}\n"));
        }
        files.look();

        let tokens = json!({ "input": 10, "output": 10, "cacheRead": 10, "cacheWrite": 10, "total": 40 });
        let mut stats = json!({ "tokens": tokens, "cost": 1.0 });
        files.archive.cut().add_to(&mut stats);
        let tokens = json!({ "input": 15, "output": 20, "cacheRead": 25, "cacheWrite": 30, "total": 90 });
        assert_eq!(stats, json!({ "tokens": tokens, "cost": 2.25 }));
    }
}
