//! The lines that a keeper sends to the host. An answer of Pi with all stored entries can have hundreds of megabytes in
//! one line, so its entries go to a [`Spool`] while they come in.

use std::{io, mem, ops::Range, path::PathBuf};

use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

use super::Pipe;
use crate::{
    entries::Spooled,
    spool::{MEMORY_BYTES, Spool},
    waiting::waiting,
};

/// The list of entries begins in the first bytes of an answer.
const HEAD_BYTES: usize = 4096;
const LIST: &[u8] = br#""data":{"entries":["#;

pub struct Incoming<R> {
    source: R,
    /// For the files of the spools.
    folder: PathBuf,
}

pub struct Line {
    pub text: String,
    /// The entries of a long answer to `get_entries`. The text has an empty list in their place.
    pub entries: Option<Spooled>,
}

impl<R: AsyncBufRead + Unpin> Incoming<R> {
    pub fn new(source: R, folder: PathBuf) -> Self {
        Self { source, folder }
    }

    pub async fn next(&mut self) -> io::Result<Option<Line>> {
        let mut line = Vec::new();
        let mut is_long = false;
        loop {
            let has_ended = self.read_part(&mut line).await?;
            if has_ended && line.is_empty() {
                return Ok(None);
            }
            if line.ends_with(b"\n") || has_ended {
                return Ok(Some(Line { text: text_of(line)?, entries: None }));
            }
            if !is_long && line.len() >= MEMORY_BYTES {
                is_long = true;
                if let Some(start) = list_start(&line) {
                    return self.spool_list(line, start).await.map(Some);
                }
            }
        }
    }

    /// Adds what is there of the line. Returns whether nothing comes any more.
    async fn read_part(&mut self, line: &mut Vec<u8>) -> io::Result<bool> {
        let bytes = self.source.fill_buf().await?;
        let end = bytes.iter().position(|byte| *byte == b'\n').map_or(bytes.len(), |end| end + 1);
        line.extend_from_slice(&bytes[..end]);
        let has_ended = bytes.is_empty();
        self.source.consume(end);
        Ok(has_ended)
    }

    /// Reads the rest of a line whose list of entries begins at `start`.
    async fn spool_list(&mut self, mut line: Vec<u8>, start: usize) -> io::Result<Line> {
        let mut spool = Spool::new(self.folder.clone());
        let mut list = List::default();
        let mut part = line.split_off(start);
        let mut has_ended = false;
        loop {
            if let Some(end) = list.read(&part) {
                spool.add(&part[..end]);
                line.extend_from_slice(&part[end..]);
                break;
            }
            if has_ended {
                // Without the end of the list the line is no JSON, and it gets no other treatment than such a line.
                return Ok(Line { text: text_of(line)?, entries: None });
            }
            spool.add(&part);
            spool.settle_in_time().await;
            part.clear();
            has_ended = self.read_part(&mut part).await? || part.ends_with(b"\n");
        }
        while !line.ends_with(b"\n") && !self.read_part(&mut line).await? {}
        let entries = waiting(move || Spooled::new(spool, list.places)).await.map_err(io::Error::other)?;
        Ok(Line { text: text_of(line)?, entries: Some(entries) })
    }
}

/// Finds the first byte after `[` in an answer of Pi to `get_entries`. Pi writes the list after everything else that
/// matters here.
fn list_start(line: &[u8]) -> Option<usize> {
    let head = &line[..line.len().min(HEAD_BYTES)];
    let start = head.windows(LIST.len()).position(|bytes| bytes == LIST)? + LIST.len();
    let json = head[..start].strip_prefix(&[Pipe::Output.mark() as u8])?;
    // The same words can be deeper in another record.
    let answer: Value = serde_json::from_slice(&[json, b"]}}"].concat()).ok()?;
    let is_list = answer["type"] == "response"
        && answer["command"] == "get_entries"
        && answer["success"] == true
        && answer["data"]["entries"].is_array();
    is_list.then_some(start)
}

