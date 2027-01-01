//! The texts that `circus --skill` prints. A newer text can come without a new program: a file in the folder of this
//! version replaces the built-in text. Another version has another folder, so a text never outlives its program.

use std::borrow::Cow;

/// In the home of the user. It has a folder for each version, and in it the files have their paths in the repository.
const FOLDER: &str = ".local/share/circus-core/manual";

pub(super) fn manual() -> Cow<'static, str> {
    text("crates/herdr-core/src/SKILL.md", include_str!("../SKILL.md"))
}

/// How to add a command. It is also a skill that can be installed, so it begins with the header of one.
pub(super) fn extension_steps() -> Cow<'static, str> {
    text("skills/circus-extensions/SKILL.md", include_str!("../../../../skills/circus-extensions/SKILL.md"))
}

pub(super) fn extension_interface() -> Cow<'static, str> {
    text("docs/extensions.md", include_str!("../../../../docs/extensions.md"))
}

fn text(path: &str, built_in: &'static str) -> Cow<'static, str> {
    let newer = std::env::home_dir().and_then(|home| {
        let folder = home.join(FOLDER).join(env!("CARGO_PKG_VERSION"));
        std::fs::read_to_string(folder.join(path)).ok()
    });
    newer.filter(|text| !text.trim().is_empty()).map_or(Cow::Borrowed(built_in), Cow::Owned)
}
