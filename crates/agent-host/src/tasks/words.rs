//! What each agent knows about the tasks from its start. It is in the system prompt, so a compaction does not take it away.

use std::collections::BTreeMap;

use crate::{extensions::Extension, name::Name};

const NAME: &str = "tasks";
const LINES: [&str; 1] = [
    "Circus keeps the tasks of the project and the steps of your work. They stay when your context is compacted, your chat starts again or another agent goes on. For work with several steps, keep them with `circus todo` in place of a plan tool of your own: the user sees them in the chat. When you work on a task, keep its State up to date. After a new start of your chat, run `circus tasks show`. If the project keeps its tasks in another place, such as Linear, follow the rules of the project. Before the first use, read `circus --skill tasks`.",
];

pub fn extension() -> Extension {
    let name = Name::try_from(NAME.to_owned()).expect("it has only small letters");
    let instructions = LINES.map(str::to_owned).into();
    Extension { name, title: None, entries: Vec::new(), instructions, packages: BTreeMap::new() }
}