fn text_of(mut line: Vec<u8>) -> io::Result<String> {
    for end in [b'\n', b'\r'] {
        line.pop_if(|last| *last == end);
    }
    String::from_utf8(line).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// Finds the items of a JSON list in its text, which comes in parts.
#[derive(Default)]
struct List {
    /// The items until now.
    places: Vec<Range<u64>>,
    /// Where the present item begins.
    start: Option<u64>,
    /// How many bytes came before this part.
    position: u64,
    depth: usize,
    is_in_text: bool,
    is_escaped: bool,
}

impl List {
    /// Returns the place of the end of the list in this part, if it is there.
    fn read(&mut self, part: &[u8]) -> Option<usize> {
        for (index, &byte) in part.iter().enumerate() {
            if self.is_in_text {
                let was_escaped = mem::take(&mut self.is_escaped);
                match byte {
                    b'\\' => self.is_escaped = !was_escaped,
                    b'"' => self.is_in_text = was_escaped,
                    _ => {}
                }
                continue;
            }
            let position = self.position + index as u64;
            match byte {
                b',' | b']' if self.depth == 0 => {
                    self.places.extend(self.start.take().map(|start| start..position));
                    if byte == b']' {
                        return Some(index);
                    }
                    continue;
                }
                b' ' | b'\t' if self.start.is_none() => continue,
                b'"' => self.is_in_text = true,
                b'{' | b'[' => self.depth += 1,
                b'}' | b']' => self.depth = self.depth.saturating_sub(1),
                _ => {}
            }
            self.start.get_or_insert(position);
        }
        self.position += part.len() as u64;
        None
    }
}

#[cfg(test)]
mod tests {
    use std::env::temp_dir;

    use serde_json::json;
    use tokio::io::BufReader;

    use super::*;
    use crate::{entries::Entries, json_line};

    /// Reads all lines with a small buffer, so that the parts end at many places.
    async fn read(lines: &[String]) -> Vec<Line> {
        let text = lines.concat();
        let mut incoming = Incoming::new(BufReader::with_capacity(61, text.as_bytes()), temp_dir());
        let mut read = Vec::new();
        while let Some(line) = incoming.next().await.unwrap() {
            read.push(line);
        }
        read
    }

    fn answer(command: &str, entries: &[Value]) -> Value {
        json!({
            "id": "c-1",
            "type": "response",
            "command": command,
            "success": true,
            "data": { "entries": entries, "leafId": "e9" },
        })
    }

    #[tokio::test]
    async fn entries_of_a_long_answer_are_not_in_its_line() {
        let entries: Vec<_> = (0..30)
            .map(|number| {
                let text = r#"]},{"\ [ ю "#.repeat(number * 1000);
                json!({ "id": format!("e{number}"), "message": { "role": "user", "content": [{ "text": text }] } })
            })
            .chain([json!("text"), json!(5), json!([]), json!({ "id": "last" })])
            .collect();
        let long = answer("get_entries", &entries);
        let lines = read(&[format!("<{long}\n"), "<{}\n".to_owned()]).await;

        let [first, second]: [Line; 2] = lines.try_into().ok().unwrap();
        assert_eq!(json_line::parse(&first.text[1..]).unwrap(), answer("get_entries", &[]));
        assert_eq!((second.text.as_str(), second.entries.is_none()), ("<{}", true));
        let spooled = Entries::Spooled(first.entries.unwrap());
        assert!(spooled.iter().map(|entry| entry.unwrap().into_owned()).eq(entries.iter().cloned()));
        assert_eq!(spooled.last_id(), Some("last"));
    }

    #[tokio::test]
    async fn other_lines_stay_whole() {
        let long = "x".repeat(MEMORY_BYTES);
        let entries = [json!({ "id": "e1", "text": long })];
        let nested = json!({ "type": "event", "answer": answer("get_entries", &entries) });
        let lines = [
            format!("<{}\n", answer("get_entries", &entries[..0])),
            format!("<{}\n", answer("get_messages", &entries)),
            format!("<{nested}\n"),
            format!(">{}\r\n", answer("get_entries", &entries)),
            "!last".to_owned(),
        ];
        let read = read(&lines).await;
        assert_eq!(read.len(), lines.len());
        for (read, line) in read.iter().zip(&lines) {
            assert!(read.text == line.trim_end() && read.entries.is_none());
        }
    }

    #[tokio::test]
    async fn answer_that_breaks_off_is_no_json() {
        let whole = format!("<{}", answer("get_entries", &[json!("x".repeat(2 * MEMORY_BYTES))]));
        let lines = read(&[whole[..whole.len() - 100].to_owned()]).await;
        assert_eq!(lines.len(), 1);
        assert!(json_line::parse(&lines[0].text[1..]).is_err());
    }
}
