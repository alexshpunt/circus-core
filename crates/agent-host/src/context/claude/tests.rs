use std::{collections::BTreeMap, time::Instant};

use serde_json::{Value, json};
use tempfile::TempDir;

use super::{transcript::hash_of, *};

const SESSION: &str = "00000000-0000-4000-8000-000000000001";

/// A made-up transcript with the rows that Claude Code 2.1.358 writes.
#[derive(Default)]
struct Transcript {
    rows: Vec<Value>,
    messages: Vec<String>,
    last: Option<String>,
}

impl Transcript {
    /// The first message, with everything that Claude Code adds to it.
    fn started() -> Self {
        let mut transcript = Self::default();
        let system = ["You help.", "# Memory\nWrite notes."];
        transcript
            .push(json!({ "type": "attachment", "attachment": { "type": "prompt_snapshot", "systemPrompt": system } }));
        let tool = |name: &str, defer: bool| json!({ "name": name, "description": format!("Runs {name}"), "input_schema": {}, "defer_loading": defer });
        let shape = json!({
            "system": [{ "type": "text", "text": "You are an agent." }, { "type": "text", "text": system.join("\n\n") }],
            "tools": [tool("Bash", false), tool("Later", true), tool("Loaded", true)],
        });
        transcript.push(json!({ "type": "api-request-shape", "shapeHash": "shape", "shape": shape }));
        let files = "Use the files.\n\nContents of /shop/CLAUDE.md (project):\n\nUse tabs.\n\nContents of /home/ada/CLAUDE.md (user):\n\nBe kind.";
        let files = transcript.attach(
            json!({ "type": "instructions", "files": [
                { "path": "/shop/CLAUDE.md", "content": "Use tabs." }, { "path": "/home/ada/CLAUDE.md", "content": "Be kind." },
            ] }),
            files,
        );
        transcript.blob("user", json!([text(&files), text("Fix the shop")]));
        transcript.attach(json!({ "type": "environment" }), "# Environment\nLinux");
        let skills = "Skills:\n\n- bake: Bakes - bread\n- bake-more\n- sell: Sells";
        transcript.attach(json!({ "type": "skill_listing", "names": ["bake", "bake-more", "sell"] }), skills);
        let added = json!({ "type": "tool_addition", "tool": { "type": "tool_definition", "definition": tool("Extra", false) } });
        transcript.blob("system", json!([text(&format!("# Environment\nLinux\n\n{skills}\n\nSomething new")), added]));
        transcript
    }

    fn push(&mut self, row: Value) {
        self.rows.push(row);
    }

    /// Returns the text as it stands in a message of its own.
    fn attach(&mut self, attachment: Value, words: &str) -> String {
        let framed = format!("<system-reminder>\n{words}\n</system-reminder>");
        self.push(json!({ "type": "attachment", "attachment": attachment, "rendered": [{ "content": framed }] }));
        framed
    }

    fn blob(&mut self, role: &str, content: Value) {
        let hash = hash_of(role, &content);
        self.push(json!({ "type": "api-request-blob", "hash": hash, "message": { "role": role, "content": content } }));
        self.messages.push(hash);
    }

    fn user(&mut self, content: Value) {
        self.push(json!({ "type": "user", "message": { "role": "user", "content": content } }));
    }

    /// Claude Code writes a row for each block, also with results between them.
    fn answer_row(&mut self, id: &str, block: Value, tokens: u64) {
        let usage = json!({
            "input_tokens": 10, "cache_read_input_tokens": tokens - 30, "cache_creation_input_tokens": 0, "output_tokens": 20,
            "output_tokens_details": { "thinking_tokens": 12 },
        });
        self.push(json!({ "type": "assistant", "requestRef": self.last,
            "message": { "role": "assistant", "id": id, "content": [block], "usage": usage } }));
    }

    /// The messages since the last request become a new one.
    fn ask(&mut self, id: &str, source: &str, keep: Option<usize>) {
        let tail = self.messages.split_off(0);
        let base = keep.and(self.last.clone());
        self.push(
            json!({ "type": "api-request", "id": id, "base": base, "keep": keep.unwrap_or_default(), "tail": tail,
            "shapeHash": "shape", "querySource": source, "timestamp": "2026-01-01T10:00:00.000Z" }),
        );
        if source == "sdk" {
            self.last = Some(id.to_owned());
        }
    }

