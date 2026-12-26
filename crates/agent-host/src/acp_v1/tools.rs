//! Tool calls of ACP v1 as the ones of v2.

use serde_json::{Value, json};

use super::setup::remove;
use crate::convert::patch;

/// A v1 `tool_call`, `tool_call_update` or the call of a permission request as the fields of a v2 update.
pub fn convert(call: &Value) -> Value {
    let mut call = call.clone();
    if let Some(contents) = call["content"].as_array_mut() {
        for content in contents
            .iter_mut()
            .filter(|content| content["type"] == "diff")
        {
            *content = patch::from_contents(
                content["path"].as_str().unwrap_or_default(),
                content["oldText"].as_str(),
                content["newText"].as_str().unwrap_or_default(),
            );
        }
    } else {
        remove(&mut call, "content");
    }
    if let Some(title) = title(&call) {
        call["title"] = title.into();
    }
    // v1 has no status for a call that the user stopped. OpenCode says it in its own data.
    if call["status"] == "failed" && call["rawOutput"]["metadata"]["interrupted"] == true {
        call["status"] = "cancelled".into();
    }
    call
}

pub fn cancelled(id: &str) -> Value {
    json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "status": "cancelled" })
}

pub fn has_ended(call: &Value) -> bool {
    matches!(
        call["status"].as_str(),
        Some("completed" | "failed" | "cancelled")
    )
}

/// OpenCode often gives only the name of the tool, only the file or only the number of files. A command stands alone.
fn title(call: &Value) -> Option<String> {
    let title = call["title"].as_str()?;
    let name = call["name"].as_str()?;
    let locations = call["locations"].as_array()?;
    let path = locations.first()?["path"].as_str()?;
    if call["kind"] == "execute" {
        return None;
    }
    let files = match locations.len() {
        1 => path.to_owned(),
        count => format!("{count} files"),
    };
    [name, path, &files]
        .contains(&title)
        .then(|| format!("{name} {files}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_names_the_tool_and_the_file() {
        let locations = json!([{ "path": "/a.txt" }]);
        let title = |name: &str, title: &str, kind: &str| {
            let call =
                json!({ "name": name, "title": title, "kind": kind, "locations": locations });
            convert(&call)["title"].clone()
        };
        assert_eq!(title("read", "read", "read"), "read /a.txt");
        assert_eq!(title("patch", "/a.txt", "edit"), "patch /a.txt");
        assert_eq!(title("shell", "shell", "execute"), "shell");
        let two = json!([{ "path": "/a.txt" }, { "path": "/b.txt" }]);
        let call = json!({ "name": "patch", "title": "2 files", "locations": two });
        assert_eq!(convert(&call)["title"], "patch 2 files");
        assert_eq!(title("read", "Read the notes", "read"), "Read the notes");
    }

    #[test]
    fn interrupted_call_is_cancelled() {
        let raw = json!({ "metadata": { "interrupted": true } });
        let call = convert(&json!({ "toolCallId": "t", "status": "failed", "rawOutput": raw }));
        assert_eq!(call["status"], "cancelled");
        assert!(has_ended(&call));
    }
}
