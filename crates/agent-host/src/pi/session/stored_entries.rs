//! What the session does with the entries that Pi stored: the replay, the cursors, the tree and the way back. A long
//! session has hundreds of megabytes of entries in a file, so each task here goes through them one at a time.

use std::{mem, sync::Arc};

use serde_json::{Value, json};

use super::{EXITED, Session, Translator, extensions, history};
use crate::{
    convert::{
        meta::FIRST_KEPT,
        sink::{Failure, Outcome},
    },
    entries::Outline,
    json_line,
    keeper::background_of,
    pi::rpc::Stored,
    waiting::waiting,
};

/// So much of a replay can wait for the connection. Without a limit, all of it would be in memory.
const REPLAY_BYTES: usize = 1024 * 1024;

impl Session {
    /// Reads the stored conversation, so that new IDs continue the old ones, and sends it if the interface wants it.
    /// What happened without a host is a part of the replay: the entries know its times, and the events know
    /// what is not over yet.
    pub async fn load_history(self: &Arc<Self>, replays: bool, cause: Option<usize>) -> Result<(), Failure> {
        let stored = self.rpc.read_conversation(cause).await?;
        let session = self.clone();
        waiting(move || session.show_history(&stored, replays)).await
    }

    fn show_history(self: &Arc<Self>, stored: &Stored, replays: bool) -> Result<(), Failure> {
        let outlines = stored.entries.outlines()?;
        self.continue_after(stored, &outlines)?;
        self.tell_extension_entries(stored, &outlines)?;

        let mut translator = self.state().translator.empty();
        let mut end = Value::Null;
        if replays {
            end = self.replay(stored, &outlines, &mut translator)?;
        }
        let cause = stored.cause;
        let mut state = self.catch_up(cause);
        if state.has_ended {
            return Err(Failure::internal(EXITED));
        }
        if replays {
            if !state.translator.is_running() {
                for update in history::end_open_calls(&mut translator, &end) {
                    self.update(update, cause);
                }
            }
            self.update(json!({ "sessionUpdate": "replay_complete" }), cause);
        }
        if let Some(keepers) = &self.keepers {
            state.background = None;
            let commands = background_of(&keepers.terminals().follow().borrow(), &self.id);
            self.tell_background(&mut state, commands, cause);
        }
        self.update(state.translator.state(), cause);
        Ok(())
    }

    /// Prepares the translator of a new session for the first event after the stored entries.
    fn continue_after(&self, stored: &Stored, outlines: &[Outline]) -> Result<(), Failure> {
        let mut guard = self.state();
        let state = &mut *guard;
        if state.last_entry.is_some() || state.translator.is_running() {
            return Ok(());
        }
        let (count, leaf) = match &state.backlog {
            Some(backlog) => backlog.covered(outlines, &stored.leaf),
            None => (outlines.len(), &stored.leaf),
        };
        let mut replay = history::Replay::new(&outlines[..count], leaf);
        let mut translator = state.translator.restart();
        for entry in stored.entries.iter().take(count) {
            replay.take(&mut translator, &*entry?);
        }
        translator.take_lost_cursors(usize::MAX, replay.active());
        translator.cancel_open_calls();
        state.translator = translator;
        state.last_entry = outlines[..count].last().and_then(|last| last.id.clone());
        Ok(())
    }

    fn tell_extension_entries(&self, stored: &Stored, outlines: &[Outline]) -> Result<(), Failure> {
        let active = history::active_branch(outlines, &stored.leaf);
        let mut wanted = Vec::new();
        let mut bytes = 0;
        for (index, outline) in outlines.iter().enumerate() {
            let is_active = outline.id.as_deref().is_some_and(|id| active.contains(id));
            if !is_active || !outline.is_custom {
                continue;
            }
            let entry = stored.entries.get(index)?;
            if self.switches.want(&entry) {
                bytes += json_line::size(&entry);
                wanted.push(entry.into_owned());
            }
            if bytes >= REPLAY_BYTES {
                self.tell_entries(mem::take(&mut wanted), stored.cause);
                self.sink.wait_until_told();
                bytes = 0;
            }
        }
        self.tell_entries(wanted, stored.cause);
        Ok(())
    }

    /// Tells the active branch. Returns the time of the last entry.
    fn replay(&self, stored: &Stored, outlines: &[Outline], translator: &mut Translator) -> Result<Value, Failure> {
        let mut replay = history::Replay::new(outlines, &stored.leaf);
        let mut bytes = 0;
        let mut end = Value::Null;
        for entry in stored.entries.iter() {
            let entry = entry?;
            let updates = replay.take(translator, &entry);
            bytes += updates.iter().map(json_line::size).sum::<usize>();
            self.update_while_open(updates, stored.cause)?;
            if bytes >= REPLAY_BYTES {
                self.sink.wait_until_told();
                bytes = 0;
            }
            end = entry["timestamp"].clone();
        }
        Ok(end)
    }