    /// Two calls at the same time, and the next request with both results.
    fn work(&mut self) {
        self.ask("one", "sdk", None);
        let thought = json!({ "type": "thinking", "thinking": "", "signature": "c2VjcmV0" });
        let call = |id: &str, name: &str| json!({ "type": "tool_use", "id": id, "name": name, "input": { "b": 1.5, "a": "ls" } });
        let result = |id: &str, content: Value| json!({ "type": "tool_result", "tool_use_id": id, "content": content });
        let results = [
            result("c1", json!("cart.js")),
            result("c2", json!([{ "type": "tool_reference", "tool_name": "Loaded" }])),
        ];
        self.answer_row("m1", thought.clone(), 1000);
        self.answer_row("m1", call("c1", "Bash"), 1000);
        self.user(json!([results[0]]));
        self.answer_row("m1", call("c2", "ToolSearch"), 1000);
        self.user(json!([results[1]]));
        self.messages.push(hash_of("assistant", &json!([thought, call("c1", "Bash"), call("c2", "ToolSearch")])));
        self.messages.push(hash_of("user", &json!(results)));
        self.ask("two", "sdk", Some(2));
        // A helper has a request of its own.
        self.messages.push("unknown".to_owned());
        self.ask("helper", "agent:builtin:Explore", None);
        self.answer_row("m2", text("Done"), 2000);
    }

    fn save(&self, projects: &Path) -> PathBuf {
        let folder = projects.join("-shop");
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join(format!("{SESSION}.jsonl"));
        fs::write(&path, self.rows.iter().map(|row| format!("{row}\n")).collect::<String>()).unwrap();
        path
    }

    fn read(&self) -> Option<Value> {
        let home = TempDir::new().unwrap();
        self.save(home.path());
        read(home.path(), SESSION).unwrap().map(|report| serde_json::to_value(report).unwrap())
    }
}

fn text(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

/// The names of the items by their kind.
fn names(report: &Value) -> BTreeMap<&str, Vec<&str>> {
    let parts = report["parts"].as_array().unwrap().iter();
    parts
        .map(|part| {
            let items = part["items"].as_array().unwrap().iter();
            (part["kind"].as_str().unwrap(), items.map(|item| item["name"].as_str().unwrap()).collect())
        })
        .collect()
}

fn item<'a>(report: &'a Value, kind: &str, name: &str) -> &'a Value {
    let part = report["parts"].as_array().unwrap().iter().find(|part| part["kind"] == kind).unwrap();
    part["items"].as_array().unwrap().iter().find(|item| item["name"] == name).unwrap()
}

#[test]
fn request_is_sorted_into_its_parts() {
    let mut transcript = Transcript::started();
    transcript.work();
    let report = transcript.read().unwrap();

    assert_eq!((&report["used"], &report["size"]), (&json!(2000), &Value::Null));
    let expected = [
        ("prompt", vec!["Base prompt", "Base prompt", "Memory", "Environment"]),
        ("tools", vec!["Bash", "Extra", "Loaded"]),
        ("files", vec!["Introduction", "/shop/CLAUDE.md", "/home/ada/CLAUDE.md"]),
        ("skills", vec!["Introduction", "bake", "bake-more", "sell"]),
        ("talk", vec!["user", "Added by Claude Code", "thinking", "Bash", "ToolSearch", "assistant"]),
        ("results", vec!["Bash", "ToolSearch"]),
    ];
    assert_eq!(names(&report), BTreeMap::from(expected));
    assert_eq!(
        item(&report, "files", "/home/ada/CLAUDE.md")["text"],
        "Contents of /home/ada/CLAUDE.md (user):\n\nBe kind."
    );
    assert_eq!(item(&report, "skills", "bake")["detail"], "Bakes - bread");
    assert_eq!(item(&report, "talk", "user")["text"], "Fix the shop");
    assert_eq!(item(&report, "talk", "Bash")["detail"], "ls");
    assert_eq!(item(&report, "results", "Bash")["text"], "cart.js");
    let thought = item(&report, "talk", "thinking");
    assert_eq!((&thought["role"], &thought["text"]), (&json!("thinking"), &json!("")));
    assert!(thought["tokens"].as_u64().unwrap() > 0);
    let sizes = report["parts"].as_array().unwrap().iter().flat_map(|part| part["items"].as_array().unwrap());
    assert_eq!(sizes.map(|item| item["tokens"].as_u64().unwrap()).sum::<u64>(), 2000);
}

fn kept(transcript: &Transcript) -> crate::context::Told {
    let projects = TempDir::new().unwrap();
    transcript.save(projects.path());
    read_prompt(projects.path(), SESSION).unwrap().unwrap()
}

