//! Changes of files as ACP v2 diffs. ACP wants the patch format of Git, but with absolute paths and without `a/` and `b/`.

use serde_json::{Value, json};
use similar::TextDiff;

const CONTEXT_LINES: usize = 3;

/// The change of a file that existed, from the hunks of a unified patch.
pub fn from_hunks(path: &str, hunks: &str) -> Value {
    let name = quoted(path);
    let text = format!("diff --git {name} {name}\n--- {name}\n+++ {name}\n{hunks}");
    diff("modify", path, text)
}

/// The change between two contents. A new file has no old one.
pub fn from_contents(path: &str, old: Option<&str>, new: &str) -> Value {
    let changes = TextDiff::from_lines(old.unwrap_or_default(), new);
    let hunks = changes
        .unified_diff()
        .context_radius(CONTEXT_LINES)
        .to_string();
    if old.is_some() {
        return from_hunks(path, &hunks);
    }

    let name = quoted(path);
    let mut text = format!("diff --git {name} {name}\nnew file mode 100644\n");
    if !hunks.is_empty() {
        text.push_str(&format!("--- /dev/null\n+++ {name}\n{hunks}"));
    }
    diff("add", path, text)
}

fn diff(operation: &str, path: &str, text: String) -> Value {
    json!({
        "type": "diff",
        "changes": [{ "operation": operation, "path": path }],
        "patch": { "format": "git_patch", "text": text },
    })
}

/// Git puts a path in quotes if it has a character that would break the line.
fn quoted(path: &str) -> String {
    if !path.contains(|character: char| character.is_control() || "\"\\".contains(character)) {
        return path.to_owned();
    }
    let mut name = String::from('"');
    for character in path.chars() {
        match character {
            '"' => name.push_str("\\\""),
            '\\' => name.push_str("\\\\"),
            '\n' => name.push_str("\\n"),
            '\t' => name.push_str("\\t"),
            control if control.is_control() => name.push_str(&format!("\\{:03o}", control as u32)),
            other => name.push(other),
        }
    }
    name.push('"');
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn change_has_absolute_paths_without_a_prefix() {
        let diff = from_contents("/work/a.txt", Some("one\ntwo\n"), "one\nTWO\n");
        assert_eq!(diff["changes"][0]["operation"], "modify");
        assert_eq!(
            diff["patch"]["text"],
            "diff --git /work/a.txt /work/a.txt\n--- /work/a.txt\n+++ /work/a.txt\n@@ -1,2 +1,2 @@\n one\n-two\n+TWO\n"
        );
    }

    #[test]
    fn new_file_comes_from_nothing() {
        let diff = from_contents("/work/a.txt", None, "one\n");
        assert_eq!(diff["changes"][0]["operation"], "add");
        assert_eq!(
            diff["patch"]["text"],
            "diff --git /work/a.txt /work/a.txt\nnew file mode 100644\n--- /dev/null\n+++ /work/a.txt\n@@ -0,0 +1 @@\n+one\n"
        );
    }

    #[test]
    fn path_with_a_quote_is_quoted() {
        assert_eq!(quoted("/a \"b\".txt"), "\"/a \\\"b\\\".txt\"");
    }
}
