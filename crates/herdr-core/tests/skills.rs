//! What `circus --skill` prints for the overview, for each extension and for each subject.
#![cfg(unix)] // The sessions of Windows have another harness. tests/windows.rs has what differs there.

mod common;

use common::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn skill(s: &Session, words: &[&str]) -> String {
    let output = s.cmd().arg("--skill").args(words).output().unwrap();
    assert!(output.status.success(), "{words:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

fn refusal(s: &Session, words: &[&str]) -> String {
    let output = s.cmd().arg("--skill").args(words).output().unwrap();
    assert_eq!(output.status.code(), Some(2), "{words:?}");
    let error = serde_json::from_slice::<Value>(&output.stderr).unwrap()["error"].take();
    format!("{} {}", error["message"].as_str().unwrap(), error["hint"].as_str().unwrap())
}

fn write(path: PathBuf, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn of_user(s: &Session, name: &str) -> PathBuf {
    s.root.join(".circus/extensions").join(name)
}

/// An extension of the user with the command `<name> now`.
fn extend(s: &Session, name: &str) -> PathBuf {
    let folder = of_user(s, name);
    let command = "{ description: 'Does it', run: async () => 'Done' }";
    write(folder.join("core.ts"), &format!("export default (core: any) => core.addCommand('{name} now', {command});"));
    folder
}

fn row<'a>(overview: &'a str, name: &str) -> &'a str {
    let start = format!("- `{name}`");
    overview.lines().find(|line| line.starts_with(&start)).unwrap_or_else(|| panic!("no {name} in {overview}"))
}

#[test]
fn every_text_in_the_repository_is_in_the_program() {
    let s = Session::new();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let names = |folder: &Path| -> Vec<String> {
        let entries = std::fs::read_dir(folder).unwrap_or_else(|_| panic!("{} is missing", folder.display()));
        entries.map(|entry| entry.unwrap().path().file_stem().unwrap().to_str().unwrap().to_owned()).collect()
    };
    let overview = skill(&s, &[]);
    for name in names(&root.join("docs/skills")) {
        row(&overview, &name);
        skill(&s, &[&name]);
    }
    let built_in = root.join("crates/agent-host/src/extensions/commands/built-in");
    for name in names(&built_in) {
        row(&overview, &name);
        for page in names(&built_in.join(&name).join("skill")) {
            if page == "SKILL" {
                skill(&s, &[&name])
            } else {
                skill(&s, &[&name, &page])
            };
        }
    }
    assert!(!overview.contains("<!--"), "{overview}");
}

#[test]
fn an_extension_tells_about_itself_with_its_own_texts() {
    let s = Session::new();
    let folder = extend(&s, "notes");
    let text = "---\nname: notes\ndescription: \"Keep a \\\"note\\\"\"\n---\n\n# Notes\n\nSteps of notes. {folder} {other}\n\n\
                ## Files\n\n- `{folder}/words.json`: the words\n\n## Mistakes\n\nNone.\n";
    // An editor on Windows can save it with these line endings.
    write(folder.join("skill/SKILL.md"), &text.replace('\n', "\r\n"));
    write(folder.join("skill/formats.md"), "# The formats of a note\n\nIn {circus}.\n");
    let place = folder.to_str().unwrap();

    assert_eq!(row(&skill(&s, &[]), "notes"), "- `notes`: Keep a \"note\"");
    let first = skill(&s, &["notes"]);
    assert!(first.starts_with(&format!("# Notes\n\nSteps of notes. {place} {{other}}\n")), "{first}");
    assert!(first.contains("- `circus --skill notes formats`: The formats of a note\n"), "{first}");
    assert!(!first.contains("notes now"), "no core runs yet: {first}");
    let circus = s.root.join(".circus");
    assert_eq!(skill(&s, &["notes", "formats"]), format!("# The formats of a note\n\nIn {}.\n", circus.display()));
    assert!(refusal(&s, &["notes", "wrong"]).contains("formats"));
    assert!(refusal(&s, &["wrong"]).contains("notes"));
    refusal(&s, &["notes", "formats", "more"]);

    let places = skill(&s, &["places"]);
    assert!(places.contains(&format!("## Files of `notes`\n\n- `{place}/words.json`: the words\n")), "{places}");
    assert!(!places.contains("None."), "only the part about the files: {places}");
    assert!(places.contains(s.state().to_str().unwrap()), "{places}");

    s.json(&["notes", "now"]);
    assert!(skill(&s, &["notes"]).contains("- `circus notes now`: Does it\n"), "the text does not name the command");
    write(folder.join("skill/SKILL.md"), "# Notes\n\n`circus notes now` does it.\n");
    assert!(!skill(&s, &["notes"]).contains("Does it"), "a text that names the command has all about it");
}

#[test]
fn places_follow_a_core_that_still_has_its_former_folders() {
    let s = Session::new();
    let places = || skill(&s, &["places"]);
    let (present, former) = (s.root.join("state/circus-core/test"), s.root.join("state/herdr-core/test")); // fork-rename: keep
    assert!(places().contains(&format!("`{}`", present.display())), "{}", places());

    std::fs::create_dir_all(former.join("agents")).unwrap();
    write(s.root.join("config/herdr-core/config.toml"), ""); // fork-rename: keep
    let places = places();
    assert!(places.contains(&format!("`{}`", former.display())), "{places}");
    assert!(places.contains(&format!("`{}`", s.root.join("config/herdr-core/config.toml").display())), "{places}"); // fork-rename: keep
    assert!(!places.contains("circus-core/"), "{places}");
}

#[test]
fn an_extension_without_texts_gets_a_skill_from_what_circus_knows() {
    let s = Session::new();
    extend(&s, "plain");
    write(extend(&s, "told").join("package.json"), r#"{"description":"Tells it","circus":{"title":"Told"}}"#);
    assert_eq!(row(&skill(&s, &[]), "told"), "- `told`: Tells it");
    assert!(skill(&s, &["told"]).starts_with("# Told\n\nTells it\n"));

    s.json(&["plain", "now"]);
    assert_eq!(row(&skill(&s, &[]), "plain"), "- `plain`: `circus plain now`");
    let plain = skill(&s, &["plain"]);
    assert!(plain.starts_with("# plain\n") && plain.contains("- `circus plain now`: Does it\n"), "{plain}");
}

#[test]
fn a_command_leads_to_the_skill_of_its_extension() {
    let s = Session::new();
    s.json(&["tasks", "ls"]);
    assert_eq!(skill(&s, &["todo"]), skill(&s, &["tasks"]));
}

#[test]
fn the_extensions_of_the_app_and_of_pi_have_skills_too() {
    let s = Session::new();
    let agents = s.state().join("agents");
    let list = json!([
        { "name": "wave", "title": "Wave", "instructions": ["Wave often."] },
        { "name": "both", "title": "Of the app", "packages": { "tool": { "url": "x", "sha256": "0".repeat(64) } } },
    ]);
    write(agents.join("extensions.json"), &list.to_string());
    write(agents.join("brought/both/skill/SKILL.md"), "# Both\n\nThe tool is in {tool}.\n");
    let tool = agents.join("packages/both/tool/current");
    std::fs::create_dir_all(&tool).unwrap();

    let pi = s.root.join(".pi/agent");
    write(pi.join("settings.json"), r#"{"packages":["graph","both"]}"#);
    write(pi.join("graph/package.json"), r#"{"description":"Draws","circus":{"name":"graph"}}"#);
    write(pi.join("both/package.json"), r#"{"description":"Of Pi","circus":{"name":"both"}}"#);
    write(agents.join("settings.json"), r#"{"extensions_off":["graph","tasks"]}"#);

    let overview = skill(&s, &[]);
    assert_eq!(row(&overview, "wave"), "- `wave`: Wave");
    assert_eq!(row(&overview, "both"), "- `both`: Of the app", "the first one with a name counts");
    assert_eq!(row(&overview, "graph"), "- `graph` (off): Draws");
    assert!(row(&overview, "tasks").starts_with("- `tasks` (off): "));
    assert!(skill(&s, &["wave"]).contains("# Wave\n\nWave often.\n"));
    assert_eq!(skill(&s, &["both"]), format!("# Both\n\nThe tool is in {}.\n", tool.display()));
    assert!(skill(&s, &["graph"]).starts_with("> This extension is off"));
    assert!(!skill(&s, &["both"]).contains("is off"));
}

#[test]
fn an_extension_of_the_user_takes_the_place_of_a_built_in_one() {
    let s = Session::new();
    write(extend(&s, "tasks").join("skill/SKILL.md"), "# My tasks\n");
    assert_eq!(skill(&s, &["tasks"]), "# My tasks\n");
    assert_eq!(skill(&s, &[]).matches("- `tasks`").count(), 1);
}