#[test]
fn prompt_has_the_instructions_and_no_conversation() {
    let mut transcript = Transcript::started();
    transcript.ask("first", "sdk", None);
    let told = kept(&transcript);
    let names: Vec<_> = told.prompt.parts.iter().map(|part| part.name.as_str()).collect();
    for name in
        ["Base prompt", "Memory", "Bash", "/shop/CLAUDE.md", "/home/ada/CLAUDE.md", "Environment", "bake", "sell"]
    {
        assert!(names.contains(&name), "{name} is not in {names:?}");
    }
    assert!(told.prompt.parts.iter().all(|part| !part.text.contains("Fix the shop")));
    assert_eq!(told.prompt.missing, Vec::<String>::new());

    transcript.attach(
        json!({ "type": "instructions", "files": [{ "path": "/shop/CLAUDE.md", "content": "Use spaces." }] }),
        "Contents of /shop/CLAUDE.md (project):\n\nUse spaces.",
    );
    transcript.ask("second", "sdk", Some(1));
    let changes = kept(&transcript).prompt.changes_since(&told.prompt);
    assert_eq!(changes.iter().map(|change| change.name.as_str()).collect::<Vec<_>>(), ["/shop/CLAUDE.md"]);
}

#[test]
fn request_of_an_unknown_format_names_what_is_missing() {
    let mut transcript = Transcript::started();
    transcript.rows[1]["shape"] = json!({ "system": [text("You help.")] });
    transcript.ask("first", "sdk", None);
    assert_eq!(kept(&transcript).prompt.missing, ["Tools"]);
}

