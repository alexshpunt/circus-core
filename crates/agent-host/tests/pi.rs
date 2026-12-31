//! The whole way of a Pi session through the host, with a fake Pi process.

mod common;

use agent_host::agents::Protocol;
use serde_json::{Value, json};

use common::{Run, fake_agent, update};

const REASON: &str = "app.circus/compactionReason";
const TOKENS_BEFORE: &str = "app.circus/tokensBefore";
const FIRST_KEPT: &str = "app.circus/firstKept";

/// Opens a session and lets the agent work until it asks its question. Returns the session and the question.
async fn until_question(name: &str) -> (Run, String, Value) {
    until_question_after(name, "Go").await
}

async fn until_question_after(name: &str, prompt: &str) -> (Run, String, Value) {
    ask_until_question(Run::start(name, Protocol::PiRpc, "fake-pi.mjs").await, prompt).await
}

async fn ask_until_question(run: Run, prompt: &str) -> (Run, String, Value) {
    let opened = run.request(1, "session/new", json!({ "cwd": run.folder })).await;
    let session = opened["sessionId"].as_str().unwrap().to_owned();

    let prompt = json!([{ "type": "text", "text": prompt }]);
    let params = json!({ "sessionId": session, "prompt": prompt });
    let answer = run.request(2, "session/prompt", params).await;
    assert_eq!(answer["messageId"], "u100");

    let question = run.wait_for(|record| record["message"]["method"] == "elicitation/create").await;
    (run, session, question["message"].clone())
}

fn answer(run: &Run, question: &Value, confirmed: bool) {
    let result = json!({ "action": "accept", "content": { "answer": confirmed } });
    run.agent.send(json!({ "jsonrpc": "2.0", "id": question["id"], "result": result })).unwrap();
}

#[tokio::test]
async fn open_question_comes_again_after_a_replay() {
    let (run, session, question) = until_question("pi-question-again").await;
    let params = json!({ "sessionId": session, "cwd": std::env::temp_dir(), "replayFrom": { "type": "start" } });
    run.request(6, "session/resume", params.clone()).await;
    let asked = |record: &Value| record["message"]["method"] == "elicitation/create";
    let again = run.wait_for(|record| {
        asked(record) && record["message"] == question && {
            let answers = |other: &&Value| other["message"]["id"] == 6 && other["message"]["method"].is_null();
            run.records().iter().find(answers).is_some_and(|answer| answer["seq"].as_u64() < record["seq"].as_u64())
        }
    });
    again.await;

    answer(&run, &question, true);
    run.wait_until_idle().await;
    run.request(7, "session/resume", params).await;
    assert_eq!(run.records().iter().filter(|record| asked(record)).count(), 2);
}

