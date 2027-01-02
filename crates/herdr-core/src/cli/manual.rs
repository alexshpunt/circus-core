//! The texts that `circus --skill` prints. A newer text can come without a new program: a file in the folder of this
//! version replaces the built-in text. Another version has another folder, so a text never outlives its program.

use agent_host::extensions::skills::FIRST;

/// In the home of the user. It has a folder for each version, and in it the files have their paths in the repository.
const FOLDER: &str = ".local/share/circus-core/manual";

pub(super) struct Text {
    pub(super) skill: &'static str,
    /// [`FIRST`] or the name of a page.
    pub(super) page: &'static str,
    /// In the repository.
    path: &'static str,
    built_in: &'static str,
}

macro_rules! text {
    ($skill:literal, $page:expr, $path:literal) => {
        Text { skill: $skill, page: $page, path: $path, built_in: include_str!(concat!("../../../../", $path)) }
    };
}

const MANUAL: Text = text!("manual", FIRST, "docs/manual.md");

/// The skills of the built-in extensions and of `circus` itself.
pub(super) const SKILLS: [Text; 15] = [
    text!("run", FIRST, "docs/skills/run.md"),
    text!("helpers", FIRST, "crates/agent-host/src/extensions/commands/built-in/helpers/skill/SKILL.md"),
    text!("machines", FIRST, "docs/skills/machines.md"),
    text!("tasks", FIRST, "crates/agent-host/src/extensions/commands/built-in/tasks/skill/SKILL.md"),
    text!("memory", FIRST, "crates/agent-host/src/extensions/commands/built-in/memory/skill/SKILL.md"),
    text!("history", FIRST, "crates/agent-host/src/extensions/commands/built-in/history/skill/SKILL.md"),
    text!("instructions", FIRST, "crates/agent-host/src/extensions/commands/built-in/instructions/skill/SKILL.md"),
    text!("programs", FIRST, "crates/agent-host/src/extensions/commands/built-in/programs/skill/SKILL.md"),
    text!("websearch", FIRST, "crates/agent-host/src/extensions/commands/built-in/websearch/skill/SKILL.md"),
    text!("clowns", FIRST, "crates/agent-host/src/extensions/commands/built-in/clowns/skill/SKILL.md"),
    text!("routines", FIRST, "crates/agent-host/src/extensions/commands/built-in/routines/skill/SKILL.md"),
    text!("extensions", FIRST, "skills/circus-extensions/SKILL.md"),
    text!("extensions", "interface", "docs/extensions.md"),
    text!("config", FIRST, "docs/skills/config.md"),
    text!("places", FIRST, "docs/skills/places.md"),
];

pub(super) fn manual() -> String {
    MANUAL.read()
}

impl Text {
    pub(super) fn read(&self) -> String {
        let newer = std::env::home_dir().and_then(|home| {
            let folder = home.join(FOLDER).join(env!("CARGO_PKG_VERSION"));
            std::fs::read_to_string(folder.join(self.path)).ok()
        });
        let text = newer.filter(|text| !text.trim().is_empty());
        // A checkout on Windows gives the built-in texts its own line endings.
        text.unwrap_or_else(|| self.built_in.to_owned()).replace("\r\n", "\n")
    }
}
