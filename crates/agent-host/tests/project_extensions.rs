//! The extensions in the folders of projects: nothing of them counts before the user trusts them, and then only in their
//! project.

mod common;

use std::{
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};

use agent_host::{
    clowns::{CLOWNS, Clowns},
    extensions::{
        Extensions, Switches,
        commands::{Commands, Context, Outcome, Reach, Request},
        projects::Scope,
    },
    history::Store,
    instructions::{INSTRUCTIONS, Instructions},
    journal::Journal,
    keeper::Keepers,
    list::{Chat, List},
    memory::MEMORY,
    routines::ROUTINES,
    server::{self, extensions::Scopes},
    summaries::{Settings, SettingsFile},
    tasks::TASKS,
    work::Work,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use common::{exchange, hosts::Folder};

/// The projects `shop`, `web` in it, and `garden`, each with a folder of its name and a chat of its name.
struct Circus {
    folder: Folder,
    settings: Arc<SettingsFile>,
    commands: Commands,
    scopes: Scopes,
}

impl Circus {
    /// The user has the extension `board` for all projects.
    fn new(name: &str) -> Self {
        let folder = Folder::new(name);
        let file = |name: &str| folder.0.join(name);
        let board = json!({ "circus": { "name": "board", "instructions": ["Show the board."] } });
        write(&file(".circus/extensions/board/package.json"), &board.to_string());
        let script = "export default (core) => {
            core.addCommand('board', { description: 'A test', run: async () => 'The board' });
            core.on('rest', () => ({ text: 'The board rests' }));
        };";
        write(&file(".circus/extensions/board/core.ts"), script);
        let settings = Arc::new(SettingsFile::open(&file("settings.json")).unwrap());
        let list = Arc::new(List::new(file("list.sqlite")));
        let journal = Arc::new(Journal::create(&file("journal")).unwrap());
        let work = Arc::new(Work::new(file("work.sqlite"), &[CLOWNS, INSTRUCTIONS, MEMORY, ROUTINES, TASKS], journal));
        let clowns = Arc::new(Clowns::new(work.clone(), file("clowns")));
        let store = Arc::new(Store::open(&file("history.sqlite")).unwrap());
        let instructions = Instructions::new(work, settings.clone(), list.clone(), store, None, clowns);
        for (project, parent, place) in
            [("shop", None, "shop"), ("web", Some("shop"), "web"), ("garden", None, "garden")]
        {
            fs::create_dir_all(file(place)).unwrap();
            // As the windows leave it after the first chat on this computer.
            let fields = json!({ "name": project, "folder": file(place), "lastLaunch": { "machine": "laptop-wsl" } });
            change(
                &list,
                &json!({ "op": "add", "id": project, "kind": "project", "parent": parent, "fields": fields }),
            );
            let identity = json!(["", "fake", project]).to_string();
            let row = format!("chat-{project}");
            change(
                &list,
                &json!({ "op": "add", "id": row, "kind": "chat", "parent": project, "identity": identity, "fields": { "name": "Chat" } }),
            );
        }
        // On Windows, the keepers need a file there. None of them starts here.
        write(&file("circus"), "");
        let reach = Reach { core: file("circus"), host: file("host.sock") };
        let commands = Commands::open_in(file(".circus/extensions"), &file("host"), settings.clone(), reach).unwrap();
        let scopes = Scopes {
            extensions: Extensions::open_in(folder.0.clone(), file("host/extensions.json")),
            settings: settings.clone(),
            instructions: Arc::new(instructions),
            list,
            keepers: Keepers::new("circus".to_owned(), &file("circus"), file("sessions")).unwrap(),
        };
        Self { folder, settings, commands, scopes }
    }

    /// Puts an extension with instructions and a command, which both say this text, into the folder of a project.
    fn add(&self, project: &str, extension: &str, text: &str) -> PathBuf {
        let folder = self.folder.0.join(project).join(".circus/extensions").join(extension);
        let package = json!({ "circus": { "name": extension, "title": "Mine", "instructions": [text] } });
        write(&folder.join("package.json"), &package.to_string());
        let run = format!("{{ description: 'A test', run: async () => '{text}' }}");
        write(&folder.join("core.ts"), &format!("export default (core) => core.addCommand('{extension}', {run});"));
        dunce::canonicalize(folder).unwrap()
    }

    fn switches(&self, project: &str) -> Switches {
        let (instructions, chat) = (self.scopes.instructions.clone(), chat_of(project));
        Switches::new(self.scopes.extensions.clone(), self.settings.clone())
            .within(move || instructions.around(Some(&chat), None, &[]).unwrap())
    }

    /// What the agent of the chat in this project reads.
    fn told(&self, project: &str) -> String {
        self.switches(project).instructions().unwrap_or_default()
    }

    async fn scope(&self, project: &str) -> Scope {
        self.scopes.clone().of_chat(chat_of(project)).await.unwrap()
    }

    /// The text of a command that the agent of this project runs, or nothing if there is no such command.
    async fn run(&self, project: &str, command: &str) -> Option<String> {
        let context = Context { folder: self.folder.0.clone(), terminal: None, caller: "test".to_owned() };
        let request = Request { argv: vec![command.to_owned()], context };
        match self.commands.run(request, &self.scope(project).await).await {
            Outcome::Done { text, .. } => Some(text),
            Outcome::Unknown { problems } if problems.is_empty() => None,
            other => panic!("{command}: {other:?}"),
        }
    }

    fn trust(&self, folder: &Path, answer: Option<bool>) {
        self.settings.trust_extension(folder.to_path_buf(), answer).unwrap();
    }

    fn choose(&self, project: &str, extension: &str, choice: Option<bool>) {
        self.settings.switch_extension(project, &extension.to_owned().try_into().unwrap(), choice).unwrap();
    }

    async fn serve(&self) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let router = server::extensions::router(self.scopes.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        address
    }
}

