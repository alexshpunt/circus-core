//! The lines about the blocks of work, with a fake model.
#![cfg(unix)]

mod common;

use std::{num::NonZeroUsize, sync::Arc};

use agent_host::{
    agents::Protocol,
    history::Store,
    summaries::{Choice, Settings},
};
use serde_json::{Value, json};

use common::{Run, empty_history, fake_agent, update};

const SESSION: &str = "0197-forgotten";
const LINE: &str = "app.circus/workLine";
const PART: &str = "app.circus/workPart";

#[tokio::test]
async fn finished_block_gets_one_line_that_stays() {
    let store = empty_history();
    let first = start("summaries-first", store.clone()).await;
    first.settings.set(chosen("small")).unwrap();
    first.resume(SESSION).await;
    first.work(SESSION).await;

    let told = first.wait_for(has_line).await;
    // The material has both steps and the message of the user.
    let line = "small low true: 2 steps, true";
    assert_eq!(update(&told)["_meta"][LINE], line);
    assert!(told["problems"].is_null(), "{told:#}");
    first.agent.stop().await;

    let second = start("summaries-second", store).await;
    second.settings.set(chosen("other")).unwrap();
    second.resume(SESSION).await;
    let lines: Vec<_> = second.records().into_iter().filter(has_line).collect();
    assert_eq!(lines.len(), 1);
    assert_eq!(update(&lines[0])["_meta"][LINE], line);
    assert_eq!(update(&lines[0])["content"][0]["text"], "Hm");
    second.agent.stop().await;
}

#[tokio::test]
async fn long_block_gets_lines_for_its_parts_and_a_line_about_them() {
    let store = empty_history();
    let run = start("summaries-parts", store.clone()).await;
    let mut settings = chosen("small");
    settings.summaries.part_size = NonZeroUsize::new(2).unwrap();
    run.settings.set(settings).unwrap();
    run.resume(SESSION).await;
    run.work_on(SESSION, "Go a long way").await;

    let block = run.wait_for(has_line).await;
    // The model reads the line of the part and the call after it.
    assert_eq!(update(&block)["_meta"][LINE], "small low true: 2 steps, true");
    let part = json!({ "line": "small low true: 3 steps, true", "last": "t2" });
    let parts: Vec<_> = run.records().into_iter().filter(has_part).collect();
    assert_eq!(parts.len(), 1);
    assert_eq!(update(&parts[0])["_meta"][PART], part);
    run.agent.stop().await;

    let again = start("summaries-parts-again", store).await;
    again.resume(SESSION).await;
    let told = again.wait_for(has_part).await;
    assert_eq!(update(&told)["_meta"][PART], part);
    again.agent.stop().await;
}

#[test]
fn old_settings_have_a_part_size_and_none_is_refused() {
    let old: Settings = serde_json::from_value(json!({ "summaries": { "enabled": false } })).unwrap();
    assert_eq!(old.summaries.part_size.get(), 10);
    let none = json!({ "summaries": { "part_size": 0 } });
    assert!(serde_json::from_value::<Settings>(none).is_err());
}

#[tokio::test]
async fn older_blocks_get_their_lines_when_the_user_switches_them_on() {
    let run = start("summaries-off", empty_history()).await;
    let mut settings = chosen("small");
    settings.summaries.enabled = false;
    run.settings.set(settings.clone()).unwrap();
    run.resume(SESSION).await;
    run.work(SESSION).await;
    assert!(!run.records().iter().any(has_line));

    settings.summaries.enabled = true;
    run.settings.set(settings).unwrap();
    run.wait_for(has_line).await;
    run.agent.stop().await;
}

#[tokio::test]
async fn failed_line_waits_for_other_settings() {
    let run = start("summaries-broken", empty_history()).await;
    run.settings.set(chosen("broken")).unwrap();
    run.resume(SESSION).await;
    run.work(SESSION).await;
    let note = run
        .wait_for(|record| {
            let text = record["text"].as_str().unwrap_or_default();
            text.starts_with("No line for")
        })
        .await;
    assert!(note["text"].as_str().unwrap().contains("No such model"));

    run.settings.set(chosen("small")).unwrap();
    run.wait_for(has_line).await;
    run.agent.stop().await;
}

async fn start(name: &str, store: Arc<Store>) -> Run {
    let model = format!("{}/tests/fake-model.mjs", env!("CARGO_MANIFEST_DIR"));
    let agent =
        fake_agent(Protocol::PiRpc, "fake-pi.mjs").asked_by(&["node", &model, "{model}", "{effort}", "{prompt}"]);
    Run::start_with_history(name, agent, store).await
}

fn chosen(model: &str) -> Settings {
    let choice = Choice { model: model.to_owned(), effort: "low".to_owned(), prompt: None };
    let mut settings = Settings::default();
    settings.summaries.agents.insert("fake".to_owned(), choice);
    settings
}

fn has_line(record: &Value) -> bool {
    !update(record)["_meta"][LINE].is_null()
}

fn has_part(record: &Value) -> bool {
    !update(record)["_meta"][PART].is_null()
}
