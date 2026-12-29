//! Reads the journal: the newest lines from memory and the others from the files, so that no line waits in memory for
//! a window that may come.

use std::{fs::File, io, sync::Arc, vec};

use tokio::{sync::watch, task};

use super::lines::{Line, Lines, Place, Position};
use crate::platform;

/// A longer line is read alone.
const BATCH_BYTES: usize = 256 * 1024;

/// Goes through the lines in order and then waits for new ones.
pub struct Reader {
    lines: Arc<Lines>,
    news: watch::Receiver<()>,
    /// The last line that is in `batch` or was there. In the files it ends here or later.
    seen: Position,
    batch: vec::IntoIter<Line>,
    /// The first number from which the journal had all lines when the reader came.
    first: usize,
    /// The last line when the reader came.
    past_end: usize,
    skips_native: bool,
}

impl Reader {
    /// A number from another journal can be too high. Its reader gets only what is new.
    pub(super) fn new(lines: Arc<Lines>, news: watch::Receiver<()>, last_seen: usize) -> Self {
        let (first, past_end) = (lines.first(), lines.last());
        let seen = Position { seq: last_seen.min(past_end), bytes: 0 };
        Self { lines, news, seen, batch: Vec::new().into_iter(), first, past_end, skips_native: false }
    }

    /// Leaves out the records in the own protocols of the agents. They are most of a journal, and a chat never needs
    /// them.
    pub fn without_native(self) -> Self {
        Self { skips_native: true, ..self }
    }

    /// The first number from which the reader gets all lines. Before it, there are only the ones that still count.
    pub fn first(&self) -> usize {
        self.first
    }

    /// Returns nothing after the last line that was there when the reader came.
    pub async fn next_past(&mut self) -> io::Result<Option<Line>> {
        loop {
            if let Some(line) = self.next_in_batch(self.past_end) {
                return Ok(Some(line));
            }
            let is_past = self.batch.as_slice().is_empty() && self.seen.seq < self.past_end;
            if !is_past || !self.take_batch().await? {
                return Ok(None);
            }
        }
    }

    /// Returns nothing after the end of the journal.
    pub async fn next(&mut self) -> io::Result<Option<Line>> {
        loop {
            if let Some(line) = self.next_in_batch(usize::MAX) {
                return Ok(Some(line));
            }
            self.news.borrow_and_update();
            if !self.take_batch().await? && self.news.changed().await.is_err() {
                return Ok(None);
            }
        }
    }

    fn next_in_batch(&mut self, last: usize) -> Option<Line> {
        while self.batch.as_slice().first().is_some_and(|line| line.seq <= last) {
            let line = self.batch.next()?;
            if !(self.skips_native && is_native(&line.json)) {
                return Some(line);
            }
        }
        None
    }

    /// Returns whether the journal has more lines now.
    async fn take_batch(&mut self) -> io::Result<bool> {
        let lines = match self.lines.after(self.seen, BATCH_BYTES) {
            Place::Memory(lines) if lines.is_empty() => return Ok(false),
            Place::Memory(lines) => lines,
            // So the reader knows that it missed something. It can begin again.
            Place::Gone { last, .. } if last.seq >= self.first => {
                return Err(io::Error::other("the reader was too slow, and its next lines are gone"));
            }
            Place::Gone { lines, last } => {
                self.seen = last;
                self.batch = lines.into_iter();
                return Ok(true);
            }
            Place::File { file, base, start, end } => {
                let text = task::spawn_blocking(move || read_lines(&file, start - base, end - base)).await??;
                self.seen.bytes = start + text.len() as u64;
                let lines: Option<Vec<_>> = text.lines().map(Line::parse).collect();
                let mut lines = lines.ok_or(io::ErrorKind::InvalidData)?;
                lines.retain(|line| line.seq > self.seen.seq);
                lines
            }
        };
        self.seen.seq = lines.last().map_or(self.seen.seq, |line| line.seq);
        self.batch = lines.into_iter();
        Ok(true)
    }
}

/// Without parsing, because a day of work is a gigabyte. A line starts with its number, time, agent and direction. A
/// message comes before the record that it was made from, so this is a record alone.
fn is_native(json: &str) -> bool {
    let direction = json.split_once(r#","direction":""#).and_then(|(_, rest)| rest.split_once('"'));
    direction.is_some_and(|(_, rest)| rest.starts_with(r#","native":"#))
}

/// Reads one whole line or more. A line must end at `end`.
fn read_lines(file: &File, start: u64, end: u64) -> io::Result<String> {
    let mut bytes = Vec::new();
    loop {
        let known = bytes.len();
        let position = start + known as u64;
        let rest = usize::try_from(end - position).unwrap_or(usize::MAX);
        bytes.resize(known + rest.min(known.max(BATCH_BYTES)), 0);
        platform::read_exact_at(file, &mut bytes[known..], position)?;

        if let Some(last) = bytes[known..].iter().rposition(|byte| *byte == b'\n') {
            bytes.truncate(known + last + 1);
            return String::from_utf8(bytes).map_err(io::Error::other);
        }
        if rest == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
}
