//! What each operation changed, with the values from before. It has no drafts, no comments and no pictures.

use anyhow::Result;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

use super::edit::Fields;

const KEEP: &str = "-30 days";
const MAX_OPERATIONS: i64 = 5000;
const MAX_BYTES: i64 = 5_000_000;
/// A longer value is a picture, such as the icon of a project.
const MAX_VALUE_BYTES: usize = 4096;

pub fn short(fields: &Fields) -> Value {
    let short = fields.iter().map(|(name, value)| {
        let bytes = value.to_string().len();
        (name.clone(), if bytes > MAX_VALUE_BYTES { json!({ "omitted_bytes": bytes }) } else { value.clone() })
    });
    Value::Object(short.collect())
}

/// Begins an operation. One without a change of a row leaves the log at [`trim`].
pub fn begin(change: &Connection, id: &str, window: Option<&str>, name: &str) -> Result<i64> {
    change.execute(
        "INSERT INTO operations (id, time, window, name) VALUES (?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), ?, ?)",
        params![id, window, name],
    )?;
    Ok(change.last_insert_rowid())
}

pub fn add(database: &Connection, operation: i64, row: &str, change: &Value) -> Result<()> {
    database.execute("INSERT INTO changes VALUES (?, ?, ?)", params![operation, row, change.to_string()])?;
    Ok(())
}

pub fn trim(change: &Connection) -> Result<()> {
    change.execute(
        "DELETE FROM changes WHERE operation IN (
            SELECT operation FROM (
                SELECT operation, row_number() OVER newest AS number, sum(sum(length(change))) OVER newest AS bytes
                FROM changes GROUP BY operation WINDOW newest AS (ORDER BY operation DESC)
            ) WHERE number > ? OR bytes > ?
        )",
        [MAX_OPERATIONS, MAX_BYTES],
    )?;
    let old = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?)";
    let old_changes = "DELETE FROM changes WHERE operation IN (SELECT seq FROM operations WHERE time <";
    change.execute(&format!("{old_changes} {old})"), [KEEP])?;
    change.execute("DELETE FROM operations WHERE seq NOT IN (SELECT operation FROM changes)", [])?;
    change.execute(&format!("DELETE FROM applied WHERE time < {old}"), [KEEP])?;
    change.execute("DELETE FROM parts WHERE expires < strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [])?;
    Ok(())
}
