//! Voice messages. Pi knows only text and pictures, so its message names the file of the recording, and an extension
//! in Pi gives the sound to the model. That extension says so through the bridge.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::convert::text_block;

/// The bridge tells the host in a status line, because an extension of Pi has no other way out that is not stored.
const STATUS: &str = "circus:voice";
/// Extensions look for this line in the messages of the user, so its form is a part of their API.
const BEFORE_PATH: &str = "<voice-message path=\"";
const AFTER_PATH: &str = "\"/>";
const FORMAT: &str = "audio/wav";

/// Whether voice messages can go to this Pi now, if this request of an extension tells it.
pub fn declared(request: &Value) -> Option<bool> {
    if request["method"] != "setStatus" || request["statusKey"] != STATUS {
        return None;
    }
    let voice: Value = serde_json::from_str(request["statusText"].as_str().unwrap_or("null")).unwrap_or_default();
    Some(voice["message"] == true)
}

/// Where the recordings stay as files. The conversation names them, so they stay as long as it does.
#[derive(Clone, Debug)]
pub struct Recordings(PathBuf);

impl Recordings {
    pub fn new(folder: PathBuf) -> Self {
        Self(folder)
    }

    /// Returns the line that stands for this audio block in a message of Pi.
    pub fn keep(&self, block: &Value) -> Result<String, String> {
        let format = block["mimeType"].as_str().unwrap_or_default();
        if format != FORMAT {
            return Err(format!("A voice message must be {FORMAT}, not {format}"));
        }
        let sound = STANDARD
            .decode(block["data"].as_str().unwrap_or_default())
            .map_err(|error| format!("The recording is damaged: {error}"))?;
        let path = self.write(&sound).map_err(|error| format!("Cannot keep the recording: {error}"))?;
        Ok(format!("{BEFORE_PATH}{}{AFTER_PATH}", path.display()))
    }

    /// Returns the path of the new file.
    pub fn write(&self, sound: &[u8]) -> io::Result<PathBuf> {
        let path = self.0.join(format!("{}.wav", Uuid::now_v7()));
        fs::create_dir_all(&self.0)?;
        fs::write(&path, sound)?;
        Ok(path)
    }

    /// Removes the recording and its words. Another file stays: a message can name any file.
    pub fn remove(&self, recording: &Path) -> io::Result<()> {
        if recording.parent() != Some(&self.0) {
            return Ok(());
        }
        for path in [recording.with_extension("txt"), recording.to_owned()] {
            match fs::remove_file(path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        Ok(())
    }

    /// Puts the words into a file next to the recording. The bridge gives them to a model that does not hear.
    pub fn write_words(&self, recording: &Path, words: &str) -> io::Result<()> {
        if recording.parent() != Some(&self.0) || !recording.is_file() {
            return Ok(());
        }
        fs::write(recording.with_extension("txt"), words)
    }
}

/// The text of a user message, with a link to the file in the place of each line about a recording.
pub fn to_blocks(text: &str) -> Vec<Value> {
    if !text.contains(BEFORE_PATH) {
        return vec![text_block(text)];
    }
    let mut blocks = Vec::new();
    let mut words = Vec::new();
    for line in text.split('\n') {
        match line.strip_prefix(BEFORE_PATH).and_then(|rest| rest.strip_suffix(AFTER_PATH)) {
            Some(path) => {
                push_words(&mut blocks, &mut words);
                blocks.push(json!({
                    "type": "resource_link",
                    "uri": format!("file://{path}"),
                    "name": "Voice message",
                    "mimeType": FORMAT,
                }));
            }
            None => words.push(line),
        }
    }
    push_words(&mut blocks, &mut words);
    blocks
}

fn push_words(blocks: &mut Vec<Value>, words: &mut Vec<&str>) {
    if !words.is_empty() {
        blocks.push(text_block(&words.join("\n")));
        words.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_shows_its_recordings_between_its_words() {
        let blocks = to_blocks("Listen:\n<voice-message path=\"/tmp/my notes/a.wav\"/>\nand\nanswer");
        assert_eq!(blocks[0], text_block("Listen:"));
        assert_eq!(blocks[1]["uri"], "file:///tmp/my notes/a.wav");
        assert_eq!(blocks[2], text_block("and\nanswer"));
        assert_eq!(to_blocks("Only words\n"), [text_block("Only words\n")]);
    }

    #[test]
    fn only_the_bridge_tells_whether_pi_takes_voice() {
        let status = |key: &str, text: Value| json!({ "method": "setStatus", "statusKey": key, "statusText": text });
        assert_eq!(declared(&status(STATUS, "{\"message\":true}".into())), Some(true));
        assert_eq!(declared(&status(STATUS, Value::Null)), Some(false));
        assert_eq!(declared(&status("branch", "main".into())), None);
    }
}
