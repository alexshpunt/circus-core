//! Finds the last request of the main conversation in the rows of a transcript and puts its messages together.
//!
//! An `api-request` names its messages by their hashes: the first `keep` ones of the request `base`, and then `tail`. An
//! `api-request-blob` has a message that is no row of its own. All others are rows of the conversation.

use std::{
    collections::{HashMap, HashSet},
    str,
    time::{Duration, SystemTime},
};

use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::json_line;

pub enum Found {
    Request(Box<Request>),
    /// The last request is not what the model gets next, such as after a compaction, or there is none.
    Nothing,
    /// Something is missing. It can be before the part of the transcript that was read.
    Incomplete,
}

/// What the model got, and what it answered.
pub struct Request {
    pub system: Vec<Value>,
    pub tools: Vec<Value>,
    pub messages: Vec<Message>,
    /// The tokens of the request and of its answer. `None` without an answer.
    pub used: Option<u64>,
    /// The rows that tell where a text of the request comes from.
    pub attachments: Vec<Value>,
    pub asked_at: Option<SystemTime>,
    /// Claude Code wrote no newer request that waits for its answer.
    pub is_last_answer: bool,
}

/// What the last request had besides the conversation.
#[derive(Default)]
pub struct Shape {
    pub system: Vec<Value>,
    pub tools: Vec<Value>,
    pub attachments: Vec<Value>,
    pub since: Option<Timestamp>,
}

#[derive(Clone)]
pub struct Message {
    pub role: String,
    pub content: Vec<Value>,
    pub is_summary: bool,
    /// The tokens of the thinking. Its text is hidden.
    pub thinking: Option<u64>,
}

/// The fields of all rows that are important here.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    #[serde(rename = "type")]
    kind: String,
    subtype: Option<String>,
    id: Option<String>,
    timestamp: Option<Timestamp>,
    query_source: Option<String>,
    base: Option<String>,
    #[serde(default)]
    keep: usize,
    #[serde(default)]
    tail: Vec<String>,
    shape_hash: Option<String>,
    /// Of a blob.
    hash: Option<String>,
    request_ref: Option<String>,
    #[serde(default)]
    is_sidechain: bool,
}

/// The rows by what they are for. Each number is the place of a line.
#[derive(Default)]
struct Rows<'a> {
    lines: Vec<&'a str>,
    requests: HashMap<String, (usize, Row)>,
    /// The requests of the main conversation in their order.
    main: Vec<String>,
    blobs: HashMap<String, usize>,
    shapes: HashMap<String, usize>,
    talk: Vec<usize>,
    /// By the request.
    answers: HashMap<String, Vec<usize>>,
    attachments: Vec<usize>,
    compacted_at: Option<usize>,
}

/// `is_whole`: the bytes begin where the transcript begins.
pub fn last_request(bytes: &[u8], is_whole: bool) -> Found {
    let rows = Rows::sort(bytes, is_whole);
    let Some(last) = rows.main.last() else {
        return if is_whole { Found::Nothing } else { Found::Incomplete };
    };
    let (place, newest) = &rows.requests[last];
    if rows.compacted_at.is_some_and(|compacted_at| compacted_at > *place) {
        return Found::Nothing;
    }
    // The total belongs to an answer. While the model works on the next one, the request before it is the last known.
    let answer = rows.answer_to(last);
    let is_last_answer = answer.is_some();
    let (chosen, answer) = match (answer, &newest.base) {
        (Some(answer), _) => (last, Some(answer)),
        (None, Some(base)) => match rows.answer_to(base) {
            Some(answer) => (base, Some(answer)),
            None => (last, None),
        },
        (None, None) => (last, None),
    };
    let request = rows.request(chosen, answer, is_whole).map(|request| Request {
        asked_at: newest.timestamp.and_then(system_time),
        is_last_answer,
        ..request
    });
    request.map_or(Found::Incomplete, |request| Found::Request(Box::new(request)))
}

