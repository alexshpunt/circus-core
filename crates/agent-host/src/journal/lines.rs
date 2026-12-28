//! The lines on their way to the files. The newest ones stay in memory, so an interface that follows the journal does
//! not wait for the disk.

use std::{
    collections::VecDeque,
    fs::File,
    io,
    os::unix::fs::FileExt,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::Duration,
};

use jiff::Timestamp;
use tokio::sync::OwnedSemaphorePermit;

use super::{
    Limits,
    files::{Segment, remove_old_files},
    lasting::{Change, LastingLines},
};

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

/// The end of a line. The files of a run count as one, also the ones that are gone.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Position {
    pub seq: usize,
    pub bytes: u64,
}

pub(super) struct Lines {
    folder: PathBuf,
    limits: Limits,
    queue: Mutex<Queue>,
    added: Condvar,
    written: Condvar,
}

struct Queue {
    /// The last lines without a gap: all that the file does not have, after some that it has.
    recent: VecDeque<Line>,
    last: usize,
    /// How far the writer is. The file misses a line before it only after an error of the disk.
    written: Position,
    /// The bytes of the written lines in `recent`.
    kept_bytes: usize,
    /// The files of this run that are still there, in order. The writer adds to the last one.
    segments: VecDeque<Segment>,
    lasting: LastingLines,
    /// What is free again when the line with the number is written.
    rooms: VecDeque<(usize, OwnedSemaphorePermit)>,
    has_ended: bool,
}

/// Where a reader finds the next lines.
pub(super) enum Place {
    Memory(Vec<Line>),
    /// The whole lines between two positions in the file. The first ones can be older than the reader needs. `base` is
    /// the position of the first byte of the file.
    File {
        file: Arc<File>,
        base: u64,
        start: u64,
        end: u64,
    },
    /// The file is gone. These lines still count, and the next file begins after `last`.
    Gone {
        lines: Vec<Line>,
        last: Position,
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
        let segment = self.segments.back_mut().expect("a journal has a file");
        if last.seq >= segment.marks.last().unwrap_or(&segment.start).seq + LINES_PER_MARK {
            segment.marks.push(self.written);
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
    pub fn new(folder: PathBuf, limits: Limits, first: Segment) -> Self {
        let queue = Queue {
            recent: VecDeque::new(),
            last: 0,
            written: Position::default(),
            kept_bytes: 0,
            segments: [first].into(),
            lasting: LastingLines::default(),
            rooms: VecDeque::new(),
            has_ended: false,
        };
        Self { folder, limits, queue: Mutex::new(queue), added: Condvar::new(), written: Condvar::new() }
    }

    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().expect("no code panics while it holds the journal")
    }

    /// Adds the entry of the agent, a JSON object with at least one field, and returns its number.
    pub fn add(&self, agent: &str, entry: &str, change: Option<Change>) -> usize {
        let fields = &entry[1..];
        let mut queue = self.queue();
        let seq = queue.last + 1;
        let json = format!(r#"{SEQ}{seq},"time":"{:.3}",{fields}"#, Timestamp::now());
        let line = Line { seq, json: json.into() };
        if let Some(change) = change {
            queue.lasting.take(agent, change, &line);
        }
        queue.recent.push_back(line);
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

    /// Writes each new line to the files, until the journal ends. A reader or an agent never waits here.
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
            let start = queue.written;
            let segment = queue.segments.back().expect("a journal has a file");
            let (mut file, mut base) = (segment.file.clone(), segment.start.bytes);
            drop(queue);

            if start.bytes - base >= self.limits.file {
                // Without a new file the old one goes on.
                match self.start_segment(start) {
                    Ok(next) => (file, base) = (next, start.bytes),
                    Err(error) => eprintln!("The journal stays in its file: {error}"),
                }
            }
            let start = start.bytes;
            let end = write(&file, &lines, start - base).map_or_else(
                |error| {
                    let (first, last) = (lines[0].seq, lines[lines.len() - 1].seq);
                    eprintln!("The journal misses the lines {first} to {last}: {error}");
                    start
                },
                |written| start + written,
            );
            queue = self.queue();
            queue.finish(&lines, end);
            self.written.notify_all();
        }
    }

    /// Starts the next file and removes the oldest ones, also those of former runs.
    fn start_segment(&self, start: Position) -> io::Result<Arc<File>> {
        let last = self.queue().segments.back().map(|segment| segment.time);
        let next = Segment::create(&self.folder, start, last)?;
        let file = next.file.clone();
        self.queue().segments.push_back(next);

        match remove_old_files(&self.folder, self.limits.old_files()) {
            // A reader that is in one of them has it open and reads on.
            Ok(Some(oldest)) => self.queue().segments.retain(|segment| segment.name() >= oldest),
            Ok(None) => {}
            Err(error) => eprintln!("Old journals stay in {}: {error}", self.folder.display()),
        }
        Ok(file)
    }

    /// The first number from which all lines are in the files or in memory.
    pub fn first(&self) -> usize {
        self.queue().segments.front().map_or(1, |segment| segment.start.seq + 1)
    }

    /// Finds the lines after `seen`. `seen.bytes` is a position in the file before them.
    pub fn after(&self, seen: Position, limit: usize) -> Place {
        let queue = self.queue();
        let first = queue.recent.front().map_or(queue.last + 1, |line| line.seq);
        // At the end of the file the lines between are missing after an error of the disk.
        if first <= seen.seq + 1 || seen.bytes >= queue.written.bytes {
            return Place::Memory(queue.recent_from(first.max(seen.seq + 1), limit));
        }
        let oldest = queue.segments.front().expect("a journal has a file");
        if seen.seq < oldest.start.seq {
            return Place::Gone { lines: queue.lasting.between(seen.seq, oldest.start.seq), last: oldest.start };
        }
        // A file can miss its last lines after an error of the disk. Then the reader is at its end before their numbers.
        let is_before = |segment: &Segment| segment.start.seq <= seen.seq || segment.start.bytes <= seen.bytes;
        let next = queue.segments.partition_point(is_before);
        let segment = &queue.segments[next.saturating_sub(1)];
        let marks = segment.marks.partition_point(|mark| mark.seq <= seen.seq);
        let mark = marks.checked_sub(1).map_or(segment.start, |last| segment.marks[last]);
        Place::File {
            file: segment.file.clone(),
            base: segment.start.bytes,
            start: mark.bytes.max(seen.bytes),
            end: queue.segments.get(next).map_or(queue.written.bytes, |next| next.start.bytes),
        }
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

/// Returns how many bytes the lines have.
fn write(file: &File, lines: &[Line], start: u64) -> io::Result<u64> {
    let mut text = Vec::with_capacity(lines.iter().map(|line| line.json.len() + 1).sum());
    for line in lines {
        text.extend_from_slice(line.json.as_bytes());
        text.push(b'\n');
    }
    // The next lines overwrite the ones that a full disk cut off.
    file.write_all_at(&text, start)?;
    Ok(text.len() as u64)
}
