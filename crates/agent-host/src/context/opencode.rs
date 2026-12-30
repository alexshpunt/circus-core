//! OpenCode keeps the instructions of a session in its database, but not the prompt of its own and not the tools. The
//! tables are not documented, so a database without them gives no prompt.

use std::{
    env,
    path::{Path, PathBuf},
};

use anyhow::Result;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Map, Value};

use super::{Kind, Prompt, Told};

/// Where OpenCode keeps its sessions. The agent gets the environment of the host.
pub fn database() -> PathBuf {
    let own = env::var_os("XDG_DATA_HOME").filter(|folder| !folder.is_empty()).map(PathBuf::from);
    own.unwrap_or_else(|| env::home_dir().unwrap_or_default().join(".local/share")).join("opencode/opencode.db")
}

pub fn read_prompt(path: &Path, session: &str) -> Result<Option<Told>> {
    if !path.exists() {
        return Ok(None);
    }
    let database = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let has_tables: bool = database.query_row(
        "SELECT count(*) = 2 FROM sqlite_master WHERE name IN ('instruction_state', 'instruction_blob')",
        [],
        |row| row.get(0),
    )?;
    if !has_tables {
        return Ok(None);
    }
    let values: Option<String> = database
        .query_row("SELECT current_values FROM instruction_state WHERE session_id = ?", [session], |row| row.get(0))
        .optional()?;
    let Some(values) = values else {
        return Ok(None);
    };

    let mut prompt = Prompt::default();
    let mut blob = database.prepare("SELECT value FROM instruction_blob WHERE hash = ?")?;
    for (key, hash) in serde_json::from_str::<Map<String, Value>>(&values)? {
        let name = key.trim_start_matches("core/");
        let value: Option<String> = blob.query_row([hash.as_str()], |row| row.get(0)).optional()?;
        match value {
            Some(value) => add(&mut prompt, name, &serde_json::from_str(&value)?),
            None => prompt.miss(kind_of(name), name),
        }
    }
    prompt.miss(Kind::Prompt, "System prompt of OpenCode");
    prompt.miss(Kind::Tools, "Tools");
    Ok(Some(Told { prompt, since: None }))
}

fn kind_of(name: &str) -> Kind {
    match name {
        "instructions" => Kind::Files,
        "skill-guidance" => Kind::Skills,
        _ => Kind::Prompt,
    }
}

fn add(prompt: &mut Prompt, name: &str, value: &Value) {
    let text = |item: &Value, name: &str| item[name].as_str().unwrap_or_default().to_owned();
    match (name, value) {
        (_, Value::String(text)) => prompt.add(Kind::Prompt, name, text),
        ("instructions", Value::Array(files)) => {
            files.iter().for_each(|file| prompt.add(Kind::Files, text(file, "path"), text(file, "content")));
        }
        ("skill-guidance", Value::Array(skills)) => {
            skills.iter().for_each(|skill| prompt.add(Kind::Skills, text(skill, "name"), text(skill, "description")));
        }
        _ => prompt.add(Kind::Prompt, name, serde_json::to_string_pretty(value).unwrap_or_default()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tempfile::TempDir;

    use super::*;

    /// The tables and the values of OpenCode 2.6.7.
    fn save(folder: &Path) -> PathBuf {
        let path = folder.join("opencode.db");
        let database = Connection::open(&path).unwrap();
        database
            .execute_batch(
                "CREATE TABLE instruction_blob (hash text PRIMARY KEY, value text);
                CREATE TABLE instruction_state (session_id text PRIMARY KEY, epoch_start integer NOT NULL,
                    through_seq integer NOT NULL, initial_values text NOT NULL, current_values text NOT NULL);",
            )
            .unwrap();
        let blobs = [
            ("a", json!([{ "path": "/shop/AGENTS.md", "content": "Use tabs." }])),
            ("b", json!([{ "id": "bake", "name": "bake", "description": "Bakes bread" }])),
            ("c", json!("Wed Dec 30 2026")),
            ("d", json!([{ "server": "files", "instructions": "Find files" }])),
        ];
        for (hash, value) in blobs {
            database.execute("INSERT INTO instruction_blob VALUES (?, ?)", [hash, &value.to_string()]).unwrap();
        }
        let now =
            json!({ "core/instructions": "a", "core/skill-guidance": "b", "core/date": "c", "core/mcp-guidance": "d" });
        database.execute("INSERT INTO instruction_state VALUES ('ses_1', 1, 4, '{}', ?)", [now.to_string()]).unwrap();
        path
    }

    #[test]
    fn instructions_are_there_and_the_rest_is_named_as_missing() {
        let folder = TempDir::new().unwrap();
        let path = save(folder.path());
        let Told { prompt, since } = read_prompt(&path, "ses_1").unwrap().unwrap();
        let parts: Vec<_> = prompt.parts.iter().map(|part| (part.kind, part.name.as_str())).collect();
        let expected = [
            (Kind::Files, "/shop/AGENTS.md"),
            (Kind::Skills, "bake"),
            (Kind::Prompt, "date"),
            (Kind::Prompt, "mcp-guidance"),
        ];
        assert_eq!(parts, expected);
        assert_eq!(prompt.parts[0].text, "Use tabs.");
        assert_eq!(prompt.missing_names(), ["System prompt of OpenCode", "Tools"]);
        assert_eq!(since, None);
        assert_eq!(read_prompt(&path, "ses_2").unwrap(), None);
    }

    #[test]
    fn unknown_database_gives_no_prompt() {
        let folder = TempDir::new().unwrap();
        let path = folder.path().join("opencode.db");
        assert_eq!(read_prompt(&path, "ses_1").unwrap(), None);
        Connection::open(&path).unwrap().execute_batch("CREATE TABLE session (id text)").unwrap();
        assert_eq!(read_prompt(&path, "ses_1").unwrap(), None);
    }

    /// Reads what the OpenCode of this machine wrote: `cargo test -- --ignored own_database`.
    #[test]
    #[ignore = "it needs the sessions of a real OpenCode"]
    fn own_database_is_known() {
        let database = Connection::open_with_flags(super::database(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let session: String = database
            .query_row("SELECT session_id FROM instruction_state ORDER BY rowid DESC LIMIT 1", [], |row| row.get(0))
            .unwrap();
        let told = read_prompt(&super::database(), &session).unwrap().unwrap();
        assert!(told.prompt.parts.iter().any(|part| part.kind == Kind::Files), "{told:?}");
        assert_eq!(told.prompt.missing.len(), 2, "{told:?}");
    }
}