fn write(path: &PathBuf, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn change(list: &List, change: &Value) {
    let operation = json!({ "id": uuid::Uuid::now_v7().to_string(), "name": "test", "changes": [change] });
    list.change(serde_json::from_value(operation).unwrap()).unwrap();
}

fn chat_of(project: &str) -> Chat {
    Chat { agent: "fake".to_owned(), session: project.to_owned() }
}

fn body(answer: &str) -> Value {
    let (_, body) = answer.split_once("\r\n\r\n").unwrap();
    serde_json::from_str(body).unwrap_or_else(|error| panic!("{error}: {answer}"))
}

#[tokio::test]
async fn nothing_of_an_extension_counts_before_the_trust_and_after_its_end() {
    let circus = Circus::new("project-trust");
    let notes = circus.add("shop", "notes", "Take notes");
    for answer in [None, Some(false)] {
        circus.trust(&notes, answer);
        assert!(!circus.told("shop").contains("Take notes"));
        assert_eq!(circus.run("shop", "notes").await, None);
    }

    circus.trust(&notes, Some(true));
    assert!(circus.told("shop").contains("Take notes"));
    assert_eq!(circus.run("shop", "notes").await.as_deref(), Some("Take notes"));
    // Agents write these files, so an edit needs no new answer.
    circus.add("shop", "notes", "Write notes");
    assert!(circus.told("shop").contains("Write notes"));
    assert_eq!(circus.run("shop", "notes").await.as_deref(), Some("Write notes"));

    circus.trust(&notes, None);
    assert!(!circus.told("shop").contains("Write notes"));
    assert_eq!(circus.run("shop", "notes").await, None);
    // A Pi can work on since the time with the trust.
    let switch = circus.switches("shop").current().into_iter().find(|switch| switch.name == "notes").unwrap();
    assert_eq!((switch.on, &*switch.instructions), (false, ""));
}

#[tokio::test]
async fn an_extension_works_only_in_its_project_and_in_those_inside_it() {
    let circus = Circus::new("project-scope");
    let of_shop = circus.add("shop", "notes", "Notes of the shop");
    let of_garden = circus.add("garden", "notes", "Notes of the garden");
    circus.trust(&of_shop, Some(true));
    assert!(!circus.told("garden").contains("Notes of"));
    circus.trust(&of_garden, Some(true));

    for (project, own, other) in [("shop", "shop", "garden"), ("web", "shop", "garden"), ("garden", "garden", "shop")] {
        let (own, other) = (format!("Notes of the {own}"), format!("Notes of the {other}"));
        let told = circus.told(project);
        assert!(told.contains(&own) && !told.contains(&other), "{project}: {told}");
        assert_eq!(circus.run(project, "notes").await, Some(own));
    }
    let id = |scope: Scope| scope.added[0].id();
    assert_ne!(id(circus.scope("shop").await), id(circus.scope("garden").await));
    assert_eq!(id(circus.scope("shop").await), id(circus.scope("web").await));
}

#[tokio::test]
async fn a_project_has_its_own_choice_and_the_others_keep_the_one_for_all() {
    let circus = Circus::new("project-choice");
    let has_board = |project: &str| circus.told(project).contains("Show the board.");
    circus.choose("shop", "board", Some(false));
    assert_eq!(["shop", "web", "garden"].map(has_board), [false, false, true]);
    circus.choose("web", "board", Some(true));
    assert_eq!(["shop", "web", "garden"].map(has_board), [false, true, true]);

    circus.choose("shop", "board", None);
    circus.settings.set(Settings { extensions_off: vec!["board".to_owned()], ..circus.settings.get() }).unwrap();
    assert_eq!(["shop", "web", "garden"].map(has_board), [false, true, false]);

    // An agent with the text for all projects hears only of the difference.
    let switches = Switches::new(circus.scopes.extensions.clone(), circus.settings.clone());
    let projects = |project| circus.scopes.instructions.projects_around(Some(&chat_of(project)), None).unwrap();
    assert!(switches.of_projects(&projects("web")).unwrap().contains("Show the board."));
    assert_eq!(switches.of_projects(&projects("garden")), None);

    // It is stored with the other settings of the host.
    let after = SettingsFile::open(&circus.folder.0.join("settings.json")).unwrap();
    assert_eq!(after.get(), circus.settings.get());
    circus.settings.forget_projects(&["web".to_owned()]).unwrap();
    assert_eq!(["shop", "web", "garden"].map(has_board), [false; 3]);
}

#[tokio::test]
async fn the_core_half_of_an_extension_for_all_projects_follows_the_choice_of_each() {
    let circus = Circus::new("project-choice-core");
    circus.choose("shop", "board", Some(false));
    circus.choose("web", "board", Some(true));
    for (is_off_for_all, garden) in [(false, Some("The board")), (true, None)] {
        let extensions_off = if is_off_for_all { vec!["board".to_owned()] } else { Vec::new() };
        circus.settings.set(Settings { extensions_off, ..circus.settings.get() }).unwrap();
        for (project, expected) in [("shop", None), ("web", Some("The board")), ("garden", garden)] {
            let scope = circus.scope(project).await;
            assert_eq!(circus.run(project, "board").await.as_deref(), expected, "{project}");
            let listed = circus.commands.list(&scope).await.unwrap().commands;
            let has_board = listed.iter().any(|command| command.extension.to_string() == "board");
            assert_eq!(has_board, expected.is_some(), "{project}");
            let heard = circus.commands.tell("rest", &json!({}), &scope).await.unwrap();
            assert_eq!(heard.iter().any(|said| said["text"] == "The board rests"), expected.is_some(), "{project}");
        }
    }
}

#[tokio::test]
async fn an_extension_of_a_project_cannot_take_the_name_of_one_for_all_projects() {
    let circus = Circus::new("project-names");
    for name in ["board", "tasks"] {
        let folder = circus.add("shop", name, "I take its place");
        circus.trust(&folder, Some(true));
    }
    assert!(!circus.told("shop").contains("I take its place"));
    assert!(circus.told("shop").contains("Show the board."));
    assert!(circus.scope("shop").await.added.is_empty());
}

#[tokio::test]
async fn a_window_learns_of_each_extension_and_answers_only_for_those_that_are_there() {
    let circus = Circus::new("project-window");
    let notes = circus.add("shop", "notes", "Take notes");
    circus.add("garden", "board", "Mine");
    write(&circus.folder.0.join("garden/.circus/extensions/broken/package.json"), "{");
    let address = circus.serve().await;
    let all = body(&exchange(address, "GET", "/extensions/projects", "", "").await);
    let short = |one: &Value| json!([one["project"], one["name"], one["trusted"], one["is_taken"]]);
    let extensions: Vec<_> = all["extensions"].as_array().unwrap().iter().map(short).collect();
    assert_eq!(extensions, [json!(["garden", "board", null, true]), json!(["shop", "notes", null, false])]);
    assert_eq!(all["problems"][0]["extension"], "broken");

    let trust = |folder: Value| json!({ "folder": folder, "trusted": true }).to_string();
    let nowhere = exchange(address, "PUT", "/extensions/trust", "", &trust(json!("/nowhere"))).await;
    assert!(nowhere.starts_with("HTTP/1.1 4"), "{nowhere}");
    let trusted =
        exchange(address, "PUT", "/extensions/trust", "", &trust(all["extensions"][1]["folder"].clone())).await;
    assert!(trusted.starts_with("HTTP/1.1 204"), "{trusted}");
    assert_eq!(circus.settings.get().extensions_trusted.get(&notes), Some(&true));
}