/// `None` if something can be before the part of the transcript that was read. A request without a known shape has an
/// empty one.
pub fn last_shape(bytes: &[u8], is_whole: bool) -> Option<Shape> {
    let rows = Rows::sort(bytes, is_whole);
    let Some(last) = rows.main.last() else {
        return is_whole.then(Shape::default);
    };
    let (place, request) = &rows.requests[last];
    // Claude Code writes everything again after a compaction.
    let compacted_at = rows.compacted_at.filter(|compacted_at| compacted_at < place);
    let shape = request.shape_hash.as_ref().and_then(|hash| rows.shapes.get(hash));
    if !is_whole && (compacted_at.is_none() || shape.is_none()) {
        return None;
    }
    let row = shape.and_then(|place| rows.value(*place)).unwrap_or_default();
    let is_current = |attachment: &&usize| *attachment < place && compacted_at.is_none_or(|start| start < **attachment);
    Some(Shape {
        system: blocks(row["shape"]["system"].clone()),
        tools: blocks(row["shape"]["tools"].clone()),
        attachments: rows.attachments.iter().filter(is_current).filter_map(|place| rows.value(*place)).collect(),
        since: row["timestamp"].as_str().and_then(|time| time.parse().ok()),
    })
}

impl<'a> Rows<'a> {
    fn sort(bytes: &'a [u8], is_whole: bool) -> Self {
        let mut rows = Self::default();
        // The first line of a part can be the end of a row. The last one can be a row that Claude Code writes just now.
        for line in bytes.split(|byte| *byte == b'\n').skip(usize::from(!is_whole)) {
            let Some((line, row)) = str::from_utf8(line).ok().and_then(|line| {
                let row = json_line::parse_as::<Row>(line).ok()?;
                Some((line, row))
            }) else {
                continue;
            };
            let place = rows.lines.len();
            rows.lines.push(line);
            rows.add(place, row);
        }
        rows
    }

    fn add(&mut self, place: usize, row: Row) {
        match row.kind.as_str() {
            "api-request" => {
                let Some(id) = row.id.clone() else { return };
                let source = row.query_source.as_deref().unwrap_or_default();
                // The others are for helpers, titles and the like.
                if source == "sdk" || source.starts_with("repl_main_thread") {
                    self.main.push(id.clone());
                }
                self.requests.insert(id, (place, row));
            }
            "api-request-blob" => self.blobs.extend(row.hash.map(|hash| (hash, place))),
            "api-request-shape" => self.shapes.extend(row.shape_hash.map(|hash| (hash, place))),
            "attachment" => self.attachments.push(place),
            "user" | "assistant" if !row.is_sidechain => {
                self.talk.push(place);
                if let Some(request) = row.request_ref {
                    self.answers.entry(request).or_default().push(place);
                }
            }
            "system" if row.subtype.as_deref() == Some("compact_boundary") => self.compacted_at = Some(place),
            _ => {}
        }
    }

    fn value(&self, place: usize) -> Option<Value> {
        json_line::parse(self.lines[place]).ok()
    }

    /// The answer with its tokens. A failed request has none.
    fn answer_to(&self, request: &str) -> Option<(Message, u64)> {
        let mut answer: Option<(Value, Message)> = None;
        for place in self.answers.get(request)? {
            let row = self.value(*place)?;
            let Message { role, content, thinking, .. } = message_of(&row)?;
            let id = &row["message"]["id"];
            match &mut answer {
                Some((known, message)) if known == id => message.content.extend(content),
                // Claude Code tried again.
                _ => answer = Some((id.clone(), Message { role, content, is_summary: false, thinking })),
            }
            // Only the last row of an answer has to have the whole count.
            if let Some((_, message)) = &mut answer {
                message.thinking = thinking.or(message.thinking);
            }
        }
        let usage = self.value(*self.answers[request].last()?)?["message"]["usage"].take();
        let counts = ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens", "output_tokens"];
        let used: u64 = counts.iter().filter_map(|name| usage[*name].as_u64()).sum();
        let (_, message) = answer?;
        (used > 0).then_some((message, used))
    }

    fn request(&self, id: &str, answer: Option<(Message, u64)>, is_whole: bool) -> Option<Request> {
        let (hashes, first) = self.hashes(id)?;
        // The rows that name the first texts come before the first request.
        let has_start = is_whole || self.requests.values().any(|(place, _)| *place < first);
        if !has_start {
            return None;
        }
        let (place, row) = &self.requests[id];
        let mut shape = self.value(*self.shapes.get(row.shape_hash.as_ref()?)?)?["shape"].take();
        let mut messages = self.messages(&hashes)?;
        let (answer, used) = answer.unzip();
        messages.extend(answer);
        let attachments = self.attachments.iter().take_while(|attachment| *attachment < place);
        Some(Request {
            system: blocks(shape["system"].take()),
            tools: blocks(shape["tools"].take()),
            messages,
            used,
            attachments: attachments.filter_map(|place| self.value(*place)).collect(),
            asked_at: None,
            is_last_answer: false,
        })
    }

