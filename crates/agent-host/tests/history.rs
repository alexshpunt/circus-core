//! Our own history of a conversation, also of one that the agent forgot.

mod common;

use std::{num::NonZeroUsize, path::Path, sync::Arc, thread};

use agent_host::{
    agents::Protocol,
    extensions::{ENTRIES, Extensions},
    history::Recorder,
    journal::{AgentLog, Journal},
    schema::Schema,
    server::Host,
    summaries::SettingsFile,
};
use serde_json::{Value, json};

use common::{Run, ask, empty_history, exchange, fake_agent, hosts::until, records, serve, update};

const SESSION: &str = "0197-forgotten";

fn start_recorder(name: &str, has_dated_replays: bool) -> Arc<Recorder> {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let log = AgentLog::new("fake", Arc::new(Journal::create(&folder).unwrap()));
    let recorder = Recorder::new("fake", empty_history(), log, has_dated_replays);
    Arc::new(recorder)
}

fn replay_request(id: u64) -> Value {
    let params = json!({ "sessionId": SESSION, "replayFrom": { "type": "start" } });
    json!({ "id": id, "method": "session/resume", "params": params })
}

fn chunk(text: &str) -> Value {
    let content = json!({ "type": "text", "text": text });
    let update = json!({ "sessionUpdate": "agent_message_chunk", "messageId": "a1", "content": content });
    json!({ "method": "session/update", "params": { "sessionId": SESSION, "update": update } })
}

/// The model asks for work all the time, also in the moment in which a turn ends.
#[tokio::test]
async fn finished_block_has_all_its_steps() {
    let recorder = start_recorder("history-end-of-turn", false);
    for round in 0..500 {
        let session = format!("s{round}");
        let tell = |update: Value| {
            let params = json!({ "sessionId": session, "update": update });
            recorder.take(&json!({ "method": "session/update", "params": params }));
        };
        let call = |id: &str| {
            tell(json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "status": "completed" }));
        };
        let looks = recorder.clone();
        let look = thread::spawn(move || {
            loop {
                if let Some(work) = looks.next_work(NonZeroUsize::new(10).unwrap()) {
                    looks.keep_line(&work, "Done").unwrap();
                    return work.steps.len();
                }
            }
        });
        call("c1");
        call("c2");
        call("c3");
        tell(json!({ "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn" }));
        assert_eq!(look.join().unwrap(), 3, "round {round}");
    }
}

/// Two windows open the chat, and the agent said something while no host was there.
#[test]
fn second_request_for_a_replay_keeps_what_the_first_one_got() {
    let recorder = start_recorder("history-two-windows", false);
    recorder.sent(&replay_request(1));
    recorder.take_past(&chunk("One "));
    recorder.sent(&replay_request(2));
    assert_eq!(recorder.take(&chunk("two")), Some(Vec::new()));
    let told = recorder.take(&json!({ "id": 1, "result": {} })).unwrap();
    let content = &told[0]["params"]["update"]["content"];
    assert_eq!(text(&content[0]["text"]), "One two", "{told:#?}");
}

/// A chat that opens without its agent must know its cursors too.
#[tokio::test]
async fn pages_have_the_cursors_of_their_answers() {
    let recorder = start_recorder("history-cursors", false);
    let cursor = json!({
        "sessionUpdate": "cursor_update",
        "cursorId": "after:1",
        "anchor": { "type": "agent_message", "messageId": "a1", "position": "after" },
        "capabilities": { "fork": {} },
    });
    recorder.take(&chunk("One"));
    recorder.take(&json!({ "method": "session/update", "params": { "sessionId": SESSION, "update": cursor } }));
    let page = recorder.page(SESSION, None).unwrap();
    let [_, stored] = &page.updates[..] else { panic!("{:#?}", page.updates) };
    for (name, value) in cursor.as_object().unwrap() {
        assert_eq!(&stored[name], value);
    }
}

