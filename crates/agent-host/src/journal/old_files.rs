//! Removes the journals of former runs, so that they do not fill the disk.

use std::{fs, io, path::Path};

use jiff::civil::DateTime;

/// The time of the start in UTC. The names sort by time.
pub const NAME_FORMAT: &str = "%Y-%m-%dT%H-%M-%S%.3fZ.jsonl";

/// Keeps the newest journals that together have at most `limit` bytes. The last run always stays: the reason for a
/// restart is there.
pub fn remove_old_files(folder: &Path, limit: u64) -> io::Result<()> {
    let mut journals = Vec::new();
    for file in fs::read_dir(folder)? {
        let file = file?;
        let name = file.file_name();
        // The user chooses the folder, so it can have other files.
        let is_journal = name
            .to_str()
            .is_some_and(|name| DateTime::strptime(NAME_FORMAT, name).is_ok());
        if is_journal {
            journals.push((name, file.metadata()?.len()));
        }
    }
    journals.sort_unstable_by(|(a, _), (b, _)| b.cmp(a));

    let mut kept = 0;
    for (index, (name, size)) in journals.iter().enumerate() {
        kept += size;
        if index > 0 && kept > limit {
            fs::remove_file(folder.join(name))?;
        }
    }
    Ok(())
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
        let mut names: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .map(|file| file.unwrap().file_name().into_string().unwrap())
            .collect();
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
        assert_eq!(
            names(&folder),
            [
                "2026-01-03T00-00-00.000Z.jsonl",
                "2026-01-04T00-00-00.000Z.jsonl"
            ]
        );
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn last_run_and_the_files_of_others_stay() {
        let folder = folder_with(
            "others",
            &[
                ("2026-01-01T00-00-00.000Z.jsonl", 10),
                ("2026-01-02T00-00-00.000Z.jsonl", 500),
                ("mine.jsonl", 500),
            ],
        );
        remove_old_files(&folder, 100).unwrap();
        assert_eq!(
            names(&folder),
            ["2026-01-02T00-00-00.000Z.jsonl", "mine.jsonl"]
        );
        fs::remove_dir_all(folder).unwrap();
    }
}
