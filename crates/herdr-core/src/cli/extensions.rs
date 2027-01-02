//! The commands that extensions add to `circus`. The agent host runs them. A command of this program always wins, because
//! only what it does not know comes here.

use super::agents::ask_host;
use super::{HELP, Out, caller, client};
use crate::paths::Paths;
use crate::platform;
use crate::rpc::RpcError;
use agent_host::{
    extensions::{commands::Command, skills::trusts_some},
    name::Name,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process;

/// In the home of the user.
const FOLDER: &str = ".circus/extensions";
/// The commands of the built-in extensions begin with these words.
const BUILT_IN_WORDS: [&str; 15] = [
    "agents",
    "browser",
    "clowns",
    "codemode",
    "desktop",
    "github",
    "history",
    "instructions",
    "linear",
    "memory",
    "routines",
    "search-services",
    "tasks",
    "todo",
    "websearch",
];

pub(super) enum Answer {
    Done(Out),
    /// A text for programs too, as the help of the other commands.
    Help(String),
    /// A program ran in this terminal and ended with this code.
    Ended(i32),
}

/// Runs the command. Nothing if no extension has it.
pub(super) fn run(args: &[OsString]) -> Option<Result<Answer, RpcError>> {
    let mut args: Vec<_> = args.iter().skip_while(|word| *word == "--json").cloned().collect();
    if args.first().is_some_and(|word| word == "help") {
        args.remove(0);
        args.push("--help".into());
    }
    let mut argv: Vec<_> = args.iter().map(|word| word.to_string_lossy()).collect();
    // A wrong word must not start the core for nothing.
    if argv.first().is_none_or(|word| !BUILT_IN_WORDS.contains(&&**word)) && !has_added_some() {
        return None;
    }
    let end = argv.iter().position(|word| word == "--").unwrap_or(argv.len());
    let rest = argv.split_off(end);
    argv.retain(|word| word != "--json");
    argv.extend(rest);
    let argv = json!(argv);
    ask(&argv, &args).transpose()
}

/// `args` are the words as the caller wrote them. A program gets them without a change, also `--json` and `--help`.
fn ask(argv: &Value, args: &[OsString]) -> Result<Option<Answer>, RpcError> {
    let paths = Paths::from_env()?;
    let folder = std::env::current_dir()
        .map_err(|error| RpcError::new("unavailable", format!("cannot find this folder: {error}"), ""))?;
    let request = json!({ "argv": argv, "folder": folder, "terminal": client::terminal_id(), "caller": caller() });
    let mut outcome = ask_host(&paths, "POST", "/commands", Some(&request))?;

    if let Some(done) = outcome.get_mut("done") {
        let human = done["text"].as_str().unwrap_or_default().trim_end().to_owned();
        return Ok(Some(Answer::Done(Out { human, json: done["json"].take() })));
    }
    if let Some(program) = outcome.get_mut("program") {
        return start(program.take(), args).map(|code| Some(Answer::Ended(code)));
    }
    if let Some(help) = outcome["help"].as_str() {
        return Ok(Some(Answer::Help(help.to_owned())));
    }
    if let Some(failed) = outcome.get("failed") {
        let text = |field: &str| failed[field].as_str().unwrap_or_default();
        return Err(RpcError::new(text("kind"), text("message"), text("hint")));
    }
    let problems = outcome["unknown"]["problems"].as_array().map(Vec::as_slice).unwrap_or_default();
    if problems.is_empty() {
        return Ok(None);
    }
    let text = |problem: &Value, field: &str| problem[field].as_str().unwrap_or_default().to_owned();
    let list = problems.iter().map(|problem| format!("{}: {}", text(problem, "extension"), text(problem, "message")));
    let message =
        format!("no command has this name. These extensions do not work: {}", list.collect::<Vec<_>>().join("; "));
    Err(RpcError::new("usage", message, "see `circus --skill`"))
}

#[derive(Deserialize)]
struct Program {
    /// How many words the command has.
    words: usize,
    file: PathBuf,
    args: Vec<String>,
    env: BTreeMap<String, String>,
}

/// Starts the program in this terminal, in place of `circus` where the system can do that. Gives its exit code.
fn start(program: Value, args: &[OsString]) -> Result<i32, RpcError> {
    let failed = |message: String| RpcError::new("unavailable", message, "");
    let Program { words, file, args: first, env } =
        serde_json::from_value(program).map_err(|error| failed(format!("cannot read what to start: {error}")))?;
    let mut command = process::Command::new(&file);
    command.args(first).args(args.iter().skip(words));
    command.envs(env.into_iter().filter(|(name, _)| std::env::var_os(name).is_none()));
    platform::run_in_place(&mut command).map_err(|error| failed(format!("cannot start {}: {error}", file.display())))
}

/// What `circus --help` prints.
pub(super) fn help() -> String {
    let commands = if has_added_some() { listed() } else { Vec::new() };
    let added = commands.iter().filter(|command| !BUILT_IN_WORDS.contains(&command.words[0].as_str()));
    let rows = added.map(|command| format!("  circus {}  {}\n", command.usage, command.description));
    let rows: String = rows.collect();
    if rows.is_empty() { HELP.to_owned() } else { format!("{HELP}\nCommands of extensions:\n{rows}") }
}

/// The commands of the extensions that are on. Nothing starts a core for them, so without one the list is empty.
pub(super) fn listed() -> Vec<Command> {
    let Ok(paths) = Paths::from_env() else { return Vec::new() };
    if client::connect_existing(&paths).is_none() {
        return Vec::new();
    }
    let mut path = "/commands".to_owned();
    if let Ok(folder) = std::env::current_dir() {
        path += &format!("?folder={}", encoded(&folder.to_string_lossy()));
    }
    if let Some(terminal) = client::terminal_id() {
        path += &format!("&terminal={}", encoded(&terminal));
    }
    let mut listed = ask_host(&paths, "GET", &path, None).unwrap_or_default();
    serde_json::from_value(listed["commands"].take()).unwrap_or_default()
}

/// A part of an address. A folder can have any character.
fn encoded(text: &str) -> String {
    let encode = |byte: u8| match byte {
        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => char::from(byte).to_string(),
        _ => format!("%{byte:02X}"),
    };
    text.bytes().map(encode).collect()
}

/// What the project of the caller changes. Nothing starts a core for it, so without one only the extensions for all
/// projects are there.
#[derive(Default, Deserialize)]
pub(super) struct Here {
    pub extensions: Vec<OfProject>,
    /// The names of all extensions that are off here.
    pub off: Option<Vec<String>>,
}

/// An extension of the project that the user trusts.
#[derive(Deserialize)]
pub(super) struct OfProject {
    pub name: Name,
    pub id: String,
    pub folder: PathBuf,
}

pub(super) fn here() -> Here {
    let (Ok(paths), Ok(folder)) = (Paths::from_env(), std::env::current_dir()) else { return Here::default() };
    if client::connect_existing(&paths).is_none() {
        return Here::default();
    }
    let asking = json!({ "folder": folder, "terminal": client::terminal_id() });
    let here = ask_host(&paths, "POST", "/extensions/here", Some(&asking)).ok();
    here.and_then(|here| serde_json::from_value(here).ok()).unwrap_or_default()
}

/// Whether the user, the interface or a project added an extension that can have commands.
fn has_added_some() -> bool {
    let of_user = std::env::home_dir().map(|home| home.join(FOLDER));
    let of_interface = Paths::from_env().ok().map(|paths| crate::agents::brought(&paths));
    let has_entries = |folder| std::fs::read_dir(folder).is_ok_and(|mut entries| entries.next().is_some());
    let of_project = || Paths::from_env().is_ok_and(|paths| trusts_some(&crate::agents::folder(&paths)));
    of_user.into_iter().chain(of_interface).any(has_entries) || of_project()
}

#[cfg(test)]
mod tests {
    use super::BUILT_IN_WORDS;
    use std::{fs, path::Path};

    /// A command with another word works only where the user or the interface added an extension.
    #[test]
    fn every_built_in_command_begins_with_a_known_word() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../agent-host/src/extensions/commands/built-in");
        for extension in fs::read_dir(folder).unwrap() {
            let code = fs::read_to_string(extension.unwrap().path().join("core.ts")).unwrap();
            let after = |call| code.split(call).skip(1);
            for command in after("core.addCommand").chain(after("core.addProgram")) {
                // The types of the arguments can stand before the name.
                let name = command.split('"').nth(1).unwrap();
                let word = name.split(' ').next().unwrap();
                assert!(BUILT_IN_WORDS.contains(&word), "{word}");
            }
        }
    }
}
