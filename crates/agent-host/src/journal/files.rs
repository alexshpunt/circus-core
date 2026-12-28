//! The files of the journal. The oldest ones go away, so that they do not fill the disk.

use std::{
    fs::{self, File},
    io,
    path::Path,
    sync::Arc,
};

use jiff::{Timestamp, ToSpan, civil::DateTime};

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
    /// `last` is the time of the file before this one. The clock can go back, but the names must not.
    pub fn create(folder: &Path, start: Position, last: Option<Timestamp>) -> io::Result<Self> {
        let next_after = |time: Timestamp| time.saturating_add(1.millisecond()).map_err(io::Error::other);
        let mut time = Timestamp::now();
        if let Some(last) = last {
            time = time.max(next_after(last)?);
        }
        loop {
            match File::options().read(true).write(true).create_new(true).open(folder.join(name_of(time))) {
                Ok(file) => return Ok(Self { file: Arc::new(file), time, start, marks: Vec::new() }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => time = next_after(time)?,
                Err(error) => return Err(error),
            }
        }
    }

    pub fn name(&self) -> String {
        name_of(self.time)
    }
}

fn name_of(time: Timestamp) -> String {
    time.strftime(NAME_FORMAT).to_string()
}

/// Keeps the newest files that together have at most `limit` bytes, and the last one in any case: the reason for a
/// restart is there. Returns the name of the oldest one that stays.
pub fn remove_old_files(folder: &Path, limit: u64) -> io::Result<Option<String>> {
    let mut journals = Vec::new();
    for file in fs::read_dir(folder)? {
        let file = file?;
        // The user chooses the folder, so it can have other files.
        let name = file.file_name().into_string().ok();
        if let Some(name) = name.filter(|name| DateTime::strptime(NAME_FORMAT, name).is_ok()) {
            journals.push((name, file.metadata()?.len()));
        }
    }
    journals.sort_unstable_by(|(a, _), (b, _)| b.cmp(a));

    let mut kept = 0;
    let mut oldest = None;
    for (name, size) in journals {
        kept += size;
        if oldest.is_some() && kept > limit {
            fs::remove_file(folder.join(name))?;
        } else {
            oldest = Some(name);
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
