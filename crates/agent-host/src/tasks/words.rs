//! What each agent knows about the tasks from its start. It is in the system prompt, so a compaction does not take it away.

use std::collections::BTreeMap;

use crate::{extensions::Extension, name::Name};

const NAME: &str = "tasks";
const LINES: [&str; 5] = [
    "Circus keeps the tasks of the project and the steps of your work. They stay when your context is compacted, your chat starts again or another agent goes on.",
    "",
    "- After a compaction, Circus gives you your task again by itself: its description, its State and its open steps. After a new start of your chat, run `circus tasks show` before you go on.",
    "- For work with several steps, keep them with `circus todo`: the user sees them in the chat. Use it in place of a plan tool of your own. `circus todo clear` removes the finished ones. `circus todo --help` has the commands.",
    "- `circus tasks` finds, makes, takes and finishes tasks. While you work on one, keep its State up to date, so that you or the next agent can go on from there. State holds the facts, such as the branch and what you wait for, and the steps are only in `circus todo`. If the project keeps its tasks in another place, such as Linear, follow the rules of the project. Before the first use, run `circus tasks --help`.",
];

pub fn extension() -> Extension {
    let name = Name::try_from(NAME.to_owned()).expect("it has only small letters");
    let instructions = LINES.map(str::to_owned).into();
    Extension { name, entries: Vec::new(), instructions, packages: BTreeMap::new() }
}
