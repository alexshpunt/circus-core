//! Bytes that the host needs only for a while, such as the whole history of one chat. A long chat has hundreds of
//! megabytes of them, so all but the last ones wait in a file without a name. The file is gone when nobody reads it.

use std::{
    fs::File,
    io, mem,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use tokio::time::timeout;

use crate::{platform, process::limit, waiting::waiting};

/// So much stays in memory. Most chats need no file.
pub const MEMORY_BYTES: usize = 1024 * 1024;
/// How long [`Spool::settle_in_time`] waits for the disk in total. A keeper drops a host that takes 10 seconds for a
/// line, and [`crate::keeper`] can wait for half of them for another reason.
const DISK_LIMIT: Duration = Duration::from_secs(2);

pub struct Spool {
    /// Not the one for temporary files of the system, because that one can be in memory.
    folder: PathBuf,
    file: Option<Arc<File>>,
    /// The file has the bytes before this position.
    written: u64,
    /// All bytes after them.
    rest: Arc<Vec<u8>>,
    /// The disk failed or was too slow. From now on, everything stays in memory.
    has_failed: bool,
    time_left: Duration,
}

impl Spool {
    pub fn new(folder: PathBuf) -> Self {
        let time_left = limit("HC_SPOOL_DISK_MS", DISK_LIMIT);
        Self { folder, file: None, written: 0, rest: Arc::default(), has_failed: false, time_left }
    }

    /// Returns where the bytes are.
    pub fn add(&mut self, bytes: &[u8]) -> Range<u64> {
        let start = self.length();
        Arc::make_mut(&mut self.rest).extend_from_slice(bytes);
        start..self.length()
    }

    pub fn length(&self) -> u64 {
        self.written + self.rest.len() as u64
    }

    pub fn bytes_in_memory(&self) -> usize {
        self.rest.len()
    }

    /// Moves the bytes to the file if they are too many for the memory. Waits for the disk.
    pub fn settle(&mut self) {
        if self.is_settled() {
            return;
        }
        let written = write(self.file.clone(), &self.folder, &self.rest, self.written);
        self.finish(written);
    }

    /// As [`Self::settle`], but not on this thread, and a slow disk does not hold it up for long.
    pub async fn settle_in_time(&mut self) {
        if self.is_settled() {
            return;
        }
        let begin = Instant::now();
        let (file, folder, rest, start) = (self.file.clone(), self.folder.clone(), self.rest.clone(), self.written);
        let written = timeout(self.time_left, waiting(move || write(file, &folder, &rest, start))).await;
        self.time_left = self.time_left.saturating_sub(begin.elapsed());
        self.finish(written.unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into())));
    }

    fn is_settled(&self) -> bool {
        self.has_failed || self.rest.len() < MEMORY_BYTES
    }

    fn finish(&mut self, written: io::Result<Arc<File>>) {
        match written {
            Ok(file) => {
                self.file = Some(file);
                self.written += mem::take(&mut self.rest).len() as u64;
            }
            Err(error) => {
                eprintln!("The history of a chat stays in memory: {error}");
                self.has_failed = true;
            }
        }
    }

    /// Waits for the disk.
    pub fn read(&self, place: Range<u64>) -> io::Result<Vec<u8>> {
        let place_in_file = place.start.min(self.written)..place.end.min(self.written);
        let mut bytes = vec![0; (place_in_file.end - place_in_file.start) as usize];
        if let Some(file) = &self.file {
            platform::read_exact_at(file, &mut bytes, place_in_file.start)?;
        }
        let in_rest = |position: u64| position.saturating_sub(self.written) as usize;
        bytes.extend_from_slice(&self.rest[in_rest(place.start)..in_rest(place.end)]);
        Ok(bytes)
    }
}

fn write(file: Option<Arc<File>>, folder: &Path, bytes: &[u8], start: u64) -> io::Result<Arc<File>> {
    let file = match file {
        Some(file) => file,
        None => Arc::new(tempfile::tempfile_in(folder)?),
    };
    platform::write_all_at(&file, bytes, start)?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PART: usize = MEMORY_BYTES / 3 * 2;

    fn fill(spool: &mut Spool) -> Vec<Range<u64>> {
        (b'a'..b'g')
            .map(|letter| {
                let place = spool.add(&[letter; PART]);
                spool.settle();
                place
            })
            .collect()
    }

    #[test]
    fn long_content_waits_in_a_file() {
        let mut spool = Spool::new(std::env::temp_dir());
        let places = fill(&mut spool);
        assert!(spool.bytes_in_memory() < MEMORY_BYTES);
        for (place, letter) in places.iter().zip(b'a'..) {
            assert!(spool.read(place.clone()).unwrap() == [letter; PART]);
        }
        // From the last part in the file to the first one in memory.
        let last = spool.add(b"end");
        let across = spool.read(places[5].end - 1..last.end).unwrap();
        assert_eq!(across, b"fend");
    }

    #[test]
    fn without_a_disk_everything_stays_in_memory() {
        let mut spool = Spool::new("/there/is/no/such/folder".into());
        let places = fill(&mut spool);
        assert_eq!(spool.bytes_in_memory(), PART * places.len());
        assert!(spool.read(places[1].clone()).unwrap() == [b'b'; PART]);
    }
}
