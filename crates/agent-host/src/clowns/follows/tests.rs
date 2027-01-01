use std::{env, fs, path::Path, process, sync::Arc};

use serde_json::json;

use super::*;
use crate::{
    clowns::Opening,
    history::{Conversation, Item},
    journal::Journal,
    routines::ROUTINES,
    work::Work,
};

fn clowns(folder: &Path) -> Clowns {
    let journal = Arc::new(Journal::create(&folder.join("journal")).unwrap());
    let work = Arc::new(Work::new(folder.join("work.sqlite"), &[CLOWNS, ROUTINES], journal));
    Clowns::new(work, folder.join("clowns"))
}

fn history() -> Store {
    let store = Store::open(Path::new(":memory:")).unwrap();
    let update =
        json!({ "sessionUpdate": "user_message", "messageId": "u", "content": [{ "type": "text", "text": "Plum" }] });
    let item = Item::new("messageId/u".to_owned(), &update, None);
    store.save(Conversation { agent: "pi", session: "old" }, &[item]).unwrap();
    store
}

/// What the agent gets after the text of the user. Then it answers with this, if it answers.
fn says(clowns: &Clowns, store: &Store, session: &str, words: &str, answer: Option<Value>) -> Option<String> {
    let prompt = json!([{ "type": "text", "text": words }]);
    let mut message =
        json!({ "id": 7, "method": "session/prompt", "params": { "sessionId": session, "prompt": prompt } });
    clowns.add_history("fake", &mut message, store, UNKNOWN_SIZE).unwrap();
    if let Some(mut answer) = answer {
        answer["id"] = 7.into();
        clowns.hear("fake", &answer).unwrap();
    }
    message["params"]["prompt"][1]["text"].as_str().map(str::to_owned)
}

#[test]
fn a_new_agent_gets_the_conversation_once_also_after_a_refusal_and_a_restart() {
    let folder = env::temp_dir().join(format!("clown-follows-{}", process::id()));
    fs::create_dir_all(&folder).unwrap();
    let store = history();
    let params = json!({ "_meta": { FOLLOWS: [{ "agent": "pi", "session": "old" }] } });
    let ok = || Some(json!({ "result": {} }));
    let refused = || Some(json!({ "error": { "message": "No credits" } }));

    let first = clowns(&folder);
    first.opened("fake", "new", &Opening::new(&params, None)).unwrap();
    assert_eq!(says(&first, &store, "new", "/compact", ok()), None, "a command takes no other text");
    assert!(says(&first, &store, "new", "Hello", refused()).unwrap().contains("Plum"));
    assert!(says(&first, &store, "new", "Hello", None).unwrap().contains("Plum"));
    assert_eq!(says(&first, &store, "new", "And?", None), None, "the first message can still bring it");
    first.ended("fake", "new");
    drop(first);

    let second = clowns(&folder);
    second.opened("fake", "fork", &Opening::new(&json!({ "sessionId": "new" }), None)).unwrap();
    assert!(says(&second, &store, "fork", "Hello", ok()).unwrap().contains("Plum"), "a fork owes it too");
    assert!(says(&second, &store, "new", "Hello", ok()).unwrap().contains("Plum"));
    assert_eq!(says(&second, &store, "new", "And?", ok()), None);

    // It was in the chat before, so it knows the beginning itself.
    let back = |former: Value| json!({ "_meta": { FOLLOWS: former } });
    let (own, pi) = (json!({ "agent": "fake", "session": "new" }), json!({ "agent": "pi", "session": "old" }));
    second.resumes("fake", "new", &back(json!([own, pi]))).unwrap();
    second.resumes("fake", "new", &json!({})).unwrap();
    assert!(says(&second, &store, "new", "I am back", ok()).unwrap().contains("Plum"), "a later resume takes it away");
    second.resumes("fake", "new", &back(json!([pi, own]))).unwrap();
    assert_eq!(says(&second, &store, "new", "I am back", ok()), None, "nobody said anything after it");

    second.opened("fake", "plain", &Opening::new(&json!({}), None)).unwrap();
    assert_eq!(says(&second, &store, "plain", "Hello", ok()), None);
}
