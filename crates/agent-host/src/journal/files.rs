//! The files of the journal. The oldest ones go away, so that they do not fill the disk.

use std::{
    cmp::Reverse,
    fs::{self, File},
    io,
    path::Path,
    sync::Arc,
};

use jiff::{Timestamp, ToSpan, civil::DateTime, tz::TimeZone};

use super::lines::Position;

/// The time of the start in UTC. The names sort by time.
const NAME_FORMAT: &str = "%Y-%m-%dT%H-%M-%S%.3fZ.jsonl";

/// One file of a run.
pub struct Segment {
    pub file: Arc<File>,
    /// Its name.
    pub time: Timestamp,
    /// The last line before the file.
    pub start: Position,
    /// About one mark for `LINES_PER_MARK` lines, in order.
    pub marks: Vec<Position>,
}

impl Segment {
    /// The clock can go back, but the names of new files must not: the oldest ones go away.
    pub fn create(folder: &Path, start: Position) -> io::Result<Self> {
        loop {
            let newest = journals(folder)?.into_iter().map(|(time, _)| time).max();
            let next = newest.map(|time| time.checked_add(1.millisecond())).transpose().map_err(io::Error::other)?;
            let time = next.map_or_else(Timestamp::now, |next| next.max(Timestamp::now()));
            match File::options().read(true).write(true).create_new(true).open(folder.join(name_of(time))) {
                Ok(file) => return Ok(Self { file: Arc::new(file), time, start, marks: Vec::new() }),
                // Another host was faster.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
    }

    pub fn name(&self) -> String {
        name_of(self.time)
    }
}

/// The time and the size of each file in the folder. The user chooses the folder, so it can have other files.
fn journals(folder: &Path) -> io::Result<Vec<(Timestamp, u64)>> {
    let mut journals = Vec::new();
    for file in fs::read_dir(folder)? {
        let file = file?;
        let time = file.file_name().to_str().and_then(|name| DateTime::strptime(NAME_FORMAT, name).ok());
        if let Some(time) = time.and_then(|time| time.to_zoned(TimeZone::UTC).ok()) {
            journals.push((time.timestamp(), file.metadata()?.len()));
        }
    }
    Ok(journals)
}

fn name_of(time: Timestamp) -> String {
    time.strftime(NAME_FORMAT).to_string()
}

/// Keeps the newest files that together have at most `limit` bytes, and the last one in any case: the reason for a
/// restart is there. Returns the time of the oldest one that stays.
pub fn remove_old_files(folder: &Path, limit: u64) -> io::Result<Option<Timestamp>> {
    let mut journals = journals(folder)?;
    journals.sort_unstable_by_key(|(time, _)| Reverse(*time));

    let mut kept = 0;
    let mut oldest = None;
    for (time, size) in journals {
        kept += size;
        if oldest.is_some() && kept > limit {
            fs::remove_file(folder.join(name_of(time)))?;
        } else {
            oldest = Some(time);
        }
    }
    Ok(oldest)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn folder_with(name: &str, files: &[(&str, usize)]) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("circus-{name}-{}", uuid::Uuid::now_v7()));
        fs::create_dir(&folder).unwrap();
        for (file, size) in files {
            fs::write(folder.join(file), vec![b' '; *size]).unwrap();
        }
        folder
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<_> =
            fs::read_dir(folder).unwrap().map(|file| file.unwrap().file_name().into_string().unwrap()).collect();
        names.sort_unstable();
        names
    }

    #[test]
    fn newest_journals_stay_within_the_limit() {
        let folder = folder_with(
            "limit",
            &[
                ("2026-01-01T00-00-00.000Z.jsonl", 1),
                ("2026-01-02T00-00-00.000Z.jsonl", 60),
                ("2026-01-03T00-00-00.000Z.jsonl", 50),
                ("2026-01-04T00-00-00.000Z.jsonl", 40),
            ],
        );
        remove_old_files(&folder, 100).unwrap();
        assert_eq!(names(&folder), ["2026-01-03T00-00-00.000Z.jsonl", "2026-01-04T00-00-00.000Z.jsonl"]);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn new_file_is_the_newest_after_the_clock_went_back() {
        let folder = folder_with("clock", &[("2999-01-01T00-00-00.000Z.jsonl", 500)]);
        let segment = Segment::create(&folder, Position::default()).unwrap();
        assert_eq!(segment.name(), "2999-01-01T00-00-00.001Z.jsonl");
        assert_eq!(remove_old_files(&folder, 100).unwrap(), Some(segment.time));
        assert_eq!(names(&folder), [segment.name()]);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn last_run_and_the_files_of_others_stay() {
        let folder = folder_with(
            "others",
            &[("2026-01-01T00-00-00.000Z.jsonl", 10), ("2026-01-02T00-00-00.000Z.jsonl", 500), ("mine.jsonl", 500)],
        );
        remove_old_files(&folder, 100).unwrap();
        assert_eq!(names(&folder), ["2026-01-02T00-00-00.000Z.jsonl", "mine.jsonl"]);
        fs::remove_dir_all(folder).unwrap();
    }
}
