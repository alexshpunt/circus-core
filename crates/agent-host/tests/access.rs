//! Who can read the projects of the user.

mod common;

use std::sync::Arc;

use agent_host::{
    agents::Protocol,
    extensions::Extensions,
    history::{About, Conversation, Owner},
    journal::Journal,
    keeper::Keepers,
    list::{
        Access::{self, Open, Private, Unknown},
        CLOWNS, Caller, Chat, ClownChat, Folder as ListFolder, List, Reads, View,
    },
    schema::Schema,
    server::Host,
    summaries::SettingsFile,
};
use rusqlite::Connection;
use serde_json::{Value, json};

use common::{
    ask, empty_history,
    hosts::{Folder, Hosts},
    serve,
};

/// Each project has a chat `in-<project>`:
/// ```text
/// shop
///   secret (private)
///     plans
///       deep (private)
///   web
/// other
/// ```
const PROJECTS: [(&str, Option<&str>, bool); 6] = [
    ("shop", None, false),
    ("secret", Some("shop"), true),
    ("plans", Some("secret"), false),
    ("deep", Some("plans"), true),
    ("web", Some("shop"), false),
    ("other", None, false),
];

struct Core {
    list: List,
    folder: Folder,
}

impl Core {
    fn new(name: &str) -> Self {
        let core = Self::empty(name);
        for (id, parent, is_private) in PROJECTS {
            core.change(json!({
                "op": "add", "id": id, "kind": "project", "parent": parent, "fields": { "private": is_private },
            }));
            core.add_chat(&format!("in-{id}"), Some(id));
        }
        core
    }

    fn empty(name: &str) -> Self {
        let folder = Folder::new(&format!("access-{name}"));
        Self { list: List::new(folder.0.join("list.sqlite")), folder }
    }

    fn change(&self, change: Value) {
        let id = uuid::Uuid::now_v7().to_string();
        let operation = json!({ "id": id, "name": "test", "changes": [change] });
        let answer = self.list.change(serde_json::from_value(operation).unwrap()).unwrap();
        assert_eq!(answer.result["results"][0].get("skipped"), None);
    }

    fn add_chat(&self, session: &str, parent: Option<&str>) {
        let identity = json!(["", "pi", session]).to_string();
        let row = format!("row-{session}");
        self.change(json!({ "op": "add", "id": row, "kind": "chat", "parent": parent, "identity": identity }));
    }

    fn move_to(&self, row: &str, parent: Option<&str>) {
        self.change(json!({ "op": "move", "id": row, "parent": parent }));
    }

    fn remove(&self, row: &str) {
        self.change(json!({ "op": "remove", "id": row }));
    }

    fn view(&self) -> View {
        self.list.view(Vec::new(), Vec::new()).unwrap()
    }

    /// What an agent in the project `other` can do with this chat.
    fn outsider_reads(&self, session: &str) -> Access {
        self.view().chat(&agent("in-other"), &chat(session))
    }
}

fn chat(session: &str) -> Chat {
    Chat { agent: "pi".to_owned(), session: session.to_owned() }
}

fn agent(session: &str) -> Caller {
    Caller::Agent(chat(session))
}

#[test]
fn each_caller_reads_only_what_it_may() {
    let core = Core::new("callers");
    let homes = [("clown", CLOWNS), ("clown-in-secret", "secret")];
    let view = core.view().with_homes(
        homes.map(|(session, home)| ClownChat { chat: chat(session), project: home.to_owned(), present: None }).into(),
    );
    let usual = ["shop", "web", "other"].as_slice();
    let all = ["shop", "secret", "plans", "deep", "web", "other"].as_slice();
    let but_deep = ["shop", "secret", "plans", "web", "other"].as_slice();
    let callers = [
        ("the user", Caller::User, all),
        ("an agent of a usual project", agent("in-other"), usual),
        ("an agent of the project around a private one", agent("in-shop"), usual),
        ("an agent of a private project", agent("in-secret"), but_deep),
        ("an agent of a project inside a private one", agent("in-plans"), but_deep),
        ("an agent of a private project inside a private one", agent("in-deep"), all),
        ("an agent that is not in the list", agent("in-nothing"), usual),
        ("a caller that nobody knows", Caller::Unknown, usual),
        ("a clown in no project", agent("clown"), usual),
        ("a clown in a private project", agent("clown-in-secret"), but_deep),
    ];
    for (name, caller, readable) in callers {
        for (project, ..) in PROJECTS {
            let expected = if readable.contains(&project) { Open } else { Private };
            assert_eq!(view.project(&caller, project), expected, "{name} reads the project {project}");
            let session = format!("in-{project}");
            assert_eq!(view.chat(&caller, &chat(&session)), expected, "{name} reads the chat {session}");
        }
        assert_eq!(view.has_closed_to(&caller), readable != all, "{name} hears that something was left out");
    }
}

#[test]
fn a_list_without_a_private_project_leaves_nothing_out() {
    let core = Core::empty("usual");
    core.change(json!({ "op": "add", "id": "shop", "kind": "project" }));
    assert!(!core.view().has_closed_to(&Caller::Unknown));
}