/// Neither the page of a chat without its agent nor the next replay may show what the agent forgot.
#[tokio::test]
async fn rewound_part_leaves_the_history() {
    let recorder = start_recorder("history-rewind", true);
    let tell = |update: Value| {
        recorder.take(&json!({ "method": "session/update", "params": { "sessionId": SESSION, "update": update } }));
    };
    let user = |id: &str| tell(json!({ "sessionUpdate": "user_message", "messageId": id, "content": [] }));
    let place = |id: &str| {
        tell(json!({
            "sessionUpdate": "cursor_update",
            "cursorId": format!("before {id}"),
            "anchor": { "type": "user_message", "messageId": id, "position": "before" },
            "capabilities": { "rewind": {} },
        }));
    };
    let entry = |id: &str, timestamp: &str| {
        let entries = json!([{ "id": id, "customType": "notes", "timestamp": timestamp }]);
        recorder.take(&json!({ "method": ENTRIES, "params": { "sessionId": SESSION, "entries": entries } }));
    };
    let ids = || -> Vec<String> {
        let updates = recorder.page(SESSION, None).unwrap().updates;
        updates.iter().map(|update| text(&update["messageId"]).to_owned() + text(&update["cursorId"])).collect()
    };
    user("u1");
    entry("old", "2020-01-01T00:00:00Z");
    recorder.take(&chunk("One"));
    user("u2");
    entry("new", "2100-01-01T00:00:00Z");
    place("u1");
    place("u2");
    tell(json!({ "sessionUpdate": "session_rewound", "cursorId": "before u2" }));
    assert_eq!(ids(), ["u1", "a1", "before u1"]);
    let entries = recorder.page(SESSION, None).unwrap().entries;
    assert_eq!(entries.iter().map(|entry| text(&entry["id"])).collect::<Vec<_>>(), ["old"]);

    // The agent takes the other place back too.
    tell(json!({ "sessionUpdate": "cursor_update", "cursorId": "before u1", "capabilities": null }));
    assert_eq!(recorder.page(SESSION, None).unwrap().updates[2]["capabilities"], Value::Null);
}

/// An extension moved a part of the conversation out of the session while no host was there.
#[tokio::test]
async fn whole_replay_takes_back_the_places_that_it_does_not_name() {
    let recorder = start_recorder("history-lost-places", true);
    let tell = |update: Value| {
        recorder.take(&json!({ "method": "session/update", "params": { "sessionId": SESSION, "update": update } }));
    };
    let turn = |id: &str| {
        let meta = json!({ "app.circus/time": "2026-01-01T00:00:00Z" });
        tell(json!({ "sessionUpdate": "user_message", "messageId": id, "content": [], "_meta": meta }));
        tell(json!({
            "sessionUpdate": "cursor_update",
            "cursorId": format!("before {id}"),
            "anchor": { "type": "user_message", "messageId": id, "position": "before" },
            "capabilities": { "fork": {} },
            "_meta": meta,
        }));
    };
    turn("u1");
    turn("u2");
    recorder.sent(&replay_request(1));
    turn("u2");
    recorder.take(&json!({ "id": 1, "result": {} }));
    let updates = recorder.page(SESSION, None).unwrap().updates;
    let offers: Vec<_> = updates
        .iter()
        .filter(|update| update["sessionUpdate"] == "cursor_update")
        .map(|update| (text(&update["cursorId"]), !update["capabilities"].is_null()))
        .collect();
    assert_eq!(offers, [("before u1", false), ("before u2", true)]);
}

/// The host loses the agent during a replay, and the request gets its error only after that.
#[tokio::test]
async fn text_from_a_broken_replay_is_stored_once() {
    let recorder = start_recorder("history-broken-replay", true);
    recorder.sent(&replay_request(1));
    recorder.take(&chunk("One "));
    recorder.session_ended(SESSION);
    recorder.take(&json!({ "id": 1, "error": { "message": "The agent exited" } }));

    // The next process tells the message again from its beginning.
    recorder.sent(&replay_request(2));
    recorder.take(&chunk("One "));
    recorder.take(&chunk("two"));
    recorder.take(&json!({ "id": 2, "result": {} }));
    let stored = recorder.page(SESSION, None).unwrap().updates;
    let blocks = stored[0]["content"].as_array().unwrap();
    let answer: String = blocks.iter().map(|block| text(&block["text"])).collect();
    assert_eq!((stored.len(), answer.as_str()), (1, "One two"));
}

