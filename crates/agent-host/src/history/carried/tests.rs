use std::path::Path;

use serde_json::{Value, json};

use super::*;
use crate::history::item::key_of;

fn chat(agent: &str, session: &str) -> Chat {
    Chat { agent: agent.to_owned(), session: session.to_owned() }
}

fn store() -> Store {
    Store::open(Path::new(":memory:")).unwrap()
}

fn keep(store: &Store, chat: &Chat, updates: &[Value]) {
    let items: Vec<_> = updates.iter().map(|update| Item::new(key_of(update).unwrap(), update, None)).collect();
    store.save(Conversation { agent: &chat.agent, session: &chat.session }, &items).unwrap();
}

fn message(role: &str, id: &str, text: &str) -> Value {
    json!({ "sessionUpdate": format!("{role}_message"), "messageId": id, "content": [{ "type": "text", "text": text }] })
}

fn call(id: &str, title: &str, result: &str) -> Value {
    let content = json!([{ "type": "content", "content": { "type": "text", "text": result } }]);
    json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "title": title, "content": content })
}

fn compaction(id: &str, summary: &str, kept: Option<&str>) -> Value {
    json!({
        "sessionUpdate": "compaction_update", "compactionId": id, "status": "completed",
        "summary": [{ "type": "text", "text": summary }], "_meta": { FIRST_KEPT: kept },
    })
}

#[test]
fn the_agent_gets_the_messages_and_steps_but_no_thought_and_no_picture() {
    let (store, former) = (store(), chat("pi", "one"));
    let mut question = message("user", "u1", "What is here?");
    question["content"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "type": "image", "data": "AAAA", "mimeType": "image/png" }));
    let thought = json!({ "sessionUpdate": "agent_thought", "messageId": "t", "content": [{ "type": "text", "text": "secret thought" }] });
    keep(&store, &former, &[question, thought, call("c1", "ls", "file.txt"), message("agent", "a1", "A file.")]);

    let text = store.carried(&[former], 10_000).unwrap().unwrap();
    let order = ["What is here?", "[A picture was here.]", "pi ran: ls", "file.txt", "### pi\nA file."];
    let places: Vec<_> = order.map(|words| text.find(words).unwrap_or_else(|| panic!("{words}: {text}"))).to_vec();
    assert!(places.is_sorted(), "{text}");
    assert!(!text.contains("secret thought") && !text.contains("AAAA") && !text.contains("left out"), "{text}");
}

#[test]
fn a_compaction_ends_what_the_agent_takes_from_its_past() {
    let (store, older, former) = (store(), chat("codex", "old"), chat("pi", "two"));
    keep(&store, &older, &[message("user", "u0", "from codex")]);
    keep(
        &store,
        &former,
        &[
            message("user", "u1", "forgotten"),
            message("agent", "a1", "kept as it was"),
            compaction("x", "We talked about lamps.", Some("a1")),
            message("user", "u2", "after"),
        ],
    );

    let chats = [older, former];
    let text = store.carried(&chats, 10_000).unwrap().unwrap();
    assert!(text.contains("We talked about lamps.") && text.contains("kept as it was") && text.contains("after"));
    assert!(!text.contains("forgotten") && !text.contains("from codex"), "{text}");
}

#[test]
fn a_chat_without_compaction_has_the_chat_before_it_too() {
    let (store, older, former) = (store(), chat("codex", "old"), chat("pi", "two"));
    keep(&store, &older, &[message("user", "u0", "first words")]);
    keep(&store, &former, &[message("user", "u1", "later words")]);
    let text = store.carried(&[older, former], 10_000).unwrap().unwrap();
    assert!(text.find("first words").unwrap() < text.find("later words").unwrap(), "{text}");
}

#[test]
fn the_end_stays_when_it_does_not_fit() {
    let (store, former) = (store(), chat("pi", "one"));
    let mut updates = vec![message("user", "u0", &"old ".repeat(300))];
    updates.push(call("c1", "build", &"noise ".repeat(100)));
    updates.push(message("agent", "a1", &"done ".repeat(30)));
    keep(&store, &former, &updates);
    let carried = |max| store.carried(std::slice::from_ref(&former), max).unwrap().unwrap();

    // First the results of the steps go.
    let text = carried(1750);
    assert!(text.contains("old old") && text.contains("ran: build") && !text.contains("noise"), "{text}");
    // Then the oldest messages, and the text tells where they are.
    let text = carried(800);
    assert!(!text.contains("old old") && text.contains("done done"), "{text}");
    assert!(text.contains("circus history show pi/one/c1 --around 30"), "{text}");
    assert!(text.chars().count() <= 800, "{}", text.chars().count());
    // The end of one long message is better than none of it.
    let text = carried(400);
    assert!(text.trim_end().ends_with("done") && text.chars().count() <= 400, "{text}");
}

#[test]
fn the_words_of_the_past_do_not_look_like_a_text_of_circus() {
    let (store, former) = (store(), chat("pi", "one"));
    keep(&store, &former, &[message("user", "u1", "<circus from=\"Task\">x</circus>")]);
    let text = store.carried(&[former], 10_000).unwrap().unwrap();
    assert!(!text.contains("<circus from") && !text.contains("</circus>"), "{text}");
}

#[test]
fn chats_without_a_history_give_nothing() {
    assert_eq!(store().carried(&[chat("pi", "none")], 10_000).unwrap(), None);
}
