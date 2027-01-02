//! The commands that extensions add to `circus`, in a real Node.js.

mod common;

use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use agent_host::{
    extensions::{
        Extensions, Interface,
        brought::Brought,
        commands::{Commands, Context, Outcome, Reach, Request},
        projects::Scope,
    },
    platform,
    summaries::{Settings, SettingsFile},
};
use axum::{
    Json, Router,
    http::StatusCode,
    routing::{get, post},
};
use serde_json::{Value, json};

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

/// Herdr Core gives the host a pipe on Windows.
fn host_socket(folder: &Path) -> PathBuf {
    if cfg!(windows) {
        return format!(r"\\.\pipe\{}", folder.file_name().unwrap().display()).into();
    }
    folder.join("host.sock")
}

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
        let reach = Reach { core: folder.join("circus"), host: host_socket(&folder) };
        let commands =
            Commands::open_in(folder.join("extensions"), &folder.join("host"), settings.clone(), reach).unwrap();
        Self { folder, settings, commands: Arc::new(commands) }
    }

    /// Takes the calls that the extensions make to the host.
    fn answer_with(&self, answers: Router) {
        let host = platform::listen(&host_socket(&self.folder)).unwrap();
        tokio::spawn(async move { axum::serve(host, answers).await });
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

    /// The interface brings these extensions.
    fn bring(&self, brought: Value) {
        let extensions = Extensions::open_in(self.folder.clone(), self.folder.join("host/extensions.json"));
        let brought: Vec<Brought> = serde_json::from_value(brought).unwrap();
        extensions.bring(&brought, &Interface::default(), 1).unwrap();
    }

    async fn run(&self, line: &str) -> Outcome {
        self.run_in(None, line).await
    }

    async fn run_in(&self, terminal: Option<&str>, line: &str) -> Outcome {
        let terminal = terminal.map(str::to_owned);
        let context = Context { folder: self.folder.clone(), terminal, caller: "ppid:1".into() };
        let argv = line.split(' ').map(str::to_owned).collect();
        self.commands.run(Request { argv, context }, &self.scope()).await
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

    /// The caller is in no project.
    fn scope(&self) -> Scope {
        Scope { added: Vec::new(), off: self.settings.get().extensions_off }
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
    assert!(group.contains("circus board add <title>") && group.contains("circus board ls"), "{group}");
    assert!(home.broken("card").await.is_empty());
}

#[tokio::test]
async fn a_replaced_command_names_the_new_one() {
    let home = Home::new("replaced");
    for (old, new) in [
        ("agents done", "circus work done"),
        ("agents rename Login", "circus work TITLE"),
        ("tasks take CIR-1", "circus work --task NUMBER"),
        ("tasks done CIR-1 --verification Seen", "circus work done --verification TEXT"),
    ] {
        let Outcome::Failed { kind, hint, .. } = home.run(old).await else { panic!("{old} works") };
        assert_eq!(kind, "usage", "{old}");
        assert!(hint.contains(new), "{old}: {hint}");
    }
}

#[tokio::test]
async fn an_extension_runs_the_command_of_another_one() {
    let home = Home::new("run");
    home.write("board", BOARD);
    home.add("twice", "return core.run(['board', 'add', 'Milk', '--urgent'], context);");
    home.add("nobody", "return core.run(['card'], context);");
    let Outcome::Done { text, json } = home.run("twice").await else { panic!("the command failed") };
    assert_eq!((text.as_str(), &json["args"]["urgent"]), ("Added Milk", &json!(true)));
    assert_eq!(json["context"]["folder"], json!(home.folder));
    assert_eq!(home.failure("nobody").await.0, "not_found");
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
    let answers = Router::new()
        .route("/json", get(async || Json(json!([1]))))
        .route("/text", get(async || "{ plain"))
        .route("/refused", get(async || (StatusCode::BAD_REQUEST, "no")));
    home.answer_with(answers);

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
    // SAFETY: nextest gives each test a process of its own, and no other thread reads the environment now.
    unsafe { env::set_var("HC_EXTENSION_LOAD_MS", "4000") };
    let home = Home::new("hang");
    home.add("good", "return 'good';");
    home.write("bad", "for (;;);");
    assert_eq!(home.text("good").await, "good");
    assert_eq!(home.broken("bad").await, ["bad"]);
}

/// As on a busy computer.
#[tokio::test]
async fn one_that_loads_slowly_works() {
    let home = Home::new("slow");
    let wait = "await new Promise((done) => setTimeout(done, 12_000));";
    let command = "core.addCommand('slow', { description: 'A test', run: () => 'slow' })";
    home.write("slow", &format!("{wait} export default (core) => {command};"));
    assert_eq!(home.text("slow").await, "slow");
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
        let commands: Value = serde_json::to_value(home.commands.list(&home.scope()).await.unwrap()).unwrap();
        let commands = commands["commands"].as_array().unwrap().clone();
        commands.into_iter().map(|command| command["usage"].as_str().unwrap().to_owned()).collect::<Vec<_>>()
    };
    let is_of_helpers = |usage: &String| usage.starts_with("agents start") || usage == "agents profiles";
    let (helpers, mut others): (Vec<_>, Vec<_>) = owner().await.into_iter().partition(is_of_helpers);
    assert_eq!(helpers.len(), 2, "{helpers:?}");
    home.add("helpers", "return 'mine';");
    others.insert(0, "helpers".to_owned());
    assert_eq!(owner().await, others);
}

#[tokio::test]
async fn a_built_in_extension_of_an_older_version_goes_away() {
    let home = Home::new("older");
    let host = home.folder.join("host");
    let old = host.join("built-in/voice");
    fs::create_dir_all(&old).unwrap();
    fs::write(old.join("core.ts"), "export default () => {};").unwrap();
    let reach = Reach { core: home.folder.join("circus"), host: home.folder.join("host.sock") };
    Commands::open_in(home.folder.join("extensions"), &host, home.settings.clone(), reach).unwrap();
    assert!(!old.exists());
    assert!(host.join("built-in/helpers/core.ts").exists());
}

#[tokio::test]
async fn an_extension_of_the_interface_has_its_commands_without_a_window() {
    let home = Home::new("brought");
    let bring = |word: &str| {
        let main = "import { word } from './words/one.ts';
            export default (core) => core.addCommand('smile', { description: 'A test', run: () => word });";
        let package = r#"{ "circus": { "name": "smile", "core": "./main.ts" } }"#;
        let word = format!("export const word: string = '{word}';");
        let files = json!({ "package.json": package, "main.ts": main, "words/one.ts": word });
        home.bring(json!([{ "name": "smile", "files": files }, { "name": "quiet" }]));
    };
    bring("one");
    assert_eq!(home.text("smile").await, "one");
    bring("two");
    assert_eq!(home.text("smile").await, "two");

    home.turn_off(&["smile"]);
    assert!(home.broken("smile").await.is_empty());
    home.turn_off(&[]);
    home.add("smile", "return 'mine';");
    assert_eq!(home.text("smile").await, "mine");
    fs::remove_dir_all(home.folder.join("extensions/smile")).unwrap();
    assert_eq!(home.text("smile").await, "two");

    // Each new window brings them again, and Node.js goes on.
    let file = home.folder.join("host/brought/smile/main.ts");
    let changed = || fs::metadata(&file).unwrap().modified().unwrap();
    let before = changed();
    bring("two");
    assert_eq!(changed(), before);
    home.bring(json!([{ "name": "smile" }]));
    assert!(home.broken("smile").await.is_empty());
}

#[tokio::test]
async fn one_of_the_interface_that_kills_node_is_out_until_it_changes() {
    let home = Home::new("brought-kills");
    let bring = |code: &str| {
        let main = format!(
            "export default (core) => core.addCommand('smile', {{ description: 'A test', run: async () => {{ {code} }} }});"
        );
        home.bring(json!([{ "name": "smile", "files": { "core.ts": main } }]));
    };
    bring("process.kill(process.pid, 'SIGKILL'); await new Promise(() => {});");
    assert_eq!(home.failure("smile").await.0, "extension_failed");
    assert_eq!(home.broken("smile").await, ["smile"]);
    bring("return 'good';");
    assert_eq!(home.text("smile").await, "good");
}

#[test]
fn a_file_stays_in_the_folder_of_its_extension() {
    for path in ["../other/core.ts", "/tmp/core.ts", "a/../../core.ts", ""] {
        let brought = json!({ "name": "smile", "files": { path: "" } });
        assert!(serde_json::from_value::<Brought>(brought).is_err(), "{path}");
    }
}

/// Makes the script the program `circus` of the folder.
fn write_core(folder: &Path, script: &str) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let program = folder.join("circus");
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(windows)]
    {
        fs::write(folder.join("circus.mjs"), script).unwrap();
        fs::copy(common::hosts::CORE, folder.join("circus.exe")).unwrap();
    }
}