#[test]
fn a_chat_follows_its_project_at_once() {
    let core = Core::new("move");
    assert_eq!(core.outsider_reads("in-web"), Open);
    core.move_to("row-in-web", Some("plans"));
    assert_eq!(core.outsider_reads("in-web"), Private);
    assert_eq!(core.view().project(&agent("in-web"), "secret"), Open);
    core.move_to("row-in-web", None);
    assert_eq!(core.outsider_reads("in-web"), Open);
    assert_eq!(core.view().project(&agent("in-web"), "secret"), Private);

    core.move_to("web", Some("secret"));
    assert_eq!(core.view().project(&Caller::Unknown, "web"), Private);
    core.change(json!({ "op": "set", "id": "secret", "fields": { "private": null } }));
    assert_eq!(core.view().project(&Caller::Unknown, "web"), Open);
}

#[test]
fn a_removed_chat_stays_as_closed_as_its_project() {
    let core = Core::new("removed");
    core.remove("row-in-plans");
    core.remove("row-in-web");
    assert_eq!((core.outsider_reads("in-plans"), core.outsider_reads("in-web")), (Private, Open));
    core.remove("secret");
    for session in ["in-secret", "in-plans", "in-deep"] {
        assert_eq!(core.outsider_reads(session), Private, "{session}");
        assert_eq!(core.view().chat(&Caller::User, &chat(session)), Open);
    }
    core.change(json!({ "op": "set", "id": "shop", "fields": { "private": true } }));
    assert_eq!(core.outsider_reads("in-web"), Private, "its project still has the switch");

    core.add_chat("again", Some("other"));
    core.remove("row-again");
    core.change(json!({ "op": "add", "id": "vault", "kind": "project", "fields": { "private": true } }));
    let identity = json!(["", "pi", "again"]).to_string();
    core.change(json!({ "op": "add", "id": "row-2", "kind": "chat", "parent": "vault", "identity": identity }));
    assert_eq!(core.outsider_reads("again"), Private, "the row in the list counts");
    core.remove("row-2");
    assert_eq!(core.outsider_reads("again"), Private, "the last removed row counts");
}

#[test]
fn an_unknown_chat_is_open_only_to_the_user_and_to_itself() {
    let core = Core::new("unknown");
    let (view, lost) = (core.view(), chat("lost"));
    for caller in [agent("in-shop"), agent("in-secret"), Caller::Unknown] {
        assert_eq!(view.chat(&caller, &lost), Unknown, "{caller:?}");
        assert_eq!(view.project(&caller, "no-project"), Unknown, "{caller:?}");
    }
    assert_eq!((view.chat(&Caller::User, &lost), view.chat(&agent("lost"), &lost)), (Open, Open));
}

#[test]
fn a_chat_on_another_machine_is_as_closed_as_its_project() {
    let core = Core::new("afar");
    for (session, project) in [("far", "shop"), ("far-secret", "secret")] {
        let elsewhere = json!(["laptop", "pi", session]).to_string();
        core.change(json!({ "op": "add", "id": session, "kind": "chat", "parent": project, "identity": elsewhere }));
    }
    assert_eq!((core.outsider_reads("far"), core.outsider_reads("far-secret")), (Open, Private));
    let view = core.view();
    assert_eq!(view.chat(&agent("far"), &chat("in-secret")), Private);
    assert_eq!(view.chat(&agent("far-secret"), &chat("in-secret")), Open);
}

#[test]
fn a_closed_helper_without_a_row_is_where_its_owner_was() {
    let core = Core::new("closed");
    let store = empty_history();
    let about = |owner: &str| About {
        owner: Some(Owner { agent: "pi".to_owned(), session: owner.to_owned() }),
        ..About::default()
    };
    store.close(Conversation { agent: "pi", session: "outer" }, &about("in-secret")).unwrap();
    store.close(Conversation { agent: "pi", session: "inner" }, &about("outer")).unwrap();
    let view = core.list.view(Vec::new(), store.closed_chats().unwrap()).unwrap();
    let helper = chat("inner");
    assert_eq!(view.chat(&agent("in-other"), &helper), Private);
    assert_eq!(view.chat(&agent("in-plans"), &helper), Open);
}

#[test]
fn an_older_host_can_use_the_same_file() {
    let mut core = Core::new("older");
    let file = core.folder.0.join("list.sqlite");
    core.list = List::new(core.folder.0.join("nothing"));
    let older = Connection::open(&file).unwrap();
    let columns = ["parent", "identity", "private"].map(|name| format!("ALTER TABLE removed DROP COLUMN {name};"));
    older.execute_batch(&columns.concat()).unwrap();
    let remove = "DELETE FROM rows WHERE id = 'row-in-web'; INSERT OR REPLACE INTO removed (id, rev) VALUES";
    older.execute_batch(&format!("{remove} ('row-in-web', 7)")).unwrap();

    core.list = List::new(file);
    assert_eq!((core.outsider_reads("in-web"), core.outsider_reads("in-shop")), (Unknown, Open));
    // Now with the new columns.
    older
        .execute_batch("DELETE FROM rows WHERE id = 'web'; INSERT OR REPLACE INTO removed (id, rev) VALUES ('web', 8)")
        .unwrap();
    assert_eq!(core.view().project(&Caller::Unknown, "web"), Unknown);
    core.remove("secret");
    assert_eq!(core.outsider_reads("in-secret"), Private);
}

