//! Our own fields in `_meta` of an update or an answer.

use serde_json::{Map, Value};

pub const PARENT_CALL: &str = "app.circus/parentToolCallId";
pub const DURATION: &str = "app.circus/durationMs";
/// A new part of the arguments that the model writes now, as JSON text.
pub const INPUT_CHUNK: &str = "app.circus/inputChunk";
/// The time of an update that comes later than it happened, such as in a replay.
pub const TIME: &str = "app.circus/time";
/// The kind of a message that an extension wrote. Its presence tells it from a reply of the agent.
pub const CUSTOM_TYPE: &str = "app.circus/customType";
/// An extension wrote this message in the name of the user.
pub const FROM_EXTENSION: &str = "app.circus/fromExtension";
/// Core wrote this prompt and not the user: a note about a helper, or a message of another agent.
pub const FROM_CORE: &str = "app.circus/fromCore";
/// The line about a block of work, on the first step of the block.
pub const WORK_LINE: &str = "app.circus/workLine";
/// The line about a part of a long block, on the first step of the part, and the ID of its last step.
pub const WORK_PART: &str = "app.circus/workPart";
/// What a command of Pi is: `skill`, `prompt` or `extension`.
pub const SOURCE: &str = "app.circus/source";
/// What an agent tells about a model, on its option: `size` of the context in tokens, `input` and `output` in dollars per
/// million tokens, and whether it reads `images`. A fact that the agent does not tell is absent.
pub const MODEL: &str = "app.circus/model";
/// Where the agent works now. It can move to another folder and keep its session.
pub const FOLDER: &str = "app.circus/folder";

/// Whether the session takes audio now. It counts more than `session.prompt.audio`, which stands for all sessions.
pub const AUDIO: &str = "app.circus/audio";
/// In a `token_usage`: the price of this call, as in the `cost` of a `usage_update`.
pub const COST: &str = "app.circus/cost";
/// In a `usage_update`: a subscription pays the model that the session uses now.
pub const SUBSCRIPTION: &str = "app.circus/subscription";

/// In a pool of limits: the provider that it belongs to, as `id` and `name`. An agent such as Pi uses several.
pub const PROVIDER: &str = "app.circus/provider";

/// What ACP does not tell about a terminal in the background. Its presence tells it from the terminal of a call.
pub const BACKGROUND: &str = "app.circus/background";

/// Why a compaction began: `manual` if the user asked for it, `threshold` or `overflow`.
pub const COMPACTION_REASON: &str = "app.circus/compactionReason";
/// The size of the context before a compaction.
pub const TOKENS_BEFORE: &str = "app.circus/tokensBefore";
/// The ID of the first message or call that a compaction kept. It can come after the end of the compaction.
pub const FIRST_KEPT: &str = "app.circus/firstKept";

/// The task that a message of the user brought to the model after a compaction, as text.
pub const TASK_AGAIN: &str = "app.circus/taskAgain";

/// Adds one of our own fields to an update.
pub fn add_meta(update: &mut Value, key: &str, value: &Value) {
    if value.is_null() {
        return;
    }
    let meta =
        update.as_object_mut().expect("an update is an object").entry("_meta").or_insert_with(|| Map::new().into());
    meta[key] = value.clone();
}
