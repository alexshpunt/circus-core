//! Reads the journal from its file, so that no line waits in memory for a window that may come.

use std::{fs::File, io, os::unix::fs::FileExt, sync::Arc, vec};

use tokio::{sync::watch, task};

/// A longer line is read alone.
const BATCH_BYTES: usize = 256 * 1024;

/// One line of the journal as JSON, ready to send.
#[derive(Clone, Debug)]
pub struct Line {
    pub seq: usize,
    pub json: String,
}

/// How far the file is complete.
#[derive(Clone, Copy, Debug, Default)]
pub struct Written {
    pub lines: usize,
    pub bytes: u64,
}

/// Goes through the lines in order and then waits for new ones.
pub struct Reader {
    file: Arc<File>,
    written: watch::Receiver<Written>,
    /// Everything up to here is in `batch` or was there.
    taken: Written,
    batch: vec::IntoIter<Line>,
    /// The reader returns only the lines after this one.
    last_seen: usize,
    /// Where the file ended when the reader came.
    past_end: u64,
    skips_native: bool,
}

impl Reader {
    /// `start` is the end of a line at or before `last_seen`.
    pub(super) fn new(file: Arc<File>, written: watch::Receiver<Written>, start: Written, last_seen: usize) -> Self {
        let past_end = written.borrow().bytes;
        Self { file, written, taken: start, batch: Vec::new().into_iter(), last_seen, past_end, skips_native: false }
    }

    /// Leaves out the records in the own protocols of the agents. They are most of a journal, and a chat never needs
    /// them.
    pub fn without_native(self) -> Self {
        Self { skips_native: true, ..self }
    }

    /// Returns nothing after the last line that was there when the reader came.
    pub async fn next_past(&mut self) -> io::Result<Option<Line>> {
        loop {
            if let Some(line) = self.next_in_batch() {
                return Ok(Some(line));
            }
            if self.taken.bytes >= self.past_end {
                return Ok(None);
            }
            self.read_batch(self.past_end).await?;
        }
    }

    /// Returns nothing after the end of the journal.
    pub async fn next(&mut self) -> io::Result<Option<Line>> {
        loop {
            if let Some(line) = self.next_in_batch() {
                return Ok(Some(line));
            }
            let end = self.written.borrow_and_update().bytes;
            if self.taken.bytes < end {
                self.read_batch(end).await?;
            } else if self.written.changed().await.is_err() {
                return Ok(None);
            }
        }
    }

    fn next_in_batch(&mut self) -> Option<Line> {
        self.batch.find(|line| line.seq > self.last_seen && !(self.skips_native && is_native(&line.json)))
    }

    async fn read_batch(&mut self, end: u64) -> io::Result<()> {
        let (file, start) = (self.file.clone(), self.taken.bytes);
        let text = task::spawn_blocking(move || read_lines(&file, start, end)).await??;

        let lines: Vec<_> =
            (self.taken.lines + 1..).zip(text.lines()).map(|(seq, json)| Line { seq, json: json.to_owned() }).collect();
        self.taken.bytes += text.len() as u64;
        self.taken.lines += lines.len();
        self.batch = lines.into_iter();
        Ok(())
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
        file.read_exact_at(&mut bytes[known..], position)?;

        if let Some(last) = bytes[known..].iter().rposition(|byte| *byte == b'\n') {
            bytes.truncate(known + last + 1);
            return String::from_utf8(bytes).map_err(io::Error::other);
        }
        if rest == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
}
