//! The commands that extensions add to `hc`, in a real Node.js.
#![cfg(unix)]

mod common;

use std::{env, fs, path::PathBuf, process::Command, sync::Arc};

use agent_host::{
    extensions::commands::{Commands, Context, Outcome, Reach, Request},
    summaries::{Settings, SettingsFile},
};
use axum::{Json, Router, http::StatusCode, routing::get};
use serde_json::{Value, json};
use tokio::net::UnixListener;

use common::hosts::until;

const BOARD: &str = "
    type Args = { title: string; tag?: string[]; urgent?: boolean };
    export default (core: any) => {
      core.addCommand('board add <title>', {
        description: 'Add a card',
        options: { tag: { value: 'TAG', multiple: true, description: 'A tag' }, urgent: { description: 'Now' } },
        run: async (args: Args, context: any) => ({ text: `Added ${args.title}`, json: { args, context } }),
      });
      core.addCommand('board ls', { description: 'List the cards', run: () => 'No cards' });
    };";

/// The extensions of one user.
struct Home {
    folder: PathBuf,
    settings: Arc<SettingsFile>,
    commands: Arc<Commands>,
}

impl Home {
    fn new(name: &str) -> Self {
        let folder = env::temp_dir().join(format!("circus-commands-{name}-{}", std::process::id()));
        fs::create_dir_all(folder.join("extensions")).unwrap();
        let settings = Arc::new(SettingsFile::open(&folder.join("settings.json")).unwrap());
        let reach = Reach { core: "hc".into(), host: folder.join("host.sock") };
        let commands =
            Commands::open_in(folder.join("extensions"), &folder.join("host"), settings.clone(), reach).unwrap();
        Self { folder, settings, commands: Arc::new(commands) }
    }