    /// The messages of a request, and the place of the first request that has some of them.
    fn hashes(&self, id: &str) -> Option<(Vec<&str>, usize)> {
        let mut chain = vec![self.requests.get(id)?];
        while let Some(base) = &chain[chain.len() - 1].1.base {
            // A damaged transcript must not lead in a circle.
            let earlier = self.requests.get(base).filter(|(place, _)| *place < chain[chain.len() - 1].0)?;
            chain.push(earlier);
        }
        let first = chain[chain.len() - 1].0;
        let mut hashes: Vec<&str> = Vec::new();
        for (_, row) in chain.into_iter().rev() {
            if row.keep > hashes.len() {
                return None;
            }
            hashes.truncate(row.keep);
            hashes.extend(row.tail.iter().map(String::as_str));
        }
        Some((hashes, first))
    }

    fn messages(&self, hashes: &[&str]) -> Option<Vec<Message>> {
        let wanted: HashSet<&str> = hashes.iter().copied().filter(|hash| !self.blobs.contains_key(*hash)).collect();
        let rows = self.rows_with(&wanted);
        let find = |hash: &&str| match self.blobs.get(*hash) {
            Some(place) => message_of(&self.value(*place)?),
            // The same message can be there twice, such as a short word of the user.
            None => rows.get(*hash).cloned(),
        };
        hashes.iter().map(find).collect()
    }

    /// Finds the messages that are rows. Claude Code writes a row for each block of an answer and for each result, and it
    /// sends the ones that belong together as one message.
    fn rows_with(&self, wanted: &HashSet<&str>) -> HashMap<String, Message> {
        let mut found = HashMap::new();
        let mut answer = Joined::default();
        let mut words: Vec<Vec<Value>> = Vec::new();
        for place in &self.talk {
            if found.len() == wanted.len() {
                break;
            }
            let Some(row) = self.value(*place) else { continue };
            let Some(message) = message_of(&row) else { continue };
            let mut keep = |hash: String, message: Message| {
                if wanted.contains(hash.as_str()) {
                    found.insert(hash, message);
                }
            };
            if message.role == "assistant" {
                let id = &row["message"]["id"];
                if *id != answer.id {
                    answer = Joined { id: id.clone(), ..Joined::default() };
                    words.clear();
                }
                answer.content.extend(message.content);
                answer.thinking = message.thinking.or(answer.thinking);
                let content = answer.content.clone();
                keep(hash_of("assistant", &content), Message { content, thinking: answer.thinking, ..message });
                continue;
            }
            // The text as it stands in the row: Claude Code can send it without a block around it.
            keep(
                hash_of(&message.role, &row["message"]["content"]),
                Message { content: message.content.clone(), ..message },
            );
            words.push(blocks(row["message"]["content"].clone()));
            for start in (words.len().saturating_sub(MAX_JOINED)..words.len()).rev() {
                let content = words[start..].concat();
                let hash = hash_of("user", &content);
                keep(hash, Message { role: "user".to_owned(), content, is_summary: false, thinking: None });
            }
        }
        found
    }
}

/// So many results of calls at the same time can become one message.
const MAX_JOINED: usize = 64;

#[derive(Default)]
struct Joined {
    id: Value,
    content: Vec<Value>,
    thinking: Option<u64>,
}

fn system_time(time: Timestamp) -> Option<SystemTime> {
    let since = u64::try_from(time.as_millisecond()).ok()?;
    Some(SystemTime::UNIX_EPOCH + Duration::from_millis(since))
}

fn message_of(row: &Value) -> Option<Message> {
    let message = &row["message"];
    Some(Message {
        role: message["role"].as_str()?.to_owned(),
        content: blocks(message["content"].clone()),
        is_summary: row["isCompactSummary"] == true,
        thinking: message["usage"]["output_tokens_details"]["thinking_tokens"].as_u64(),
    })
}

fn blocks(content: Value) -> Vec<Value> {
    match content {
        Value::Array(blocks) => blocks,
        Value::String(text) => vec![json!({ "type": "text", "text": text })],
        _ => Vec::new(),
    }
}

/// The hash that Claude Code gives a message: the SHA-256 of its JSON with sorted fields.
pub fn hash_of(role: &str, content: &(impl serde::Serialize + ?Sized)) -> String {
    let mut message = json!({ "content": content, "role": role });
    message.sort_all_objects();
    format!("{:x}", Sha256::digest(message.to_string()))
}
