use serde_json::json;
use tempfile::TempDir;

use super::*;

const SESSION: &str = "01a2c80a-5616-7bd0-8d91-260187cf752d";
const FORK: &str = "01a2c80a-906c-7c53-a3a6-46f24d3b187c";

fn row(kind: &str, second: usize, payload: Value) -> Value {
    json!({ "timestamp": format!("2026-12-30T10:00:{second:02}.000Z"), "ordinal": second, "type": kind, "payload": payload })
}

fn message(role: &str, texts: &[&str]) -> Value {
    let content: Vec<_> = texts.iter().map(|text| json!({ "type": "input_text", "text": text })).collect();
    json!({ "type": "message", "role": role, "content": content })
}

fn tools(names: &[&str]) -> Value {
    let tools: Vec<_> = names
        .iter()
        .map(|name| json!({ "type": "function", "name": name, "description": "Runs", "parameters": {} }))
        .collect();
    json!({ "type": "additional_tools", "role": "developer", "tools": [
        { "type": "namespace", "name": "functions", "description": "", "tools": tools },
        { "type": "namespace", "name": "clock", "description": "", "tools": [{ "name": "sleep", "description": "Waits" }] },
    ] })
}

/// The rows that Codex 0.180.0 writes at the start of a session.
fn started() -> Vec<Value> {
    vec![
        row("session_meta", 0, json!({ "id": SESSION, "base_instructions": { "text": "You are Codex." } })),
        row("response_item", 1, tools(&["exec", "wait"])),
        row("response_item", 2, message("developer", &["You are Codex, an agent."])),
        row(
            "response_item",
            3,
            message(
                "developer",
                &[
                    "Speak like a person.",
                    "<skills_instructions>\n## Skills\n- bake\n</skills_instructions>",
                    "<permissions instructions>\nAsk first.\n</permissions instructions>",
                    "<tools>\nDeferred tool namespaces:\n- goals\n</tools>",
                ],
            ),
        ),
        row(
            "response_item",
            4,
            message(
                "user",
                &[
                    "# AGENTS.md instructions\n\nUse tabs.",
                    "<environment_context>\n  <cwd>/shop</cwd>\n</environment_context>",
                ],
            ),
        ),
        row("response_item", 5, message("user", &["Fix the shop"])),
        row("response_item", 6, message("developer", &["<command_sessions>running 1</command_sessions>"])),
    ]
}

fn save(folder: &Path, session: &str, rows: &[Value]) {
    let day = folder.join("2026/12/30");
    fs::create_dir_all(&day).unwrap();
    let lines: Vec<_> = rows.iter().map(Value::to_string).collect();
    fs::write(day.join(format!("rollout-2026-12-30T10-00-00-{session}.jsonl")), lines.join("\n")).unwrap();
}

fn read(rows: &[Value]) -> Told {
    let folder = TempDir::new().unwrap();
    save(folder.path(), SESSION, rows);
    read_prompt(folder.path(), SESSION).unwrap().unwrap()
}

fn text<'a>(told: &'a Told, name: &str) -> &'a str {
    &told.prompt.parts.iter().find(|part| part.name == name).unwrap_or_else(|| panic!("no {name}")).text
}

fn has(told: &Told, name: &str) -> bool {
    told.prompt.parts.iter().any(|part| part.name == name)
}

fn second(told: &Told) -> i64 {
    told.since.unwrap().as_second() % 60
}

#[test]
fn start_of_a_session_has_all_parts() {
    let told = read(&started());
    let names: Vec<_> = told.prompt.parts.iter().map(|part| (part.kind, part.name.as_str())).collect();
    let expected = [
        (Kind::Prompt, "Base prompt"),
        (Kind::Tools, "exec"),
        (Kind::Tools, "wait"),
        (Kind::Tools, "clock.sleep"),
        (Kind::Skills, "Skills"),
        (Kind::Prompt, "Permissions instructions"),
        (Kind::Tools, "Tools that load on demand"),
        (Kind::Prompt, "Developer instructions"),
        (Kind::Files, "AGENTS.md"),
        (Kind::Prompt, "Environment context"),
    ];
    assert_eq!(names, expected);
    assert_eq!(text(&told, "Base prompt"), "You are Codex, an agent.");
    assert_eq!(told.prompt.missing, []);
    assert_eq!(second(&told), 4);
}