    fn write(&self, extension: &str, script: &str) {
        let folder = self.folder.join("extensions").join(extension);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("core.ts"), script).unwrap();
    }

    /// An extension with one command of its name, which runs this code.
    fn add(&self, extension: &str, code: &str) {
        let run = format!("{{ description: 'A test', run: async (args, context) => {{ {code} }} }}");
        self.write(extension, &format!("export default (core) => core.addCommand('{extension}', {run});"));
    }

    async fn run(&self, line: &str) -> Outcome {
        let context = Context { folder: self.folder.clone(), terminal: None, caller: "ppid:1".into() };
        let argv = line.split(' ').map(str::to_owned).collect();
        self.commands.run(Request { argv, context }).await
    }

    async fn text(&self, line: &str) -> String {
        match self.run(line).await {
            Outcome::Done { text, .. } | Outcome::Help(text) => text,
            other => panic!("{line}: {other:?}"),
        }
    }

    async fn failure(&self, line: &str) -> (String, String) {
        match self.run(line).await {
            Outcome::Failed { kind, message, .. } => (kind, message),
            other => panic!("{line}: {other:?}"),
        }
    }

    /// The extensions with a problem, for a command that nobody has.
    async fn broken(&self, line: &str) -> Vec<String> {
        match self.run(line).await {
            Outcome::Unknown { problems } => problems.into_iter().map(|problem| problem.extension).collect(),
            other => panic!("{line}: {other:?}"),
        }
    }

    fn turn_off(&self, names: &[&str]) {
        let extensions_off = names.iter().map(|name| (*name).to_owned()).collect();
        self.settings.set(Settings { extensions_off, ..self.settings.get() }).unwrap();
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

#[tokio::test]
async fn a_typescript_file_adds_commands_with_arguments_and_options() {
    let home = Home::new("add");
    home.write("board", BOARD);

    let Outcome::Done { text, json } = home.run("board add --tag a --urgent Milk --tag b").await else {
        panic!("the command failed")
    };
    assert_eq!(text, "Added Milk");
    assert_eq!(json["args"], json!({ "tag": ["a", "b"], "urgent": true, "title": "Milk" }));
    assert_eq!(json["context"], json!({ "folder": home.folder, "terminal": null, "caller": "ppid:1" }));

    for wrong in ["board add", "board add Milk Bread", "board add Milk --colour", "board add Milk --tag"] {
        assert_eq!(home.failure(wrong).await.0, "usage", "{wrong}");
    }
}

#[tokio::test]
async fn help_shows_one_command_or_all_that_begin_with_the_words() {
    let home = Home::new("help");
    home.write("board", BOARD);
    let one = home.text("board add --help").await;
    assert!(one.contains("Add a card") && one.contains("--tag <TAG>"), "{one}");
    let group = home.text("board").await;
    assert!(group.contains("hc board add <title>") && group.contains("hc board ls"), "{group}");
    assert!(home.broken("card").await.is_empty());
}

#[tokio::test]
async fn a_change_works_in_the_next_call_while_the_old_code_finishes() {
    let home = Home::new("change");
    let old = "
        const { existsSync, writeFileSync } = await import('node:fs');
        writeFileSync(`${context.folder}/runs`, '');
        while (!existsSync(`${context.folder}/go`)) await new Promise((done) => setTimeout(done, 10));
        return 'old';";
    home.add("version", old);
    let running = home.text("version");
    let change = async {
        until("the command runs", || home.folder.join("runs").exists()).await;
        home.add("version", "return 'new';");
        assert_eq!(home.text("version").await, "new");
        fs::write(home.folder.join("go"), "").unwrap();
    };
    assert_eq!(tokio::join!(running, change).0, "old");

    fs::remove_dir_all(home.folder.join("extensions/version")).unwrap();
    assert!(home.broken("version").await.is_empty());
}

#[tokio::test]
async fn an_error_names_its_extension_and_the_others_work() {
    let home = Home::new("throw");
    home.add("broken", "throw new Error('no milk');");
    home.add("refuses", "throw Object.assign(new Error('no milk'), { kind: 'not_found' });");
    home.add("exits", "process.exit(0);");
    home.add("prints", "console.log('{}'); return 'printed';");
    let (kind, message) = home.failure("broken").await;
    assert_eq!(kind, "extension_failed");
    assert!(message.contains("broken") && message.contains("no milk"), "{message}");
    assert_eq!(home.failure("refuses").await, ("not_found".to_owned(), "no milk".to_owned()));
    assert_eq!(home.failure("exits").await.0, "extension_failed");
    assert_eq!(home.text("prints").await, "printed");
}

#[tokio::test]
async fn an_extension_asks_the_host_for_json_and_for_text() {
    let home = Home::new("ask");
    let script = "
        export default (core) => core.addCommand('ask <path>', {
          description: 'Ask the host',
          run: async ({ path }) => ({ text: 'asked', json: { answer: await core.host('GET', path) } }),
        });";
    home.write("ask", script);
    let host = UnixListener::bind(home.folder.join("host.sock")).unwrap();
    let answers = Router::new()
        .route("/json", get(async || Json(json!([1]))))
        .route("/text", get(async || "{ plain"))
        .route("/refused", get(async || (StatusCode::BAD_REQUEST, "no")));
    tokio::spawn(async move { axum::serve(host, answers).await });

    for (path, expected) in [("/json", json!([1])), ("/text", json!("{ plain"))] {
        let Outcome::Done { json, .. } = home.run(&format!("ask {path}")).await else { panic!("{path} failed") };
        assert_eq!(json["answer"], expected);
    }
    assert_eq!(home.failure("ask /refused").await, ("invalid_params".to_owned(), "no".to_owned()));
}

#[tokio::test]
async fn one_that_does_not_load_is_named_and_the_others_work() {
    let home = Home::new("load");
    home.add("good", "return 'good';");
    home.write("syntax", "export default (");
    home.write("twice", "export default (core) => core.addCommand('good', { description: 'A', run() {} });");
    home.write("Capital", "export default () => {};");
    assert_eq!(home.text("good").await, "good");
    let mut broken = home.broken("syntax").await;
    broken.sort();
    assert_eq!(broken, ["Capital", "syntax", "twice"]);
}

/// Runs a command that ends Node.js, while a command of another extension runs.
async fn is_out_until_it_changes(name: &str, code: &str) {
    let home = Home::new(name);
    home.add("good", "return 'good';");
    home.add("waits", "await new Promise((done) => setTimeout(done, 60_000));");
    home.add("bad", code);

    let bad = async {
        home.text("good").await;
        home.failure("bad").await
    };
    let ((waits, _), (kind, message)) = tokio::join!(home.failure("waits"), bad);
    assert_eq!((waits.as_str(), kind.as_str()), ("unavailable", "extension_failed"), "{message}");
    assert!(message.contains("bad"), "{message}");

    assert_eq!(home.text("good").await, "good");
    assert_eq!(home.broken("bad").await, ["bad"]);
    home.add("bad", "return 'well again';");
    assert_eq!(home.text("bad").await, "well again");
}

#[tokio::test]
async fn one_that_kills_node_is_out_until_it_changes() {
    is_out_until_it_changes("kill", "process.kill(process.pid, 'SIGKILL');").await;
}

#[tokio::test]
async fn one_with_an_endless_loop_is_out_until_it_changes() {
    is_out_until_it_changes("loop", "for (;;);").await;
}

#[tokio::test]
async fn one_that_fails_in_the_background_is_out_until_it_changes() {
    let code = "setTimeout(() => { throw new Error('late'); }, 10); await new Promise(() => {});";
    is_out_until_it_changes("late", code).await;
}

#[tokio::test]
async fn one_that_hangs_while_it_loads_is_out() {
    let home = Home::new("hang");
    home.add("good", "return 'good';");
    home.write("bad", "for (;;);");
    assert_eq!(home.text("good").await, "good");
    assert_eq!(home.broken("bad").await, ["bad"]);
}

#[tokio::test]
async fn the_switch_takes_the_commands_away() {
    let home = Home::new("switch");
    home.add("good", "return 'good';");
    assert_eq!(home.text("good").await, "good");
    home.turn_off(&["good"]);
    assert!(home.broken("good").await.is_empty());
    home.turn_off(&[]);
    assert_eq!(home.text("good").await, "good");
}

#[tokio::test]
async fn an_extension_of_the_user_stands_in_place_of_a_built_in_one() {
    let home = Home::new("replace");
    let owner = async || {
        let commands: Value = serde_json::to_value(home.commands.list().await.unwrap()).unwrap();
        let commands = commands["commands"].as_array().unwrap().clone();
        commands.into_iter().map(|command| command["usage"].as_str().unwrap().to_owned()).collect::<Vec<_>>()
    };
    let built_in = owner().await;
    let (helpers, others) = built_in.split_at(2);
    assert_eq!(helpers, ["agents start <message>", "agents profiles"]);
    home.add("helpers", "return 'mine';");
    let now = owner().await;
    assert!(now.contains(&"helpers".to_owned()), "{now:?}");
    assert!(others.iter().all(|usage| now.contains(usage)), "{now:?}");
    assert_eq!(now.len(), others.len() + 1);
}

/// The extension itself is TypeScript.
#[test]
fn voice_messages_get_their_text_from_the_chosen_source() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/voice.test.mjs");
    let output = Command::new("node").args(["--test", script]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
}

/// It has several files, so all of them must reach the folder of the host.
#[tokio::test]
async fn a_built_in_extension_with_several_files_runs() {
    let home = Home::new("built-in");
    let Outcome::Help(text) = home.run("voice show --help").await else { panic!("no help") };
    assert!(text.contains("Usage: hc voice show"), "{text}");
    assert!(home.commands.list().await.unwrap().problems.is_empty());
}