#[test]
fn picture_is_one_message_with_the_row_that_names_it() {
    let mut transcript = Transcript::started();
    let (words, name) = (text("Look"), text("[Image: source: /shop/cart.png]"));
    let picture = json!({ "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "AAAA" } });
    transcript.user(json!([words, picture]));
    transcript.attach(json!({ "type": "date" }), "Today");
    transcript.user(json!([name]));
    transcript.messages.push(hash_of("user", &json!([words, picture, name])));
    transcript.ask("one", "repl_main_thread", None);
    let report = transcript.read().unwrap();
    let talk = report["parts"].as_array().unwrap().iter().find(|part| part["kind"] == "talk").unwrap();
    let shown = talk["items"].as_array().unwrap().iter().find(|item| item["detail"] == "Picture").unwrap();
    // Without an answer nobody knows the total.
    assert_eq!((&report["used"], &shown["tokens"]), (&Value::Null, &json!(1200)));
}

#[test]
fn working_model_does_not_hide_the_last_known_total() {
    let mut transcript = Transcript::started();
    transcript.work();
    transcript.user(json!("And now?"));
    transcript.messages = vec![hash_of("user", &json!("And now?"))];
    transcript.ask("three", "sdk", Some(4));
    assert_eq!(transcript.read().unwrap()["used"], 2000);
}

#[test]
fn only_the_rest_is_there_after_a_compaction() {
    let mut transcript = Transcript::started();
    transcript.work();
    transcript.push(json!({ "type": "system", "subtype": "compact_boundary", "content": "Compacted" }));
    let summary = "This session is being continued from a previous conversation. The shop is open.";
    transcript
        .push(json!({ "type": "user", "isCompactSummary": true, "message": { "role": "user", "content": summary } }));
    assert_eq!(transcript.read(), None, "nobody knows what the next request has");

    let note = "<local-command-stdout>Compacted</local-command-stdout>";
    transcript.user(json!(note));
    transcript.messages = vec![hash_of("user", &json!(summary)), hash_of("user", &json!(note))];
    transcript.ask("three", "sdk", None);
    transcript.answer_row("m3", text("Go on"), 500);
    let report = transcript.read().unwrap();
    assert_eq!(report["used"], 500);
    assert_eq!(names(&report)["talk"], ["summary", "Added by Claude Code", "assistant"]);
    assert!(!names(&report).contains_key("results"));
}

#[test]
fn list_with_holes_is_no_report() {
    let mut whole = Transcript::started();
    whole.work();
    assert!(whole.read().is_some());
    for kind in ["api-request", "api-request-shape", "api-request-blob", "user"] {
        let mut transcript = Transcript { rows: whole.rows.clone(), ..Transcript::default() };
        let place = transcript.rows.iter().position(|row| row["type"] == kind).unwrap();
        transcript.rows.remove(place);
        assert_eq!(transcript.read(), None, "without the first {kind}");
    }
    let rows = whole.rows.iter().filter(|row| !row["type"].as_str().unwrap().starts_with("api-request"));
    assert_eq!(Transcript { rows: rows.cloned().collect(), ..Transcript::default() }.read(), None);
}

#[test]
fn rewound_conversation_waits_for_its_next_request() {
    let home = TempDir::new().unwrap();
    let mut transcript = Transcript::started();
    transcript.work();
    let path = transcript.save(home.path());
    let point = path.with_extension("");
    fs::create_dir(&point).unwrap();
    fs::write(point.join("rewind.json"), "{}").unwrap();
    assert_eq!(read(home.path(), SESSION).unwrap(), None);
}

#[test]
fn only_a_known_session_has_a_transcript() {
    let home = TempDir::new().unwrap();
    let mut transcript = Transcript::started();
    transcript.work();
    transcript.save(home.path());
    let other = SESSION.replace('1', "2");
    for session in [other.as_str(), &format!("../-shop/{SESSION}"), ""] {
        assert_eq!(read(home.path(), session).unwrap(), None, "{session}");
    }
    assert_eq!(read(&home.path().join("gone"), SESSION).unwrap(), None);
}

#[test]
fn hash_is_the_one_of_claude_code() {
    let content = json!([{ "type": "tool_use", "name": "Bash", "input": { "b": 0.1, "a": "ü\n\u{1}" } }]);
    // From Node.js: SHA-256 of JSON.stringify with sorted fields.
    assert_eq!(hash_of("assistant", &content), "6ba9c4ccbc10f22aaa899b643e170a4be09a5ca478a56549e5fea48179cefb31");
}

#[test]
fn long_transcript_is_read_from_its_end() {
    let home = TempDir::new().unwrap();
    let mut transcript = Transcript::started();
    transcript.work();
    let old = "x".repeat(100_000);
    for _ in 0..1000 {
        transcript.user(json!(old));
    }
    transcript.push(json!({ "type": "system", "subtype": "compact_boundary" }));
    // Claude Code writes the tools and the system prompt again after a compaction.
    let shape = transcript.rows.iter().find(|row| row["type"] == "api-request-shape").cloned();
    transcript.rows.extend(shape);
    // A request before the last start tells that the texts around the start are all there.
    transcript.ask("title", "generate_session_title", None);
    transcript.blob("user", json!([text("New start")]));
    transcript.ask("three", "sdk", None);
    transcript.answer_row("m3", text("Go on"), 500);
    let path = transcript.save(home.path());

    let start = Instant::now();
    assert!(matches!(read_end(&path, &WINDOWS[..1]).unwrap(), Found::Request(_)));
    println!("the end of 100 MB: {:?}", start.elapsed());

    // The same without a new start: the messages are far from the end.
    let mut transcript = Transcript::started();
    transcript.ask("one", "sdk", None);
    for _ in 0..1000 {
        transcript.user(json!(old));
    }
    transcript.blob("user", json!([text("Later")]));
    transcript.ask("two", "sdk", Some(2));
    transcript.answer_row("m3", text("Go on"), 500);
    let path = transcript.save(home.path());
    let start = Instant::now();
    assert!(matches!(read_end(&path, &WINDOWS[..1]).unwrap(), Found::Incomplete));
    assert!(matches!(read_end(&path, &WINDOWS).unwrap(), Found::Request(_)));
    println!("all of 100 MB, and its end twice: {:?}", start.elapsed());
}

/// Shows if this version of Claude Code still writes what the reader expects. Prints only numbers.
#[test]
#[ignore = "reads the transcripts of this machine"]
fn own_transcripts_are_complete() {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut kinds: BTreeMap<String, (usize, u64)> = BTreeMap::new();
    let mut unknown = 0;
    let mut slowest = Duration::ZERO;
    for folder in fs::read_dir(projects_folder()).unwrap().flatten() {
        for file in fs::read_dir(folder.path()).into_iter().flatten().flatten() {
            if file.path().extension().is_none_or(|extension| extension != "jsonl") {
                continue;
            }
            let start = Instant::now();
            let found = read_end(&file.path(), &WINDOWS).unwrap();
            let count = match found {
                Found::Incomplete => "incomplete",
                Found::Nothing => "nothing",
                Found::Request(request) => {
                    let report = serde_json::to_value(parts::report(*request)).unwrap();
                    slowest = slowest.max(start.elapsed());
                    for part in report["parts"].as_array().unwrap() {
                        let items = part["items"].as_array().unwrap();
                        unknown += items.iter().filter(|item| item["name"] == "Added by Claude Code").count();
                        let (number, tokens) = kinds.entry(part["kind"].to_string()).or_default();
                        *number += items.len();
                        *tokens += items.iter().map(|item| item["tokens"].as_u64().unwrap()).sum::<u64>();
                    }
                    "complete"
                }
            };
            *counts.entry(count).or_default() += 1;
        }
    }
    println!("{counts:?}, slowest {slowest:?}, {unknown} texts without a source");
    for (kind, (number, tokens)) in kinds {
        println!("{kind}: {number} items, {tokens} tokens");
    }
    assert!(!counts.contains_key("incomplete"));
}
