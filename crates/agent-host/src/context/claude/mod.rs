//! Claude Code writes each request to the model into the transcript of the session, since version 2.1.300. The records are
//! not documented, so a transcript without them, or with one that does not fit, gives no report.

mod parts;
mod transcript;

use std::{
    env, fs,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    thread,
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result};
use uuid::Uuid;

use self::transcript::Found;
use super::Report;

/// A transcript only grows, and the context is at its end. So the host reads this much of the end first, and more only if
/// a part of the request is not there.
const WINDOWS: [u64; 2] = [16 << 20, 256 << 20];
/// Claude Code writes an answer a moment after it told the new total, and the window asks right after that.
const ANSWER_LIMIT: Duration = Duration::from_secs(1);
const LOOK_AGAIN: Duration = Duration::from_millis(200);

/// Where Claude Code keeps the transcripts. The agent gets the environment of the host.
pub fn projects_folder() -> PathBuf {
    let own = env::var_os("CLAUDE_CONFIG_DIR").filter(|folder| !folder.is_empty()).map(PathBuf::from);
    own.unwrap_or_else(|| env::home_dir().unwrap_or_default().join(".claude")).join("projects")
}

pub fn read(projects: &Path, session: &str) -> Result<Option<Report>> {
    let Some(path) = find(projects, session)? else {
        return Ok(None);
    };
    let mut waited = Duration::ZERO;
    loop {
        let found = read_end(&path, &WINDOWS)?;
        if !matches!(&found, Found::Request(request) if !request.is_last_answer) || waited >= ANSWER_LIMIT {
            return Ok(match found {
                Found::Request(request) if !is_rewound(&path, request.asked_at) => Some(parts::report(*request)),
                _ => None,
            });
        }
        thread::sleep(LOOK_AGAIN);
        waited += LOOK_AGAIN;
    }
}

/// Claude Code names the folder of a project after its path, but a session can move. So the name of the file decides.
fn find(projects: &Path, session: &str) -> Result<Option<PathBuf>> {
    // Anything else could name a file outside.
    if Uuid::try_parse(session).is_err() {
        return Ok(None);
    }
    let Ok(folders) = fs::read_dir(projects) else {
        return Ok(None);
    };
    let mut newest: Option<(SystemTime, PathBuf)> = None;
    for folder in folders {
        let folder = folder.with_context(|| format!("read {}", projects.display()))?;
        let path = folder.path().join(format!("{session}.jsonl"));
        let Ok(changed) = fs::metadata(&path).and_then(|about| about.modified()) else {
            continue;
        };
        if newest.as_ref().is_none_or(|(time, _)| *time < changed) {
            newest = Some((changed, path));
        }
    }
    Ok(newest.map(|(_, path)| path))
}

fn read_end(path: &Path, windows: &[u64]) -> Result<Found> {
    let context = || format!("read {}", path.display());
    let mut file = File::open(path).with_context(context)?;
    let length = file.metadata().with_context(context)?.len();
    for window in windows {
        let start = length.saturating_sub(*window);
        file.seek(SeekFrom::Start(start)).with_context(context)?;
        let mut bytes = Vec::new();
        file.by_ref().take(length - start).read_to_end(&mut bytes).with_context(context)?;
        let found = transcript::last_request(&bytes, start == 0);
        if start == 0 || !matches!(found, Found::Incomplete) {
            return Ok(found);
        }
    }
    Ok(Found::Incomplete)
}

/// After a rewind, the adapter keeps the new end of the conversation in a file until the next message. The transcript
/// still ends with the request from before.
fn is_rewound(transcript: &Path, asked_at: Option<SystemTime>) -> bool {
    let point = transcript.with_extension("").join("rewind.json");
    let rewound_at = fs::metadata(point).and_then(|about| about.modified());
    rewound_at.is_ok_and(|rewound_at| asked_at.is_none_or(|asked_at| asked_at < rewound_at))
}

#[cfg(test)]
mod tests;