#[tokio::test]
async fn an_extension_knows_the_chat_of_the_agent_that_calls_it() {
    let home = Home::new("chat");
    // An agent runs in t1 and in t3, and its command runs in t2. The host knows only the agent in t1.
    let core = r#"#!/usr/bin/env node
        let line = "";
        process.stdin.on("data", (part) => (line += part)).on("end", () => {
          const { terminal } = JSON.parse(line).params;
          const result = terminal === "t2" ? { parent: "t1" } : { status: "working" };
          console.log(JSON.stringify({ id: 1, result }));
        });"#;
    write_core(&home.folder, core);
    let chat = json!({ "agent": "claude", "session": "s1", "title": "A title" });
    home.answer_with(Router::new().route("/terminals/t1/chat", get(async || Json(chat))));
    home.add("where", "return { text: 'here', json: { chat: await core.ownChat(context) } };");

    let own = json!({ "agent": "claude", "session": "s1" });
    for (terminal, expected) in [(Some("t2"), own), (Some("t3"), Value::Null), (None, Value::Null)] {
        let Outcome::Done { json, .. } = home.run_in(terminal, "where").await else { panic!("{terminal:?} failed") };
        assert_eq!(json["chat"], expected, "{terminal:?}");
    }
}

#[tokio::test]
async fn people_see_on_the_desktop_which_chat_works_there() {
    let home = Home::new("desktop");
    // Three agents: with a title, without one, and without a chat.
    let core = r#"#!/usr/bin/env node
        process.stdin.resume().on("end", () => console.log(JSON.stringify({ id: 1, result: { status: "working" } })));"#;
    write_core(&home.folder, core);
    let chat = |title: Value| {
        let chat = json!({ "agent": "claude", "session": "s1", "title": title });
        get(async || Json(chat))
    };
    let chats = Router::new().route("/terminals/t1/chat", chat(json!("Fix the login")));
    home.answer_with(chats.route("/terminals/t2/chat", chat(Value::Null)));
    let bin = home.folder.join("host/programs/bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(bin.join(if cfg!(windows) { "desktop.mjs" } else { "desktop" }), "").unwrap();

    for (terminal, title) in [("t1", Some("Fix the login")), ("t2", None), ("t3", None)] {
        let Outcome::Program { env, .. } = home.run_in(Some(terminal), "desktop").await else { panic!("{terminal}") };
        assert_eq!(env.get("DESKTOP_AXI_TITLE").map(String::as_str), title, "{terminal}");
        assert_eq!(env.get("DESKTOP_AXI_NUMBER").map(String::as_str), Some(terminal));
    }
}

#[tokio::test]
async fn an_extension_keeps_a_key_that_only_the_user_can_read() {
    let home = Home::new("keys");
    let code = "
        process.env.HOME = process.env.USERPROFILE = context.folder;
        const before = await core.keys.get('gifs');
        await core.keys.set('gifs', 'secret');
        const kept = await core.keys.get('gifs');
        await core.keys.set('other', 'more');
        await core.keys.set('other', undefined);
        return `${before} ${kept} ${await core.keys.get('other')}`;";
    home.add("keep", code);
    assert_eq!(home.text("keep").await, "undefined secret undefined");
    let file = home.folder.join(".circus/keep-keys.json");
    let kept: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(kept.as_object().unwrap().keys().collect::<Vec<_>>(), ["gifs"]);
    // On Windows the file has the rights of the folder of the user.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[tokio::test]
async fn the_user_chooses_who_searches_the_web_among_the_services_with_a_key() {
    let home = Home::new("search-services");
    let code = "
        process.env.HOME = context.folder;
        globalThis.fetch = async (url, { headers }) => {
            const isRight = Object.values(headers).some((value) => value.endsWith('right'));
            // Brave has this status for each answer, also for a wrong key.
            if (url.includes('brave')) {
                return Response.json(isRight ? {} : { error: { code: 'SUBSCRIPTION_TOKEN_INVALID' } }, { status: 422 });
            }
            return Response.json({ balance: 1200 }, { status: isRight ? 200 : 403 });
        };";
    home.add("stand-in", code);
    home.text("stand-in").await;

    assert_eq!(home.failure("search-services use brave").await.0, "no_key");
    for service in ["serper", "brave"] {
        assert_eq!(home.failure(&format!("search-services connect {service} --key wrong")).await.0, "bad_key");
        home.text(&format!("search-services connect {service} --key right")).await;
    }
    let first = async || home.text("search-services show").await.lines().next().unwrap().to_owned();
    assert!(first().await.starts_with("Serper"), "a second key does not change who searches");
    home.text("search-services use brave").await;
    assert!(first().await.starts_with("Brave"));
    assert!(home.text("search-services credit").await.contains("1,200"));
    home.text("search-services forget brave").await;
    assert!(first().await.starts_with("Serper"));
}

#[tokio::test]
async fn a_program_reads_its_words_itself_and_starts_in_the_terminal_of_the_caller() {
    let home = Home::new("program");
    let start = "async ({ folder }) => ({ file: '/bin/echo', args: ['-n'], env: { FOLDER: folder } })";
    let program = format!("{{ description: 'Repeat', start: {start} }}");
    home.write("repeat", &format!("export default (core) => core.addProgram('say again', {program});"));
    for line in ["say again", "say again --help", "say again --unknown word"] {
        let Outcome::Program { words, file, args, env } = home.run(line).await else { panic!("{line}") };
        assert_eq!((words, file, args), (2, PathBuf::from("/bin/echo"), vec!["-n".to_owned()]));
        assert_eq!(env["FOLDER"], home.folder.to_str().unwrap());
    }

    home.write(
        "broken",
        "export default (core) => core.addProgram('broken', { description: 'B', start: () => ({}) });",
    );
    assert_eq!(home.failure("broken").await.0, "extension_failed");
}

#[tokio::test]
async fn a_program_of_circus_that_is_not_installed_tells_why() {
    let home = Home::new("not-installed");
    let (kind, _) = home.failure("linear issues list").await;
    assert_eq!(kind, "unavailable");

    let bin = home.folder.join("host/programs/bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(bin.join("linear.failed"), "no space").unwrap();
    assert!(home.failure("linear").await.1.contains("no space"));

    let command = bin.join(if cfg!(windows) { "linear.mjs" } else { "linear" });
    fs::write(&command, "").unwrap();
    let Outcome::Program { file, args, .. } = home.run("linear").await else { panic!("it is there") };
    // On Windows, Node.js runs the command.
    let started = args.first().map_or(file, PathBuf::from);
    // macOS has its temporary files behind a link.
    assert_eq!(started.canonicalize().unwrap(), command.canonicalize().unwrap());
}

#[tokio::test]
async fn an_agent_searches_the_history_with_times_that_a_person_writes() {
    let home = Home::new("history");
    write_core(&home.folder, "console.log(JSON.stringify({ result: {} }));");
    let answer = async |Json(asked): Json<Value>| {
        Json(json!({ "hits": [], "count": 0, "chats": 0, "notes": [], "asked": asked }))
    };
    home.answer_with(Router::new().route("/history/search", post(answer)));

    let line = "history search port 5432 --failed --limit 5 --since 2d --until 2026-12-24T18:30Z";
    let Outcome::Done { json, .. } = home.run(line).await else { panic!("the search failed") };
    let asked = &json["asked"];
    assert_eq!(asked["words"], json!(["port", "5432"]));
    assert_eq!((&asked["failed"], &asked["limit"]), (&json!(true), &json!(5)));
    assert_eq!(asked["until"], "2026-12-24T18:30:00.000Z");
    let since: jiff::Timestamp = asked["since"].as_str().unwrap().parse().unwrap();
    let hours = jiff::Timestamp::now().duration_since(since).as_hours();
    assert!((47..=48).contains(&hours), "{hours}");

    for wrong in ["--since yesterday", "--since 5", "--limit many", "--failed --messages"] {
        assert_eq!(home.failure(&format!("history search port {wrong}")).await.0, "invalid_params", "{wrong}");
    }
}

#[tokio::test]
async fn a_clown_gives_its_file_to_the_host_as_an_icon() {
    let home = Home::new("clown-icon");
    let set = |Json(wanted): Json<Value>| async move { Json(json!({ "id": "c1", "name": wanted["icon"] })) };
    home.answer_with(Router::new().route("/clowns/icon", post(set)));
    fs::write(home.folder.join("me.svg"), "<svg/>").unwrap();
    fs::write(home.folder.join("me.txt"), "me").unwrap();

    let picture = home.folder.join("me.svg");
    let Outcome::Done { json, .. } = home.run(&format!("clowns icon {}", picture.display())).await else {
        panic!("the command failed")
    };
    assert_eq!(json, json!({ "id": "c1", "name": "data:image/svg+xml;base64,PHN2Zy8+" }));
    let text = home.folder.join("me.txt");
    assert!(!matches!(home.run(&format!("clowns icon {}", text.display())).await, Outcome::Done { .. }));
}

#[tokio::test]
async fn an_extension_hears_that_an_agent_rests_and_one_that_fails_does_not_stop_the_others() {
    let home = Home::new("hears");
    home.write("broken", "export default (core: any) => core.on('rest', () => { throw new Error('no') });");
    home.write(
        "notes",
        "export default (core: any) => {
           core.on('rest', ({ byUser, session }: any) => (byUser ? { from: 'Notes', text: session } : undefined));
         };",
    );
    let rest = |by_user| json!({ "agent": "pi", "session": "one", "byUser": by_user });
    let said = home.commands.tell("rest", &rest(true), &home.scope()).await.unwrap();
    assert_eq!(json!(said), json!([{ "from": "Notes", "text": "one" }]));
    assert_eq!(home.commands.tell("rest", &rest(false), &home.scope()).await.unwrap(), Vec::<Value>::new());
}