#[tokio::test]
async fn conversation_that_the_agent_forgot_is_still_there() {
    let store = empty_history();
    let start = |name| {
        let agent = fake_agent(Protocol::PiRpc, "fake-pi.mjs");
        Run::start_with_history(name, agent, store.clone())
    };

    let first = start("history-first").await;
    first.resume(SESSION).await;
    let question = first.work_until_the_question(SESSION, "Go").await;
    // Pi tells the place before the message while it works. If it ended at once, its answer could come first.
    first.wait_for(|record| update(record)["sessionUpdate"] == "cursor_update").await;
    first.accept(&question);
    wait_for_places(&first).await;
    first.agent.stop().await;

    let second = start("history-second").await;
    second.resume(SESSION).await;
    let records = second.records();
    let told: Vec<_> = records
        .iter()
        .map(update)
        .filter(|update| !update["_meta"]["app.circus/time"].is_null())
        .map(|update| (text(&update["sessionUpdate"]), text(&update["content"][0]["text"])))
        .collect();
    assert_eq!(
        told,
        [
            ("user_message", "Go"),
            ("agent_thought", "Hm"),
            ("tool_call_update", ""),
            // The place before the message comes when the answer begins.
            ("cursor_update", ""),
            ("agent_message", "Done"),
            ("cursor_update", ""),
        ]
    );

    let call = records.iter().map(update).find(|update| update["toolCallId"] == "t1").unwrap();
    assert_eq!(call["status"], "completed");
    assert_eq!(call["rawInput"], json!({ "path": "a.txt" }));
    assert_eq!(call["_meta"]["app.circus/durationMs"], 4);
    assert!(call["_meta"]["app.circus/inputChunk"].is_null());

    let complete = records.iter().map(update).find(|update| update["sessionUpdate"] == "replay_complete").unwrap();
    assert_eq!(complete["_meta"], json!({ "app.circus/history": { "before": null } }));

    let older = second.agent.page(SESSION, Some("messageId/a400/0")).unwrap();
    // The message, the thought, the call and the place before the message.
    assert_eq!(older.updates.len(), 4);
    assert_eq!(older.before, None);

    second.check_causes();
    assert!(second.problems().is_empty(), "{:#?}", second.problems());
    second.agent.stop().await;
}

#[tokio::test]
async fn page_comes_without_the_agent() {
    let store = empty_history();
    let agent = fake_agent(Protocol::PiRpc, "fake-pi.mjs");
    let run = Run::start_with_history("history-asleep", agent, store.clone()).await;
    run.resume(SESSION).await;
    run.work(SESSION).await;
    wait_for_places(&run).await;
    run.agent.stop().await;

    // It would start for a message only.
    let mut broken = fake_agent(Protocol::PiRpc, "fake-pi.mjs");
    broken.command = vec!["circus-no-such-program".to_owned()];
    let folder = run.folder.join("host");
    let journal = Arc::new(Journal::create(&folder).unwrap());
    let settings = Arc::new(SettingsFile::open(&folder.join("settings.json")).unwrap());
    let schema = Arc::new(Schema::pinned());
    let host = Host::new(vec![broken], Extensions::default(), journal.clone(), schema, store, settings);
    let address = serve(host).await;
    let page = async |session| {
        let request = json!({ "session": session }).to_string();
        let answer = ask(address, "POST", "/agents/fake/history", &request).await;
        serde_json::from_str::<Value>(&answer).unwrap()
    };

    let known = page(SESSION).await;
    let told: Vec<_> = known["updates"].as_array().unwrap().iter().collect();
    let is_cursor = |update: &&&Value| update["sessionUpdate"] == "cursor_update";
    assert_eq!((told.len(), told.iter().filter(is_cursor).count()), (6, 2));
    // Pi can tell the place before the message of the user earlier or later than the answer.
    assert!(told.iter().any(|update| update["content"][0]["text"] == "Done"), "{told:#?}");
    assert_eq!(known["before"], Value::Null);

    assert_eq!(page("none").await["updates"], json!([]));
    assert_eq!(records(&journal), Vec::<Value>::new());
}

