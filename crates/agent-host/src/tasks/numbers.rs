//! The numbers that people see, such as CIR-12. An imported task keeps its own, so a prefix of a project is one that no
//! task has yet.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

const PREFIX_CHARS: usize = 3;
/// Another project can have the short one already.
const MAX_PREFIX_CHARS: usize = 6;
/// For a project without a name that has Latin letters.
const PLAIN: &str = "TASK";

/// `name` is the one of the project.
pub fn next(database: &Connection, project: &str, name: &str) -> Result<String> {
    let find = "SELECT prefix, next FROM task_prefixes WHERE project = ?";
    let known = database.query_row(find, [project], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
    let (prefix, number): (String, i64) = match known {
        Some(known) => known,
        None => (free_prefix(database, name)?, 1),
    };
    let save = "INSERT INTO task_prefixes (prefix, project, next) VALUES (?1, ?2, ?3)
        ON CONFLICT (prefix) DO UPDATE SET next = excluded.next";
    database.execute(save, params![prefix, project, number + 1])?;
    Ok(format!("{prefix}-{number}"))
}

/// Linear has tasks with this prefix, so a project of Circus that has it gets another one for its next task.
pub fn give_up_prefix(database: &Connection, number: &str) -> Result<()> {
    let prefix = number.rsplit_once('-').map_or(number, |(prefix, _)| prefix);
    database.execute("DELETE FROM task_prefixes WHERE prefix = ?", [prefix])?;
    Ok(())
}

fn free_prefix(database: &Connection, name: &str) -> Result<String> {
    let find = "SELECT EXISTS (SELECT 1 FROM task_prefixes WHERE prefix = ?1)
        OR EXISTS (SELECT 1 FROM tasks WHERE number GLOB ?1 || '-*')";
    for prefix in candidates(name) {
        let is_taken: bool = database.query_row(find, [&prefix], |row| row.get(0))?;
        if !is_taken {
            return Ok(prefix);
        }
    }
    unreachable!("the candidates have no end")
}

/// The first letters of the name, then more of them, then a digit behind them.
fn candidates(name: &str) -> impl Iterator<Item = String> {
    let letters: String = name.chars().filter(char::is_ascii_alphabetic).collect::<String>().to_ascii_uppercase();
    let letters = if letters.len() < 2 { PLAIN.to_owned() } else { letters };
    let short = letters[..letters.len().min(PREFIX_CHARS)].to_owned();
    let longer =
        (PREFIX_CHARS + 1..=letters.len().min(MAX_PREFIX_CHARS)).map(move |length| letters[..length].to_owned());
    let counted = (2..).map({
        let short = short.clone();
        move |number: u32| format!("{short}{number}")
    });
    [short].into_iter().chain(longer).chain(counted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prefix_comes_from_the_name_of_the_project() {
        let first = |name| candidates(name).take(3).collect::<Vec<_>>();
        assert_eq!(first("Circus"), ["CIR", "CIRC", "CIRCU"]);
        assert_eq!(first("my app"), ["MYA", "MYAP", "MYAPP"]);
        assert_eq!(first("Go"), ["GO", "GO2", "GO3"]);
        assert_eq!(first("Сайт"), ["TAS", "TASK", "TAS2"]);
    }
}
