//! The lines of an agent since the last checkpoint. They lie on the disk, because a long run prints many megabytes.

use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use super::{Pipe, record_line};

pub struct Transcript {
    path: PathBuf,
    file: File,
    length: u64,
    /// Where each line of the output ends in the file.
    output_ends: VecDeque<u64>,
}

impl Transcript {
    /// Replaces the transcript that a killed keeper left.
    pub fn create(path: PathBuf) -> io::Result<Self> {
        let file = File::create(&path)?;
        Ok(Self {
            path,
            file,
            length: 0,
            output_ends: VecDeque::new(),
        })
    }

    /// Returns the line in the form that the host gets.
    pub fn append(&mut self, pipe: Pipe, line: &str) -> io::Result<String> {
        let line = record_line(pipe, line);
        self.file.write_all(line.as_bytes())?;
        self.length += line.len() as u64;
        if pipe == Pipe::Output {
            self.output_ends.push_back(self.length);
        }
        Ok(line)
    }

    /// Drops the first `lines` lines of the output, and everything before the last of them.
    pub fn forget(&mut self, lines: usize) -> io::Result<()> {
        let Some(last) = lines.checked_sub(1) else {
            return Ok(());
        };
        let end = self.output_ends[last];

        let rest = self.path.with_extension("rest");
        let mut old = File::open(&self.path)?;
        old.seek(SeekFrom::Start(end))?;
        io::copy(&mut old, &mut File::create(&rest)?)?;
        fs::rename(&rest, &self.path)?;

        self.file = OpenOptions::new().append(true).open(&self.path)?;
        self.length -= end;
        self.output_ends.drain(..lines);
        for left in &mut self.output_ends {
            *left -= end;
        }
        Ok(())
    }

    pub fn rename(&mut self, path: PathBuf) -> io::Result<()> {
        fs::rename(&self.path, &path)?;
        self.path = path;
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn output_lines(&self) -> usize {
        self.output_ends.len()
    }
}

impl Drop for Transcript {
    fn drop(&mut self) {
        // What stays is replaced by the next keeper of the session.
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_leaves_only_the_lines_after_it() {
        let path = std::env::temp_dir().join(format!("circus-transcript-{}", std::process::id()));
        let mut transcript = Transcript::create(path.clone()).unwrap();
        for (pipe, line) in [
            (Pipe::Input, "ask"),
            (Pipe::Output, "one"),
            (Pipe::Error, "oops"),
            (Pipe::Output, "two"),
            (Pipe::Input, "more"),
            (Pipe::Output, "three"),
        ] {
            transcript.append(pipe, line).unwrap();
        }

        transcript.forget(0).unwrap();
        transcript.forget(1).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "!oops\n<two\n>more\n<three\n"
        );
        transcript.forget(1).unwrap();
        transcript.append(Pipe::Output, "four").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), ">more\n<three\n<four\n");
        assert_eq!(transcript.output_lines(), 2);

        drop(transcript);
        assert!(!path.exists());
    }
}