    pub async fn tree(&self, cause: Option<usize>) -> Result<Outcome, Failure> {
        let Stored { entries, leaf, cause } = self.rpc.read_entries(None, cause).await?;
        Ok(Outcome { result: waiting(move || history::tree(&entries, &leaf)).await?, cause })
    }

    /// Goes back to the place before a message of the user, in the same session. The files stay as they are, and so do
    /// the commands in the background.
    pub async fn rewind(self: &Arc<Self>, entry: &str, cause: Option<usize>) -> Result<Outcome, Failure> {
        let has_entry = |outlines: &[Outline], leaf: &Value| {
            let is_message = |stored: &Outline| stored.id.as_deref() == Some(entry) && stored.is_user_message;
            history::active_branch(outlines, leaf).contains(entry) && outlines.iter().any(is_message)
        };
        let refused = || Failure::invalid("Pi cannot go back to this place");
        if !self.state().bridge.rewinds() {
            return Err(refused());
        }
        let stored = self.rpc.read_conversation(cause).await?;
        if !has_entry(&stored.outlines().await?, &stored.leaf) {
            return Err(refused());
        }
        let works = self.state().translator.is_running();
        if works {
            self.cancel(cause);
        }
        self.call(extensions::rewind_before(entry), cause).await?;
        // A command of an extension does not tell its failure in the answer.
        let stored = self.rpc.read_conversation(cause).await?;
        let outlines = stored.outlines().await?;
        if has_entry(&outlines, &stored.leaf) {
            return Err(Failure::internal("Pi did not go back. One of its extensions can prevent it"));
        }
        {
            let mut state = self.state();
            state.translator.rewind(&history::active_branch(&outlines, &stored.leaf));
            state.last_entry = outlines.last().and_then(|last| last.id.clone());
            self.update(json!({ "sessionUpdate": "session_rewound", "cursorId": entry }), stored.cause);
        }
        // The model has less in its context now.
        tokio::spawn(self.clone().refresh(false));
        Ok(Outcome { result: json!({}), cause: stored.cause })
    }

    /// Asks for the entries that Pi stored since the last time, because their IDs are the cursors.
    pub(super) async fn tell_cursors(&self) -> Result<(), Failure> {
        let (since, ended_with) = {
            let state = self.state();
            (state.last_entry.clone(), state.translator.ended_with().map(str::to_owned))
        };
        let stored = self.rpc.read_entries(since.as_deref(), None).await?;
        let outlines = stored.outlines().await?;
        let mut state = self.state();
        if state.has_ended {
            return Ok(());
        }
        // Another request for them can be faster.
        let is_known = |outline: &Outline| state.last_entry.is_some() && outline.id == state.last_entry;
        let known = outlines.iter().position(is_known).map_or(0, |known| known + 1);
        let new = &outlines[known..];
        for cursor in history::new_cursors(&mut state.translator, new) {
            self.update(cursor, stored.cause);
        }
        // The work can begin or end before the answer of Pi comes. Then the last entry of the answer is not the end.
        if ended_with.is_some()
            && state.translator.ended_with() == ended_with.as_deref()
            && let Some(cursor) = history::end_cursor(&mut state.translator, &stored.leaf)
        {
            self.update(cursor, stored.cause);
        }
        if let Some(last) = new.last().and_then(|last| last.id.clone()) {
            state.last_entry = Some(last);
        }
        Ok(())
    }

    /// Reads the entries after a compaction. They tell which message `kept` is, the first entry that stays. An extension
    /// can also move the entries from before it out of the session, and Pi cannot go back to them.
    pub(super) async fn read_compacted(&self, compaction: &str, kept: Option<String>) -> Result<(), Failure> {
        // A later cursor can have an entry that is not in the answer yet.
        let count = self.state().translator.count_cursors();
        let Stored { entries, leaf, cause } = self.rpc.read_entries(None, None).await?;
        let empty = self.state().translator.empty();
        let (outlines, message) = waiting(move || {
            let outlines = entries.outlines()?;
            let message = match kept {
                Some(kept) => history::kept_message(empty, &entries, &outlines, &leaf, &kept)?,
                None => None,
            };
            Ok::<_, anyhow::Error>((outlines, message))
        })
        .await?;
        if let Some(message) = message {
            let update = json!({
                "sessionUpdate": "compaction_update",
                "compactionId": compaction,
                "_meta": { FIRST_KEPT: message },
            });
            self.update_while_open(vec![update], cause)?;
        }
        let lost = history::lost_cursors(&mut self.state().translator, count, &outlines);
        self.update_while_open(lost, cause)
    }
}