#[test]
fn later_texts_change_only_their_parts() {
    let mut rows = started();
    let definitions = "Use these definitions and namespace instructions.\n\n## Namespace: functions\n### `web`\nReads pages.\n\n### `draw`\nDraws.";
    rows.push(row("response_item", 7, message("developer", &["This is an incremental tools update. More."])));
    rows.push(row("response_item", 8, message("developer", &[definitions])));
    rows.push(row(
        "response_item",
        9,
        message("developer", &["Listed `Tool:` entries are unavailable.\n- Tool: tools.draw"]),
    ));
    rows.push(row(
        "response_item",
        10,
        message("developer", &["<model_instructions>\nThe current model is large.\nBe short.\n</model_instructions>"]),
    ));
    let told = read(&rows);
    assert_eq!(text(&told, "web"), "Reads pages.");
    assert!(!has(&told, "draw"));
    assert_eq!(text(&told, "Base prompt"), "The current model is large.\nBe short.");
    assert_eq!(text(&told, "Developer instructions"), "Speak like a person.");
    assert_eq!(second(&told), 10);
}

/// Codex writes this when a server of tools goes away.
#[test]
fn removed_namespace_takes_its_tools_and_no_other_text() {
    let mut rows = started();
    let notice = "The following namespaces are no longer available. Do not call tools in them.\n- clock";
    rows.push(row("response_item", 7, message("developer", &[notice])));
    let told = read(&rows);
    assert!(!has(&told, "clock.sleep"));
    assert!(has(&told, "exec"));
    assert_eq!(text(&told, "Developer instructions"), "Speak like a person.");
    assert_eq!(second(&told), 7);
}

#[test]
fn compaction_begins_again() {
    let mut rows = started();
    let history =
        [tools(&["exec"]), message("developer", &["You are Codex, an agent."]), message("user", &["Fix the shop"])];
    rows.push(row("compacted", 7, json!({ "message": "", "replacement_history": history })));
    let told = read(&rows);
    let names: Vec<_> = told.prompt.parts.iter().map(|part| part.name.as_str()).collect();
    assert_eq!(names, ["Base prompt", "exec", "clock.sleep"]);
}

#[test]
fn fork_has_the_prompt_of_its_source_up_to_the_fork() {
    let folder = TempDir::new().unwrap();
    let mut source = started();
    source.push(row(
        "response_item",
        7,
        message("developer", &["<permissions instructions>\nNever.\n</permissions instructions>"]),
    ));
    save(folder.path(), SESSION, &source);
    let base = json!({ "thread_id": SESSION, "end_ordinal_exclusive": 7 });
    save(
        folder.path(),
        FORK,
        &[
            row(
                "session_meta",
                0,
                json!({ "id": FORK, "base_instructions": { "text": "You are Codex." }, "history_base": base }),
            ),
            row("response_item", 9, message("developer", &["<multi_agent_role>Lead.</multi_agent_role>"])),
        ],
    );
    let told = read_prompt(folder.path(), FORK).unwrap().unwrap();
    assert_eq!(text(&told, "Permissions instructions"), "Ask first.");
    assert_eq!(text(&told, "Multi agent role"), "Lead.");
    assert_eq!(text(&told, "Base prompt"), "You are Codex, an agent.");
}

#[test]
fn unknown_format_names_what_is_missing() {
    let told = read(&started()[..1]);
    assert_eq!(told.prompt.missing_names(), ["Tools"]);
    let folder = TempDir::new().unwrap();
    save(folder.path(), SESSION, &[json!({ "type": "new" })]);
    assert_eq!(read_prompt(folder.path(), SESSION).unwrap(), None);
    assert_eq!(read_prompt(folder.path(), "../x").unwrap(), None);
}

/// Reads what the Codex of this machine wrote. Its older versions wrote no tools: `cargo test -- --ignored own_sessions`.
#[test]
#[ignore = "it needs the sessions of a real Codex"]
fn own_sessions_are_known() {
    let mut folders = vec![sessions_folder()];
    let mut files = Vec::new();
    while let Some(folder) = folders.pop() {
        for path in fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path()) {
            if path.is_dir() { folders.push(path) } else { files.push(path) }
        }
    }
    files.sort();
    for path in files.iter().rev().take(20) {
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        let session = &name[name.len() - SESSION.len()..];
        let told = read_prompt(&sessions_folder(), session).unwrap().unwrap();
        println!(
            "{session}: missing {:?}, {:?}",
            told.prompt.missing,
            told.prompt.parts.iter().map(|part| (&part.name, part.text.len())).collect::<Vec<_>>()
        );
        assert!(told.prompt.parts.len() > 1, "{session}");
    }
}