/// The interface asks for them for many chats at once, and most of these sleep.
#[tokio::test]
async fn blocks_of_all_chats_come_at_once_with_and_without_the_agent() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("history-blocks");
    let store = empty_history();
    let start = async |name: &str| {
        let journal = Arc::new(Journal::create(&folder.join(name)).unwrap());
        let settings = Arc::new(SettingsFile::open(&folder.join(name).join("settings.json")).unwrap());
        let agent = fake_agent(Protocol::PiRpc, "fake-pi.mjs");
        let schema = Arc::new(Schema::pinned());
        let host = Host::new(vec![agent], Extensions::default(), journal.clone(), schema, store.clone(), settings);
        (serve(host).await, journal)
    };
    let blocks = async |address| {
        let sessions = [SESSION, "0197-quiet"].map(|session| json!({ "agent": "fake", "session": session }));
        let request = json!({ "language": "notes", "sessions": sessions }).to_string();
        serde_json::from_str::<Value>(&ask(address, "POST", "/blocks", &request).await).unwrap()
    };

    let (address, journal) = start("awake").await;
    let send = async |message: Value| {
        ask(address, "POST", "/agents/fake/messages", &message.to_string()).await;
    };
    let told = async |matches: &dyn Fn(&Value) -> bool| {
        until("the agent tells it", || records(&journal).iter().any(matches)).await;
        records(&journal).into_iter().find(matches).unwrap()
    };
    let session = json!({ "sessionId": SESSION, "cwd": std::env::temp_dir() });
    send(json!({ "jsonrpc": "2.0", "id": 1, "method": "session/resume", "params": session })).await;
    told(&|record| record["message"]["id"] == 1 && record["message"]["result"].is_object()).await;
    let prompt = json!({ "sessionId": SESSION, "prompt": [{ "type": "text", "text": "Give a block, then more" }] });
    send(json!({ "jsonrpc": "2.0", "id": 2, "method": "session/prompt", "params": prompt })).await;
    let question = told(&|record| record["message"]["method"] == "elicitation/create").await;
    let answer = json!({ "action": "accept", "content": { "answer": true } });
    send(json!({ "jsonrpc": "2.0", "id": question["message"]["id"], "result": answer })).await;
    told(&|record| update(record)["stopReason"].is_string()).await;

    // The history can still wait with the last words.
    let awake = blocks(address).await;
    let messages = awake[0]["messages"].as_array().unwrap();
    // A message of an extension is no answer of the user.
    assert_eq!(messages.len(), 2, "{awake:#}");
    assert_eq!(messages[0]["text"], "Look:\n\n```notes\nA\n```");
    assert_eq!(messages[0]["from_user"], false);
    assert_eq!((&messages[1]["text"], &messages[1]["from_user"]), (&json!("Fine"), &json!(true)));
    assert_eq!(awake[1], json!({ "agent": "fake", "session": "0197-quiet", "messages": [] }));
    ask(address, "POST", "/agents/fake/stop", "").await;

    let (address, journal) = start("asleep").await;
    assert_eq!(blocks(address).await, awake);
    assert_eq!(records(&journal), Vec::<Value>::new());
}

#[tokio::test]
async fn blocks_of_a_language_with_a_strange_name_are_refused() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("history-strange");
    let journal = Arc::new(Journal::create(&folder).unwrap());
    let settings = Arc::new(SettingsFile::open(&folder.join("settings.json")).unwrap());
    let schema = Arc::new(Schema::pinned());
    let host = Host::new(Vec::new(), Extensions::default(), journal, schema, empty_history(), settings);
    let address = serve(host).await;
    for language in ["", "-notes", "Notes", "notes') > 0; --"] {
        let request = json!({ "language": language, "sessions": [] }).to_string();
        let answer = exchange(address, "POST", "/blocks", "", &request).await;
        assert!(answer.starts_with("HTTP/1.1 422"), "{language}: {answer}");
    }
}

/// Pi tells the place of the answer after the end of the work.
async fn wait_for_places(run: &Run) {
    let is_place = |record: &Value| update(record)["sessionUpdate"] == "cursor_update";
    until("the place of the answer", || run.records().into_iter().filter(is_place).count() == 2).await;
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}
