//! Tool calls of Pi as ACP v2 tool calls.

use std::path::Path;

use serde_json::{Value, json};

use super::content::to_blocks;
use crate::convert::{meta::INPUT_CHUNK, patch};

/// The first sign of a call: its name, before Pi knows the arguments.
pub fn announced(id: &str, name: &str) -> Value {
    json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": id,
        "name": name,
        "title": name,
        "kind": kind(name),
        "status": "pending",
    })
}

/// The next part of the arguments while the model writes them. All parts together are JSON.
pub fn input_chunk(id: &str, part: &str) -> Value {
    json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": id,
        "_meta": { INPUT_CHUNK: part },
    })
}

/// The call with its complete arguments. `folder` is the working folder of the session.
pub fn with_arguments(id: &str, name: &str, arguments: &Value, folder: &Path) -> Value {
    json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": id,
        "name": name,
        "title": title(name, arguments),
        "kind": kind(name),
        "status": "pending",
        "rawInput": arguments,
        "locations": locations(arguments, folder),
    })
}

pub fn with_status(id: &str, status: &str) -> Value {
    json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "status": status })
}

pub fn with_output(id: &str, result: &Value) -> Value {
    json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": id,
        "content": contents(&result["content"]),
    })
}

/// The end of a call. `result` is the result in an event or the stored message with the result.
pub fn finished(id: &str, result: &Value, failed: bool, path: Option<&str>) -> Value {
    let mut content = contents(&result["content"]);
    if let (Some(patch), Some(path)) = (result["details"]["patch"].as_str(), path) {
        content.push(diff(patch, path));
    }

    let mut update = with_status(id, if failed { "failed" } else { "completed" });
    update["content"] = content.into();
    let raw_output = [&result["details"], &result["structuredContent"]].into_iter().find(|raw| !raw.is_null());
    if let Some(raw_output) = raw_output {
        update["rawOutput"] = raw_output.clone();
    }
    update
}

/// The absolute path of the file that the call works on.
pub fn file_path(arguments: &Value, folder: &Path) -> Option<String> {
    let path = arguments["path"].as_str().or_else(|| arguments["file_path"].as_str())?;
    let path = path.strip_prefix('@').unwrap_or(path);
    Some(folder.join(path).to_string_lossy().into_owned())
}

fn contents(content: &Value) -> Vec<Value> {
    to_blocks(content).into_iter().map(|block| json!({ "type": "content", "content": block })).collect()
}

fn kind(name: &str) -> &'static str {
    match name {
        "read" => "read",
        "edit" | "write" => "edit",
        "bash" | "powershell" => "execute",
        "grep" | "find" | "ls" => "search",
        // Common names in extensions. ACP asks for the closest kind, so a wrong guess costs only an icon.
        "replace" | "insert" | "copy" => "edit",
        "delete" => "delete",
        "move" => "move",
        "search" | "file_search" | "lsp_search" => "search",
        "web_search" | "image_search" => "fetch",
        _ => "other",
    }
}

fn title(name: &str, arguments: &Value) -> String {
    let subject = arguments["command"]
        .as_str()
        .or_else(|| arguments["path"].as_str())
        .or_else(|| arguments["pattern"].as_str())
        .and_then(|subject| subject.lines().next());
    match subject {
        // The kind already says that this is a command. The other agents give it alone too.
        Some(subject) if kind(name) == "execute" => subject.to_owned(),
        Some(subject) => format!("{name} {subject}"),
        None => name.to_owned(),
    }
}

fn locations(arguments: &Value, folder: &Path) -> Vec<Value> {
    let Some(path) = file_path(arguments, folder) else {
        return Vec::new();
    };
    let mut location = json!({ "path": path });
    if let Some(line) = arguments["offset"].as_u64() {
        location["line"] = line.into();
    }
    vec![location]
}

/// Pi names the file in the head of its patch only relative to the folder.
fn diff(patch: &str, path: &str) -> Value {
    let start = patch.find("@@").unwrap_or_default();
    patch::from_hunks(path, &patch[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_becomes_a_git_patch_with_an_absolute_path() {
        let arguments = json!({ "path": "note.txt" });
        let path = file_path(&arguments, Path::new("/work")).unwrap();
        let result = json!({
            "content": [{ "type": "text", "text": "Replaced" }],
            "details": { "patch": "--- note.txt\n+++ note.txt\n@@ -1,1 +1,1 @@\n-one\n+two\n" },
        });

        let update = finished("t1", &result, false, Some(&path));

        let diff = &update["content"][1];
        // Git puts a path with a backslash in quotes.
        let (whole, name) = if cfg!(windows) {
            (r"/work\note.txt", r#""/work\\note.txt""#)
        } else {
            ("/work/note.txt", "/work/note.txt")
        };
        assert_eq!(diff["changes"][0]["path"], whole);
        let text = format!("diff --git {name} {name}\n--- {name}\n+++ {name}\n@@ -1,1 +1,1 @@\n-one\n+two\n");
        assert_eq!(diff["patch"]["text"], text);
    }

    #[test]
    fn read_with_an_offset_names_the_line() {
        let update = with_arguments("t1", "read", &json!({ "path": "/a.txt", "offset": 7 }), Path::new("/work"));
        assert_eq!(update["locations"], json!([{ "path": "/a.txt", "line": 7 }]));
        assert_eq!(update["title"], "read /a.txt");
    }

    #[test]
    fn command_is_the_title_without_the_name_of_the_tool() {
        let arguments = json!({ "command": "echo a\necho b" });
        let update = with_arguments("t1", "bash", &arguments, Path::new("/work"));
        assert_eq!(update["title"], "echo a");
    }
}
