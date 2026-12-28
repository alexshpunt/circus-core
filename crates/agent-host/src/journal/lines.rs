//! The lines on their way to the file. The newest ones stay in memory, so an interface that follows the journal does
//! not wait for the disk.

use std::{
    collections::VecDeque,
    fs::File,
    io,
    os::unix::fs::FileExt,
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::Duration,
};

use jiff::Timestamp;
use tokio::sync::OwnedSemaphorePermit;

/// The writer takes this much at once. A longer line goes alone.
const WRITE_BYTES: usize = 1024 * 1024;
/// So many bytes stay in memory after they were written, for the readers that are only a little late.
const KEPT_BYTES: usize = 1024 * 1024;
/// A reader finds its first line from the mark before it. A mark for each line would take memory without a limit.
const LINES_PER_MARK: usize = 1024;

/// The start of each line.
const SEQ: &str = r#"{"seq":"#;

/// One line of the journal as JSON, ready to send.
#[derive(Clone, Debug)]
pub struct Line {
    pub seq: usize,
    pub json: Arc<str>,
}

impl Line {
    /// Reads the number out of a line from the file.
    pub(super) fn parse(json: &str) -> Option<Self> {
        let (seq, _) = json.strip_prefix(SEQ)?.split_once(',')?;
        Some(Self { seq: seq.parse().ok()?, json: json.into() })
    }
}

/// The end of a line in the file.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Position {
    pub seq: usize,
    pub bytes: u64,
}

pub(super) struct Lines {
    file: File,
    queue: Mutex<Queue>,
    added: Condvar,
    written: Condvar,
}

#[derive(Default)]
struct Queue {
    /// The last lines without a gap: all that the file does not have, after some that it has.
    recent: VecDeque<Line>,
    last: usize,
    /// How far the writer is. The file misses a line before it only after an error of the disk.
    written: Position,
    /// The bytes of the written lines in `recent`.
    kept_bytes: usize,
    /// About one mark for `LINES_PER_MARK` lines, in order.
    marks: Vec<Position>,
    /// What is free again when the line with the number is written.
    rooms: VecDeque<(usize, OwnedSemaphorePermit)>,
    has_ended: bool,
}

/// Where a reader finds the next lines.
pub(super) enum Place {
    Memory(Vec<Line>),
    /// The whole lines between two positions in the file. The first ones can be older than the reader needs.
    File {
        start: u64,
        end: u64,
    },
}

impl Queue {
    /// The lines from `seq` on in memory, up to `limit` bytes but at least one.
    fn recent_from(&self, seq: usize, limit: usize) -> Vec<Line> {
        let first = self.recent.front().map_or(seq, |line| line.seq);
        let mut bytes = 0;
        let fits = |line: &&Line| {
            let is_first = bytes == 0;
            bytes += line.json.len() + 1;
            is_first || bytes <= limit
        };
        self.recent.range(seq - first..).take_while(fits).cloned().collect()
    }

    /// Notes that the writer is done with the lines. `bytes` is the new end of the file.
    fn finish(&mut self, lines: &[Line], bytes: u64) {
        let Some(last) = lines.last() else { return };
        self.written = Position { seq: last.seq, bytes };
        if last.seq >= self.marks.last().map_or(0, |mark| mark.seq) + LINES_PER_MARK {
            self.marks.push(self.written);
        }
        self.kept_bytes += lines.iter().map(|line| line.json.len()).sum::<usize>();
        while self.kept_bytes > KEPT_BYTES {
            let line = self.recent.pop_front().expect("the kept bytes are of these lines");
            self.kept_bytes -= line.json.len();
        }
        while self.rooms.pop_front_if(|(seq, _)| *seq <= last.seq).is_some() {}
    }
}

impl Lines {
    pub fn new(file: File) -> Self {
        Self { file, queue: Mutex::default(), added: Condvar::new(), written: Condvar::new() }
    }

    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().expect("no code panics while it holds the journal")
    }

    /// Adds the entry, a JSON object with at least one field, and returns its number.
    pub fn add(&self, entry: &str) -> usize {
        let fields = &entry[1..];
        let mut queue = self.queue();
        let seq = queue.last + 1;
        let json = format!(r#"{SEQ}{seq},"time":"{:.3}",{fields}"#, Timestamp::now());
        queue.recent.push_back(Line { seq, json: json.into() });
        queue.last = seq;
        self.added.notify_one();
        seq
    }

    pub fn last(&self) -> usize {
        self.queue().last
    }

    pub fn release(&self, room: OwnedSemaphorePermit) {
        let mut queue = self.queue();
        if queue.written.seq < queue.last {
            let last = queue.last;
            queue.rooms.push_back((last, room));
        }
    }

    /// Writes each new line to the file, until the journal ends. A reader or an agent never waits here.
    pub fn write_all(&self) {
        let mut queue = self.queue();
        loop {
            let lines = queue.recent_from(queue.written.seq + 1, WRITE_BYTES);
            if lines.is_empty() {
                if queue.has_ended {
                    return;
                }
                queue = self.added.wait(queue).expect("no code panics while it holds the journal");
                continue;
            }
            let start = queue.written.bytes;
            drop(queue);

            let end = self.write(&lines, start).unwrap_or_else(|error| {
                let (first, last) = (lines[0].seq, lines[lines.len() - 1].seq);
                eprintln!("The journal misses the lines {first} to {last}: {error}");
                start
            });
            queue = self.queue();
            queue.finish(&lines, end);
            self.written.notify_all();
        }
    }

    /// Returns the new end of the file.
    fn write(&self, lines: &[Line], start: u64) -> io::Result<u64> {
        let mut text = Vec::with_capacity(lines.iter().map(|line| line.json.len() + 1).sum());
        for line in lines {
            text.extend_from_slice(line.json.as_bytes());
            text.push(b'\n');
        }
        // The next lines overwrite the ones that a full disk cut off.
        self.file.write_all_at(&text, start)?;
        Ok(start + text.len() as u64)
    }

    /// Finds the lines after `seen`. `seen.bytes` is a position in the file before them.
    pub fn after(&self, seen: Position, limit: usize) -> Place {
        let queue = self.queue();
        let first = queue.recent.front().map_or(queue.last + 1, |line| line.seq);
        // At the end of the file the lines between are missing after an error of the disk.
        if first <= seen.seq + 1 || seen.bytes >= queue.written.bytes {
            return Place::Memory(queue.recent_from(first.max(seen.seq + 1), limit));
        }
        let marks = queue.marks.partition_point(|mark| mark.seq <= seen.seq);
        let mark = marks.checked_sub(1).map_or(0, |last| queue.marks[last].bytes);
        Place::File { start: mark.max(seen.bytes), end: queue.written.bytes }
    }

    pub fn file(&self) -> &File {
        &self.file
    }

    pub fn wait_for_file(&self, limit: Duration) -> bool {
        let queue = self.queue();
        let last = queue.last;
        let waited = self.written.wait_timeout_while(queue, limit, |queue| queue.written.seq < last);
        !waited.expect("no code panics while it holds the journal").1.timed_out()
    }

    pub fn end(&self) {
        self.queue().has_ended = true;
        self.added.notify_one();
    }
}
