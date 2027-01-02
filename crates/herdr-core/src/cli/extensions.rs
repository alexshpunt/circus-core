//! The commands that extensions add to `circus`. The agent host runs them. A command of this program always wins, because
//! only what it does not know comes here.

use super::agents::ask_host;
use super::{HELP, Out, caller, client, manual};
use crate::paths::Paths;
use crate::platform;
use crate::rpc::RpcError;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Command;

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
const REPOSITORY: &str = "https://github.com/alexshpunt/circus-core/blob/develop";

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
    let mut command = Command::new(&file);
    command.args(first).args(args.iter().skip(words));
    command.envs(env.into_iter().filter(|(name, _)| std::env::var_os(name).is_none()));
    platform::run_in_place(&mut command).map_err(|error| failed(format!("cannot start {}: {error}", file.display())))
}

/// What `circus --help` prints.
pub(super) fn help() -> String {
    let rows = listed().into_iter().map(|(usage, description)| format!("  circus {usage}  {description}\n"));
    let rows: String = rows.collect();
    if rows.is_empty() { HELP.to_owned() } else { format!("{HELP}\nCommands of extensions:\n{rows}") }
}

/// What `circus --skill extensions` prints: how to add a command, and the interface for it.
pub(super) fn guide() -> String {
    let steps = manual::extension_steps();
    let steps = steps.splitn(3, "---").last().unwrap_or_default().trim_start();
    // Outside the repository only full addresses lead to its files.
    format!("{steps}\n{}", manual::extension_interface().replace("](../", &format!("]({REPOSITORY}/")))
}

/// What `circus --skill` prints.
pub(super) fn skill() -> String {
    let rows = listed().into_iter().map(|(usage, description)| {
        let description = description.replace('|', "\\|").replace('\n', " ");
        format!("| `circus {usage}` | {description} |\n")
    });
    let rows: String = rows.collect();
    if rows.is_empty() {
        return manual::manual().into_owned();
    }
    format!(
        "{}\n## Commands of extensions\n\n\
        Your user or the interface added these commands. They work like the ones above, and `circus <command> --help` shows the options.\n\n\
        | Command | What it does |\n| --- | --- |\n{rows}",
        manual::manual()
    )
}

/// The usage and the description of each command that the manual does not name. The manual must open without a core
/// too, so a problem only makes this list empty.
fn listed() -> Vec<(String, String)> {
    let Ok(paths) = Paths::from_env() else { return Vec::new() };
    if !has_added_some() || client::connect_existing(&paths).is_none() {
        return Vec::new();
    }
    let listed = ask_host(&paths, "GET", "/commands", None).unwrap_or_default();
    let commands = listed["commands"].as_array().cloned().unwrap_or_default();
    let manual = manual::manual();
    let is_new = |command: &&Value| {
        let words: Vec<_> = command["words"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        !manual.split(&format!("`circus {}", words.join(" "))).skip(1).any(|after| after.starts_with(['`', ' ']))
    };
    let text = |command: &Value, field: &str| command[field].as_str().unwrap_or_default().to_owned();
    commands.iter().filter(is_new).map(|command| (text(command, "usage"), text(command, "description"))).collect()
}

/// Whether the user or the interface added an extension that can have commands.
fn has_added_some() -> bool {
    let of_user = std::env::home_dir().map(|home| home.join(FOLDER));
    let of_interface = Paths::from_env().ok().map(|paths| crate::agents::brought(&paths));
    let has_entries = |folder| std::fs::read_dir(folder).is_ok_and(|mut entries| entries.next().is_some());
    of_user.into_iter().chain(of_interface).any(has_entries)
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