#[test]
fn new_work_begins_in_the_folder_of_the_nearest_project() {
    let core = Core::new("folder");
    let set = |id: &str, fields: Value| core.change(json!({ "op": "set", "id": id, "fields": fields }));
    let folder = |id: &str| core.list.folder_of(id).unwrap();
    assert_eq!(folder("plans"), ListFolder::Unknown);
    set("secret", json!({ "folder": "/work/secret" }));
    assert_eq!(folder("plans"), ListFolder::Here("/work/secret".to_owned()));
    set("plans", json!({ "folder": "", "lastLaunch": { "folder": "/work/plans" } }));
    assert_eq!(folder("plans"), ListFolder::Here("/work/plans".to_owned()));
    set("plans", json!({ "lastLaunch": { "folder": "/work/plans", "machine": "laptop-wsl" } }));
    assert_eq!(folder("plans"), ListFolder::Here("/work/plans".to_owned()), "the windows call this computer so");
    set("plans", json!({ "lastLaunch": { "folder": "/work/plans", "machine": "studio" } }));
    assert_eq!(folder("plans"), ListFolder::Elsewhere);
}

#[tokio::test]
async fn the_core_knows_an_agent_by_its_terminal_and_a_helper_by_its_owner() {
    let hosts = Hosts::new("access", Protocol::PiRpc, "fake-pi.mjs");
    let core = Core::new("terminals");
    let journal = Arc::new(Journal::create(&core.folder.0.join("journal")).unwrap());
    let settings = Arc::new(SettingsFile::open(&core.folder.0.join("settings.json")).unwrap());
    let spec = hosts.agent();
    let keepers: Keepers = spec.keepers.clone().unwrap();
    let host =
        Host::new(vec![spec], Extensions::default(), journal, Arc::new(Schema::pinned()), empty_history(), settings);
    let address = serve(host).await;
    let start = async |owner: &Value| {
        let wanted = json!({ "folder": core.folder.0, "agent": "fake", "owner": owner });
        serde_json::from_str::<Value>(&ask(address, "POST", "/helpers", &wanted.to_string()).await).unwrap()
    };
    let owner = start(&Value::Null).await;
    let helper = start(&owner["terminal"]).await;
    let caller = |chat: &Value| Caller::in_terminal(&keepers, chat["terminal"].as_str());
    let named = |chat: &Value| Chat { agent: "fake".to_owned(), session: chat["session"].as_str().unwrap().to_owned() };

    assert_eq!(caller(&helper), Caller::Agent(named(&helper)));
    assert_eq!(Caller::in_terminal(&keepers, Some("no terminal")), Caller::Unknown);
    assert_eq!(Caller::in_terminal(&keepers, None), Caller::Unknown);

    // No window gave the helper a row yet.
    let identity = json!(["", "fake", owner["session"]]).to_string();
    core.change(json!({ "op": "add", "id": "owner", "kind": "chat", "parent": "secret", "identity": identity }));
    let view = core.list.view(keepers.helpers().unwrap(), Vec::new()).unwrap();
    assert_eq!(view.project(&caller(&helper), "secret"), Open);
    assert_eq!(view.chat(&agent("in-other"), &named(&helper)), Private);
    core.move_to("owner", Some("other"));
    let view = core.list.view(keepers.helpers().unwrap(), Vec::new()).unwrap();
    assert_eq!(view.project(&caller(&helper), "secret"), Private);
    assert_eq!(view.chat(&agent("in-other"), &named(&helper)), Open);
    ask(address, "POST", "/agents/fake/stop", "").await;
}

#[test]
fn the_former_sessions_of_a_chat_are_in_its_place_and_count_as_its_own() {
    let core = Core::new("former-sessions");
    let identity = json!(["", "pi", "now"]).to_string();
    let former = json!([{ "harness": "pi", "session": "before", "until": "2027-01-01T10:00:00Z" }]);
    core.change(json!({
        "op": "add", "id": "row-now", "kind": "chat", "parent": "secret", "identity": identity,
        "fields": { "former": former },
    }));
    let view = core.view();
    assert_eq!(view.chat(&agent("in-other"), &chat("before")), Private);
    assert_eq!(view.chat(&agent("in-secret"), &chat("before")), Open);
    assert!(view.lets_read(&agent("now"), &chat("before"), Reads::Own));
    assert!(!view.lets_read(&agent("in-secret"), &chat("before"), Reads::Own));
}

#[test]
fn a_clown_reads_its_former_chats_as_its_own_one() {
    let core = Core::new("former");
    let of = |session: &str, present| ClownChat { chat: chat(session), project: CLOWNS.to_owned(), present };
    let view = core.view().with_homes(vec![of("now", None), of("before", Some(chat("now")))]);
    assert!(view.lets_read(&agent("now"), &chat("before"), Reads::Own));
    assert!(!view.lets_read(&agent("in-other"), &chat("before"), Reads::Own));
}
