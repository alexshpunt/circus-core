//! One line of JSON from an agent.

use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde::de::DeserializeOwned;
use serde_json::{Result, Value};

/// Reads a line of an agent. Programs in JavaScript cut a text in the middle of an emoji, and `JSON.stringify` writes
/// the half as an escape that serde refuses. One such text in a stored conversation would hide all of it, so each half
/// becomes U+FFFD, as in a browser.
pub fn parse(line: &str) -> Result<Value> {
    parse_as(line)
}

/// As [`parse`], but takes only what the type has.
pub fn parse_as<T: DeserializeOwned>(line: &str) -> Result<T> {
    serde_json::from_str(line).or_else(|_| serde_json::from_str(&replace_halves(line)))
}

/// About how many bytes the value takes as JSON, without writing it.
pub fn size(value: &Value) -> usize {
    const PUNCTUATION: usize = 4;
    PUNCTUATION
        + match value {
            Value::String(text) => text.len(),
            Value::Array(items) => items.iter().map(size).sum(),
            Value::Object(fields) => fields.iter().map(|(name, value)| name.len() + size(value)).sum(),
            Value::Null | Value::Bool(_) | Value::Number(_) => 0,
        }
}

fn replace_halves(line: &str) -> String {
    /// Each escape of a JSON text: a whole pair, a half (the group), or any other one.
    static ESCAPE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\\(?:ud[89ab][0-9a-f]{2}\\ud[c-f][0-9a-f]{2}|(ud[89a-f][0-9a-f]{2})|.)")
            .expect("the pattern is valid")
    });
    let replace = |escape: &Captures| match escape.get(1) {
        Some(_) => r"\ufffd".to_owned(),
        None => escape[0].to_owned(),
    };
    ESCAPE.replace_all(line, replace).into_owned()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn halves_of_pairs_become_replacement_characters() {
        let halves = [
            (r#"["a \ud83c"]"#, "a \u{fffd}"),
            (r#"["\uDDEE b"]"#, "\u{fffd} b"),
            (r#"["\ud83c\ud83c\uddee"]"#, "\u{fffd}\u{1f1ee}"),
            (r#"["\uddee\ud83c\n"]"#, "\u{fffd}\u{fffd}\n"),
        ];
        for (line, text) in halves {
            assert_eq!(parse(line).unwrap(), json!([text]), "{line}");
        }
    }

    #[test]
    fn text_about_an_escape_stays_next_to_a_half() {
        assert_eq!(parse(r#"["\\ud83c \ud83c"]"#).unwrap(), json!(["\\ud83c \u{fffd}"]));
    }

    #[test]
    fn broken_line_is_refused() {
        assert!(parse(r#"["\ud83c"#).is_err());
        assert!(parse("Listening on port 80").is_err());
    }
}