#[tokio::test]
async fn run_is_converted_and_each_message_names_its_record() {
    let (run, _, question) = until_question("pi-run").await;
    answer(&run, &question, true);
    assert_eq!(run.wait_until_idle().await["stopReason"], "end_turn");

    let records = run.records();
    let kinds: Vec<_> = records.iter().filter_map(|record| update(record)["sessionUpdate"].as_str()).collect();
    for kind in ["agent_thought_chunk", "agent_message_chunk", "token_usage"] {
        assert!(kinds.contains(&kind), "{kind} is missing in {kinds:?}");
    }

    let written: String =
        records.iter().filter_map(|record| update(record)["_meta"]["app.circus/inputChunk"].as_str()).collect();
    assert_eq!(written, r#"{"path":"a.txt"}"#);

    run.check_causes();
    let broken = run.problems();
    assert_eq!(broken.len(), 1, "{broken:#?}");
    assert_eq!(broken[0]["native"]["type"], "made_up_event");
    run.agent.stop().await;
}

#[tokio::test]
async fn replay_has_the_ids_of_the_live_messages() {
    let (run, session, question) = until_question("pi-replay").await;
    answer(&run, &question, true);
    run.wait_until_idle().await;
    let live = run.records();

    let params = json!({ "sessionId": session, "cwd": std::env::temp_dir(), "replayFrom": { "type": "start" } });
    run.request(3, "session/resume", params).await;

    let ids = |records: &[Value]| -> std::collections::BTreeSet<String> {
        let id = |record: &Value| {
            let update = update(record);
            let id = update["messageId"].as_str().or(update["toolCallId"].as_str());
            id.map(str::to_owned)
        };
        records.iter().filter_map(id).collect()
    };
    assert_eq!(ids(&run.records()[live.len()..]), ids(&live));
    run.agent.stop().await;
}

/// The cursors that lie after an answer: the message, the ID.
fn cursors_after_answers(records: &[Value]) -> Vec<(String, String)> {
    let updates = records.iter().map(update).filter(|update| update["sessionUpdate"] == "cursor_update");
    updates
        .filter(|update| update["anchor"]["position"] == "after")
        .map(|update| (text(&update["anchor"]["messageId"]), text(&update["cursorId"])))
        .collect()
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

#[tokio::test]
async fn session_can_be_forked_after_its_answer_live_and_after_a_replay() {
    let (run, session, question) = until_question("pi-fork").await;
    answer(&run, &question, true);
    run.wait_until_idle().await;
    run.wait_for(|record| update(record)["anchor"]["position"] == "after").await;
    let live = run.records();
    let cursors = cursors_after_answers(&live);
    let [(message, cursor)] = &cursors[..] else { panic!("{cursors:?}") };
    let is_answer =
        |record: &Value| update(record)["messageId"] == *message && update(record)["content"]["text"] == "Done";
    assert!(live.iter().any(is_answer), "{message}");

    let params = json!({ "sessionId": session, "cwd": std::env::temp_dir(), "replayFrom": { "type": "start" } });
    run.request(3, "session/resume", params).await;
    assert_eq!(cursors_after_answers(&run.records()[live.len()..]), cursors);

    let fork = |cursor: &str| json!({ "sessionId": session, "cwd": std::env::temp_dir(), "mcpServers": [], "cursorId": cursor });
    let forked = run.request(4, "session/fork", fork(cursor)).await;
    assert_eq!(forked["sessionId"], format!("{session}-fork"), "{forked}");
    run.send(5, "session/fork", fork("after:gone"));
    let refused = run.answer_to(5).await;
    assert!(text(&refused["error"]["message"]).contains("did not make the fork"), "{refused}");

    run.send(6, "session/fork", fork("after:crash"));
    let crashed = run.answer_to(6).await;
    let why = text(&crashed["error"]["message"]);
    assert!(why.starts_with("Pi exited before it answered. Exited: exit"), "{why}");
    assert!(why.ends_with(": 3\nError: This extension ctx is stale\n    at tick (timer.ts:7:3)"), "{why}");
    let ends_session = |record: &Value| text(&record["note"]).starts_with("Exited");
    assert!(!run.records().iter().any(ends_session), "the session of the user is still open");
    run.agent.stop().await;
}

/// The host asks for the place before the message at the start of the answer, and Pi can be slow.
#[tokio::test]
async fn late_entries_from_the_middle_of_the_work_are_no_place_after_its_answer() {
    let (run, _, question) = until_question_after("pi-late-entries", "answer late").await;
    let is_command = |record: &Value, kind| record["direction"] == "to_agent" && record["native"]["type"] == kind;
    let prompt = run.wait_for(|record| is_command(record, "prompt")).await;
    run.wait_for(|record| is_command(record, "get_entries") && record["seq"].as_u64() > prompt["seq"].as_u64()).await;
    answer(&run, &question, true);
    run.wait_until_idle().await;
    run.wait_for(|record| update(record)["anchor"]["position"] == "after").await;

    // The user, the call, its result and the answer.
    let cursors = cursors_after_answers(&run.records());
    assert_eq!(cursors.iter().map(|(_, cursor)| cursor.as_str()).collect::<Vec<_>>(), ["after:e3"]);
    run.agent.stop().await;
}

/// JSON.stringify writes the half as an escape that is no character, and serde refuses the whole line.
#[tokio::test]
async fn session_with_half_of_an_emoji_opens_again() {
    let (run, session, question) = until_question_after("pi-half-emoji", "half of an emoji").await;
    answer(&run, &question, true);
    run.wait_until_idle().await;
    let live = run.records().len();

    let params = json!({ "sessionId": session, "cwd": std::env::temp_dir(), "replayFrom": { "type": "start" } });
    run.request(3, "session/resume", params).await;
    let is_answer = |record: &Value| update(record).to_string().contains("Flag \u{fffd}");
    assert!(run.records()[live..].iter().any(is_answer));
    run.agent.stop().await;
}

#[tokio::test]
async fn compaction_takes_back_the_places_that_pi_does_not_have_any_more() {
    let (run, session, _) = until_question("pi-lost-places").await;
    run.wait_for(|record| update(record)["anchor"]["position"] == "before").await;
    let place =
        run.records().iter().map(update).find(|update| update["anchor"]["position"] == "before").unwrap().clone();

    let is_lost = |record: &Value| {
        let update = update(record);
        update["cursorId"] == place["cursorId"] && update.get("capabilities").is_some_and(Value::is_null)
    };
    let prompt = json!([{ "type": "text", "text": "compact and archive" }]);
    run.send(3, "session/prompt", json!({ "sessionId": session, "prompt": prompt }));
    run.wait_for(is_lost).await;
    run.agent.stop().await;
}

#[tokio::test]
async fn usage_keeps_what_a_compaction_moved_to_the_archive() {
    let run = Run::start("pi-archived-usage", Protocol::PiRpc, "fake-pi.mjs").await;
    let opened = run.request(1, "session/new", json!({ "cwd": run.folder })).await;
    let session = opened["sessionId"].as_str().unwrap();
    // Each turn has two answers of the model, with 10 tokens and $0.25 each.
    run.work(session).await;
    let has_tokens = |count: u64| move |record: &Value| update(record)["cumulativeUsage"]["totalTokens"] == count;
    run.wait_for(has_tokens(20)).await;

    let prompt = json!([{ "type": "text", "text": "compact and archive" }]);
    run.request(3, "session/prompt", json!({ "sessionId": session, "prompt": prompt })).await;
    let asked = |record: &&Value| record["message"]["method"] == "elicitation/create";
    run.wait_for(|_| run.records().iter().filter(asked).count() == 2).await;
    run.accept(run.records().iter().rfind(asked).unwrap());

    let all = run.wait_for(has_tokens(40)).await;
    let usage = json!({
        "totalTokens": 40, "inputTokens": 28, "outputTokens": 12, "cachedReadTokens": 8, "cachedWriteTokens": 0,
    });
    assert_eq!(update(&all)["cumulativeUsage"], usage);
    assert_eq!(update(&all)["cost"]["amount"], 1.0);
    let records = run.records();
    let costs: Vec<_> = records.iter().filter_map(|record| update(record)["cost"]["amount"].as_f64()).collect();
    assert!(costs.is_sorted(), "{costs:?}");
    run.agent.stop().await;
}

#[tokio::test]
async fn compaction_tells_its_reason_its_size_and_the_first_message_that_stays() {
    let (run, session, _) = until_question("pi-compaction-facts").await;
    // The second message with the same time has a number in its ID.
    let prompt = json!([{ "type": "text", "text": "compact" }]);
    run.send(3, "session/prompt", json!({ "sessionId": session, "prompt": prompt }));
    let kept = run.wait_for(|record| !update(record)["_meta"][FIRST_KEPT].is_null()).await;
    assert_eq!(update(&kept)["_meta"][FIRST_KEPT], "u100.2");

    let records = run.records();
    let told: Vec<_> = records.iter().map(update).filter(|update| update["compactionId"].is_string()).collect();
    assert!(told.iter().all(|update| update["compactionId"] == told[0]["compactionId"]));
    assert_eq!(told[0]["_meta"], json!({ REASON: "threshold" }));
    assert_eq!(told[1]["_meta"], json!({ TOKENS_BEFORE: 1200 }));
    run.agent.stop().await;
}

#[tokio::test]
async fn only_a_compaction_that_the_user_asked_for_names_the_user() {
    let (run, session) = open("pi-asked-compaction").await;
    let started =
        |record: &Value| update(record)["compactionId"].is_string() && update(record)["status"] == "in_progress";
    run.request(2, "session/prompt", prompt(&session, "/compact")).await;
    let asked = run.wait_for(started).await;
    assert_eq!(update(&asked)["_meta"], json!({ REASON: "manual" }));
    run.wait_for(|record| update(record)["status"] == "completed").await;

    // Here an extension of Pi starts it.
    let before = run.records().len();
    run.request(3, "session/prompt", prompt(&session, "just slow")).await;
    run.wait_for(|record| record["seq"].as_u64() > asked["seq"].as_u64() && record != &asked && started(record)).await;
    let records = run.records();
    let later: Vec<_> =
        records[before..].iter().map(update).filter(|update| update["compactionId"].is_string()).collect();
    assert!(!later.is_empty() && later.iter().all(|update| update["_meta"].is_null()), "{later:#?}");
    run.agent.stop().await;
}

#[tokio::test]
async fn session_goes_back_before_a_message_during_the_work() {
    // Only a Pi with the bridge can go back.
    let mut agent = fake_agent(Protocol::PiRpc, "fake-pi.mjs");
    agent.command.push("--extension".to_owned());
    let (run, session, _) = ask_until_question(Run::start_agent("pi-rewind", agent).await, "Go").await;
    let is_place = |record: &Value| !update(record)["capabilities"]["rewind"].is_null();
    run.wait_for(is_place).await;
    let place =
        run.records().iter().map(update).find(|update| update["anchor"]["position"] == "before").unwrap().clone();
    let cursor = &place["cursorId"];

    run.send(3, "session/rewind", json!({ "sessionId": session, "cursorId": "gone" }));
    assert!(run.answer_to(3).await["error"].is_object());
    run.request(4, "session/rewind", json!({ "sessionId": session, "cursorId": cursor })).await;
    let records = run.records();
    let told = records.iter().position(|record| update(record)["sessionUpdate"] == "session_rewound").unwrap();
    let answered =
        records.iter().position(|record| record["message"]["id"] == 4 && record["message"]["result"].is_object());
    assert_eq!(update(&records[told])["cursorId"], *cursor);
    assert!(told < answered.unwrap());

    // The place is gone with the message.
    run.send(5, "session/rewind", json!({ "sessionId": session, "cursorId": cursor }));
    assert!(run.answer_to(5).await["error"].is_object());
    let params = json!({ "sessionId": session, "cwd": std::env::temp_dir(), "replayFrom": { "type": "start" } });
    run.request(6, "session/resume", params).await;
    let later = &run.records()[records.len()..];
    let is_message = |record: &&Value| !update(record)["messageId"].is_null() || !update(record)["anchor"].is_null();
    assert_eq!(later.iter().filter(is_message).count(), 0, "{later:#?}");
    run.agent.stop().await;
}

#[tokio::test]
async fn message_of_an_extension_is_marked_live_and_in_a_replay() {
    let (run, session, question) = until_question_after("pi-extension-message", "Go, then more").await;
    answer(&run, &question, true);
    run.wait_until_idle().await;
    let live = run.records();

    let params = json!({ "sessionId": session, "cwd": std::env::temp_dir(), "replayFrom": { "type": "start" } });
    run.request(3, "session/resume", params).await;

    let marks = |records: &[Value]| -> Vec<(String, bool)> {
        let messages = records.iter().map(update).filter(|update| update["sessionUpdate"] == "user_message");
        messages
            .map(|update| {
                let is_marked = update["_meta"]["app.circus/fromExtension"] == true;
                (update["messageId"].as_str().unwrap().to_owned(), is_marked)
            })
            .collect()
    };
    let expected = [("u100", false), ("u500", true), ("u500.2", false)].map(|(id, mark)| (id.to_owned(), mark));
    assert_eq!(marks(&live), expected);
    assert_eq!(marks(&run.records()[live.len()..]), expected);
    run.agent.stop().await;
}

#[tokio::test]
async fn a_session_that_moves_tells_its_new_folder_before_the_work_there_ends() {
    let run = Run::start("pi-jump", Protocol::PiRpc, "fake-pi.mjs").await;
    let opened = run.request(1, "session/new", json!({ "cwd": run.folder })).await;
    let session = &opened["sessionId"];
    assert_eq!(opened["_meta"]["app.circus/folder"], json!(run.folder));

    let place = run.folder.join("worktree");
    std::fs::create_dir_all(&place).unwrap();
    let prompt = json!([{ "type": "text", "text": format!("jump {}", place.display()) }]);
    run.request(2, "session/prompt", json!({ "sessionId": session, "prompt": prompt })).await;

    // The fake agent waits for an answer to its question now, so its work is not over.
    let moved = run.wait_for(|record| !update(record)["_meta"]["app.circus/folder"].is_null()).await;
    assert_eq!(update(&moved)["sessionUpdate"], "session_info_update");
    assert_eq!(update(&moved)["_meta"]["app.circus/folder"], json!(place));

    // A window that missed it learns it when it opens the chat again.
    let again = run.request(3, "session/resume", json!({ "sessionId": session, "cwd": run.folder })).await;
    assert_eq!(again["_meta"]["app.circus/folder"], json!(place));
    let open = run.request(4, "session/list", json!({})).await;
    assert_eq!(open["sessions"][0]["cwd"], json!(place));
    run.agent.stop().await;
}

#[tokio::test]
async fn change_of_the_model_never_shows_the_old_model_with_the_new_thinking() {
    let (run, session, _) = until_question("pi-model").await;

    let params = json!({ "sessionId": session, "configId": "model", "type": "id", "value": "fake/large" });
    let answer = run.request(3, "session/set_config_option", params).await;

    let options = answer["configOptions"].as_array().unwrap();
    let current = |id: &str| {
        let option = options.iter().find(|option| option["configId"] == id);
        option.unwrap()["currentValue"].clone()
    };
    assert_eq!(current("model"), "fake/large");
    assert_eq!(current("thinking"), "off");
    let models = &options.iter().find(|option| option["configId"] == "model").unwrap()["options"][0]["options"];
    assert_eq!(models[0].get("_meta"), None);
    let facts = json!({ "size": 272_000, "input": 1.25, "output": 10.0, "images": true });
    assert_eq!(models[1]["_meta"]["app.circus/model"], facts);
    let records = run.records();
    let mut updates = records.iter().map(update);
    assert!(!updates.any(|update| update["sessionUpdate"] == "config_option_update"));
    run.agent.stop().await;
}

#[tokio::test]
async fn work_that_pi_starts_by_itself_after_a_stop_is_stopped_until_the_next_prompt() {
    let (run, session, _) = until_question("pi-held").await;
    let of_session = json!({ "sessionId": session });
    let cancel = json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": of_session });
    run.agent.send(cancel).unwrap();

    // The fake starts one more run after the first stop.
    let is_abort = |record: &Value| record["native"]["type"] == "abort";
    let count = |matches: &dyn Fn(&Value) -> bool| run.records().iter().filter(|record| matches(record)).count();
    run.wait_for(|_| count(&is_abort) == 2).await;

    let prompt = json!([{ "type": "text", "text": "Go" }]);
    let params = json!({ "sessionId": session, "prompt": prompt });
    run.request(3, "session/prompt", params).await;
    let is_question = |record: &Value| record["message"]["method"] == "elicitation/create";
    run.wait_for(|_| count(&is_question) == 2).await;
    assert_eq!(count(&is_abort), 2);
    run.agent.stop().await;
}

/// Opens a session with a fake Pi.
async fn open(name: &str) -> (Run, String) {
    let run = Run::start(name, Protocol::PiRpc, "fake-pi.mjs").await;
    let opened = run.request(1, "session/new", json!({ "cwd": run.folder })).await;
    let session = text(&opened["sessionId"]);
    (run, session)
}

fn prompt(session: &str, message: &str) -> Value {
    json!({ "sessionId": session, "prompt": [{ "type": "text", "text": message }] })
}

/// The texts of the user in the conversation.
fn messages(run: &Run) -> Vec<String> {
    let records = run.records();
    let updates = records.iter().map(update).filter(|update| update["sessionUpdate"] == "user_message");
    updates.map(|update| text(&update["content"][0]["text"])).collect()
}

#[tokio::test]
async fn prompts_at_the_end_of_a_run_reach_pi_after_the_compaction_that_starts_there() {
    let (run, session) = open("pi-settles").await;
    run.request(2, "session/prompt", prompt(&session, "just slow")).await;
    run.wait_for(|record| record["native"]["type"] == "agent_end").await;

    run.send(3, "session/prompt", prompt(&session, "just one"));
    run.send(4, "session/prompt", prompt(&session, "just two"));
    for request in [3, 4] {
        let answer = run.answer_to(request).await;
        assert!(answer["error"].is_null(), "{answer}");
    }
    assert_eq!(messages(&run), ["just slow", "just one", "just two"]);
    run.agent.stop().await;
}

#[tokio::test]
async fn prompts_during_a_compaction_wait_for_its_end() {
    let (run, session) = open("pi-compacts").await;
    run.send(2, "session/prompt", prompt(&session, "/compact"));
    run.send(3, "session/prompt", prompt(&session, "just one"));
    run.wait_for(|record| record["native"]["type"] == "compaction_start").await;
    run.send(4, "session/prompt", prompt(&session, "just two"));

    for request in [2, 3, 4] {
        let answer = run.answer_to(request).await;
        assert!(answer["error"].is_null(), "{answer}");
    }
    assert_eq!(messages(&run), ["/compact", "just one", "just two"]);
    run.agent.stop().await;
}

#[tokio::test]
async fn closed_session_has_no_process_and_can_be_closed_again() {
    let (run, session, _) = until_question("pi-close").await;
    let of_session = json!({ "sessionId": session });

    assert_eq!(run.request(3, "session/close", of_session.clone()).await, json!({}));
    run.wait_for(|record| {
        let text = record["text"].as_str();
        text.is_some_and(|text| text.starts_with("Exited"))
    })
    .await;
    assert_eq!(run.request(4, "session/close", of_session).await, json!({}));
    run.agent.stop().await;
}

#[tokio::test]
async fn exit_of_pi_ends_the_work_with_an_error() {
    let (run, _, question) = until_question("pi-exit").await;
    answer(&run, &question, false);

    let idle = run.wait_until_idle().await;
    assert_eq!(idle["stopReason"], "error");
    assert_eq!(idle["error"]["message"], "Pi exited");
    let call = run.wait_for(|record| update(record)["status"] == "cancelled").await;
    assert_eq!(update(&call)["toolCallId"], "t1");
}

/// The script that lists the sessions is JavaScript.
#[test]
fn the_list_of_the_sessions_has_titles_for_people() {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/list-sessions.test.mjs");
    let output = std::process::Command::new("node").arg(script).output().unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[tokio::test]
async fn message_without_a_login_is_refused_with_the_code_of_acp() {
    let run = Run::start("pi-without-login", Protocol::PiRpc, "fake-pi.mjs").await;
    let opened = run.request(1, "session/new", json!({ "cwd": run.folder })).await;
    let prompt = json!([{ "type": "text", "text": "without login" }]);
    run.send(2, "session/prompt", json!({ "sessionId": opened["sessionId"], "prompt": prompt }));
    assert_eq!(run.answer_to(2).await["error"]["code"], -32000);
}
