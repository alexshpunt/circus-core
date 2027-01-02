//! One open session: its Pi process, its state and the records in both directions.

pub mod extensions;
mod stored_entries;

use std::{
    collections::HashMap,
    mem,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, Weak},
};

use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};

use self::extensions::Bridge;
use super::{
    archive::Archive,
    backlog::{Backlog, Covered, Standing},
    config::{Config, available_commands, set_command},
    dialogs::{Dialogs, Shown},
    events::{MANUAL, Translation, Translator, token_counts},
    history, limits,
    limits::Limits,
    process::StartedPi,
    queue::{Accepted, Prompt, Queue, Withdrawal},
    rpc::{self, Rpc},
    stored, voice,
};
use crate::{
    agent_process::AgentProcess,
    convert::{
        meta::{AUDIO, COMPACTION_REASON, FOLDER, SUBSCRIPTION, add_meta},
        notice,
        sink::{Failure, INVALID_REQUEST, NOT_FOUND, Outcome, Sink},
        text_block,
    },
    entries::{Entries, last_id},
    extensions::Switches,
    journal::Direction,
    json_line,
    keeper::{CommandTerminal, Keepers, Past, Typed, background_of},
    process::Output,
    waiting::waiting,
};

const EXITED: &str = "Pi exited";

pub struct Session {
    id: String,
    rpc: Rpc,
    sink: Sink,
    switches: Switches,
    limits: Arc<Limits>,
    /// Know the terminals of Pi. Without them the session tells nothing about its background work.
    keepers: Option<Keepers>,
    was_running: bool,
    has_record_hook: bool,
    /// Locked while the session asks for the usage, so an older answer never comes after a newer one.
    archive: AsyncMutex<Archive>,
    state: Mutex<State>,
}

struct State {
    /// The process is gone, and the interface knows it.
    has_ended: bool,
    translator: Translator,
    queue: Queue,
    dialogs: Dialogs,
    config: Config,
    commands: Vec<Value>,
    bridge: Bridge,
    /// Whether an extension in this Pi takes voice messages.
    takes_audio: bool,
    /// Whether the bridge says that a subscription pays the model of this Pi.
    on_subscription: bool,
    /// The provider whose limits the bridge told last.
    limits_provider: Option<String>,
    title: Option<String>,
    /// The file that told the folder of the session.
    file: Option<String>,
    /// The last stored entry that the converter looked at.
    last_entry: Option<String>,
    /// The terminals of running shell commands, by the ID of the Pi command.
    terminals: HashMap<String, Shell>,
    /// How many prompts were commands that leave no message in Pi.
    handled_commands: usize,
    /// How many compactions the user asked for that Pi did not end yet.
    asked_compactions: usize,
    /// How many changes of an option run. Their answers give all options.
    option_changes: usize,
    /// The user closes the session: what Pi does not answer any more is no news.
    closes: bool,
    /// The user stopped the work. Until the next prompt, Pi starts no work on its own, such as after the end
    /// of a background command.
    held: bool,
    standing: Standing,
    /// How many lines Pi printed since the host found or started it.
    printed: usize,
    /// The events of a Pi that this host found, until the stored conversation is there.
    backlog: Option<Backlog>,
    /// What the user typed in the terminal before the session was open here. Empty after that.
    typed: Option<Vec<Typed>>,
    /// The background terminals that the interface knows. Nothing before it has the conversation.
    background: Option<Vec<CommandTerminal>>,
}

struct Shell {
    terminal: String,
    request: Value,
}

impl Session {
    /// The session that this process opens or already has.
    pub fn new(
        id: String,
        folder: PathBuf,
        started: StartedPi,
        sink: Sink,
        switches: Switches,
        limits: Arc<Limits>,
        keepers: Option<Keepers>,
    ) -> Arc<Self> {
        let StartedPi { rpc, output, past, has_record_hook } = started;
        let was_running = past.is_some();
        let printed = past.as_ref().map_or(0, Past::output_lines);
        let state = State {
            has_ended: false,
            translator: Translator::new(folder),
            queue: Queue::default(),
            dialogs: Dialogs::default(),
            config: Config::default(),
            commands: Vec::new(),
            bridge: Bridge::default(),
            takes_audio: false,
            on_subscription: false,
            limits_provider: None,
            title: None,
            file: None,
            last_entry: None,
            terminals: HashMap::new(),
            handled_commands: 0,
            asked_compactions: 0,
            option_changes: 0,
            closes: false,
            held: false,
            standing: Standing::default(),
            printed,
            backlog: past.map(Backlog::new),
            typed: Some(Vec::new()),
            background: None,
        };
        let archive = AsyncMutex::default();
        let state = Mutex::new(state);
        let session =
            Arc::new(Self { id, rpc, sink, switches, limits, keepers, was_running, has_record_hook, archive, state });
        tokio::spawn(session.clone().read(output));
        if let Some(keepers) = &session.keepers {
            tokio::spawn(follow_background(Arc::downgrade(&session), keepers.terminals().follow()));
        }
        session
    }

    /// Whether Pi worked before this host found it.
    pub fn was_running(&self) -> bool {
        self.was_running
    }

    pub fn has_record_hook(&self) -> bool {
        self.has_record_hook
    }

    pub fn takes_audio(&self) -> bool {
        self.state().takes_audio
    }

    /// Whether Pi works on without the host.
    pub fn is_kept(&self) -> bool {
        matches!(self.rpc.process(), AgentProcess::Kept(_))
    }

    pub fn is_alive(&self) -> bool {
        self.rpc.process().is_alive()
    }

    pub fn info(&self) -> Value {
        let state = self.state();
        json!({ "sessionId": self.id, "cwd": state.translator.folder(), "title": state.title })
    }

    /// The settings and commands, for the answer that opens the session.
    pub async fn load_setup(&self, initial_options: &[Value], cause: Option<usize>) -> Result<Outcome, Failure> {
        self.load_config(cause).await?;
        for option in initial_options {
            self.set_option(option, cause).await?;
        }
        let commands = self.call(json!({ "type": "get_commands" }), cause).await?;
        let switches = self.switches.clone();
        let current = waiting(move || switches.current()).await;

        let mut state = self.state();
        let list = commands.result["commands"].as_array();
        state.bridge.find_in(list.map_or(&[], Vec::as_slice));
        let rewinds = state.bridge.rewinds();
        state.translator.set_rewinds(rewinds);
        self.tell_switches_with(&mut state, current);
        state.commands = available_commands(&commands.result["commands"]);
        Ok(Outcome {
            result: json!({
                "configOptions": state.config.options(),
                "availableCommands": state.commands,
                "_meta": { FOLDER: state.translator.folder(), AUDIO: state.takes_audio },
            }),
            cause: commands.cause,
        })
    }

    /// Tells the interface each background terminal that changed. Returns whether other terminals run now.
    fn tell_background(&self, state: &mut State, commands: Vec<CommandTerminal>, cause: Option<usize>) -> bool {
        let known = state.background.take().unwrap_or_default();
        for command in commands.iter().filter(|command| !known.contains(command)) {
            self.update(command.update(), cause);
        }
        let running = commands.iter().filter(|command| command.is_running()).map(|command| command.id().to_owned());
        let is_news = state.translator.set_background(running.collect());
        state.background = Some(commands);
        is_news
    }

    /// Ends one command in the background. The next update of its terminal confirms it.
    pub async fn end_command(&self, id: &Value) -> Result<(), Failure> {
        let keepers = self.keepers.as_ref();
        let running = keepers.zip(id.as_str()).and_then(|(keepers, id)| {
            let command = keepers.terminals().find(id).filter(|command| command.runs_for(&self.id))?;
            Some((keepers, command))
        });
        let (keepers, command) = running.ok_or_else(|| Failure::invalid("The command does not run any more"))?;
        Ok(keepers.end_command(&command).await?)
    }

    /// The session is open: what the user types in the terminal reaches it from now on.
    pub fn pass_typed(&self) {
        let mut state = self.state();
        for typed in state.typed.take().into_iter().flatten() {
            self.sink.typed(&self.id, typed);
        }
    }

    /// The user writes to Pi in a window.
    pub fn user_writes(&self) {
        if let AgentProcess::Kept(process) = self.rpc.process() {
            process.user_writes();
        }
    }

    /// Pi gets this message from the terminal, so the keeper can forget it.
    pub fn took(&self, letter: &str) {
        if let AgentProcess::Kept(process) = self.rpc.process() {
            process.taken(letter);
        }
    }

    /// Takes the events that Pi sent before the session was ready for them. No event comes in between while the
    /// caller holds the returned state. `cause` is the journal line that stands for the ones from before this host.
    fn catch_up(self: &Arc<Self>, cause: Option<usize>) -> MutexGuard<'_, State> {
        let past = self.state().backlog.as_mut().map(|backlog| mem::take(&mut backlog.past)).unwrap_or_default();
        if !past.is_empty() {
            let count = past.len();
            self.rpc.log().note(format!("Session {} has {count} events from before this host", self.id));
        }
        for record in past {
            self.take_event(record, cause);
        }

        let mut state = self.state();
        while let Some(backlog) = &mut state.backlog {
            if backlog.live.is_empty() {
                state.backlog = None;
                let settled = !state.translator.is_running();
                tokio::spawn(self.clone().refresh(settled));
                break;
            }
            let live = mem::take(&mut backlog.live);
            drop(state);
            for record in live {
                self.take_event(record, None);
            }
            state = self.state();
        }
        state
    }

    /// Lets the keeper forget the events up to now, if the stored entries of an answer stand for all of them.
    fn checkpoint(&self, state: &State, last_entry: Option<&str>, leaf: &Value) {
        let AgentProcess::Kept(process) = self.rpc.process() else {
            return;
        };
        let works = state.translator.is_running() || !state.terminals.is_empty();
        if works || state.backlog.is_some() {
            return;
        }
        let covered = Covered {
            last_entry: last_entry.map(str::to_owned).or_else(|| state.last_entry.clone()),
            leaf: leaf.clone(),
            standing: state.standing.clone(),
        };
        let covered = serde_json::to_value(covered).expect("the state has only text keys");
        process.checkpoint(state.printed, covered);
    }

    pub fn submit(self: &Arc<Self>, prompt: Prompt) {
        self.state().held = false;
        let message = prompt.command["message"].as_str().unwrap_or_default();
        if let Some(instructions) = compact_instructions(message) {
            let instructions = instructions.to_owned();
            tokio::spawn(self.clone().compact(prompt, instructions));
            return;
        }
        let mut state = self.state();
        state.queue.push(prompt);
        self.send_next(&mut state);
    }

    /// Stops the work and takes back every prompt that is not in the conversation.
    pub fn cancel(self: &Arc<Self>, cause: Option<usize>) {
        self.withdraw_prompts();
        self.stop_work(cause);
    }

    fn withdraw_prompts(&self) {
        let withdrawn = {
            let mut state = self.state();
            state.held = true;
            state.queue.withdraw_all()
        };
        for prompt in withdrawn {
            self.sink.answer(&prompt.request, Err(Failure::cancelled()));
        }
    }

    /// Takes back one open request. Returns `false` if this session does not know it.
    pub fn cancel_request(self: &Arc<Self>, request: &Value, cause: Option<usize>) -> bool {
        let withdrawal = {
            let mut state = self.state();
            if state.terminals.values().any(|shell| shell.request == *request) {
                self.tell_pi(json!({ "type": "abort_bash" }), cause);
                return true;
            }
            state.queue.withdraw(request)
        };
        let prompt = match withdrawal {
            Withdrawal::Done(prompt) => prompt,
            Withdrawal::InPi(prompt) => {
                self.clear_pi_queue(cause);
                prompt
            }
            Withdrawal::Unknown => return false,
        };
        self.sink.answer(&prompt.request, Err(Failure::cancelled()));
        true
    }

    /// Hands the answer of the user to the extension. Returns `false` if this session did not ask.
    pub fn answer_dialog(&self, answer: &Value, cause: Option<usize>) -> bool {
        let record = {
            let mut state = self.state();
            let Some(record) = state.dialogs.answer(answer) else {
                return false;
            };
            state.standing.drop_question(&record["id"]);
            record
        };
        self.rpc.tell(record, cause);
        true
    }

    pub async fn set_option(&self, option: &Value, cause: Option<usize>) -> Result<Outcome, Failure> {
        let command = set_command(option).map_err(Failure::invalid)?;
        self.state().option_changes += 1;
        let changed = self.change_option(command, cause).await;
        self.state().option_changes -= 1;
        changed
    }

    async fn change_option(&self, command: Value, cause: Option<usize>) -> Result<Outcome, Failure> {
        self.call(command, cause).await?;
        let cause = self.load_config(cause).await?;
        let options = self.state().config.options();
        Ok(Outcome { result: json!({ "configOptions": options }), cause })
    }

    pub async fn set_title(&self, title: &Value, cause: Option<usize>) -> Result<Outcome, Failure> {
        let command = json!({ "type": "set_session_name", "name": title });
        let outcome = self.call(command, cause).await?;
        self.state().title = title.as_str().map(str::to_owned);
        Ok(Outcome { result: json!({ "title": title }), cause: outcome.cause })
    }

    /// Runs a command of the user in the shell of the session.
    pub async fn run_shell(&self, request: Value, params: &Value, cause: Option<usize>) -> Result<Outcome, Failure> {
        let command = params["command"].as_str().ok_or_else(|| Failure::invalid("The command is missing"))?;
        let id = self.rpc.new_id();
        let terminal = format!("shell-{id}");
        let shell = Shell { terminal: terminal.clone(), request };
        let folder = {
            let mut state = self.state();
            state.terminals.insert(id.clone(), shell);
            state.translator.folder().to_string_lossy().into_owned()
        };
        self.update(history::shell_start(&terminal, command, &folder), cause);

        let record = json!({
            "type": "bash",
            "command": command,
            "excludeFromContext": params["excludeFromContext"] == true,
        });
        let answer = self.rpc.call_with_id(&id, record, cause).await;
        self.state().terminals.remove(&id);

        let answer = answer?;
        let exit_code = &answer.result["exitCode"];
        self.update(history::shell_end(&terminal, exit_code), answer.cause);
        Ok(Outcome { result: json!({ "terminalId": terminal, "exitCode": exit_code }), cause: answer.cause })
    }

    /// Ends the work and the process. Pi stops its work itself when its input ends. An `abort` before that would look
    /// like the stop button, and an extension could not leave its question open.
    pub async fn close(self: &Arc<Self>, cause: Option<usize>) {
        self.state().closes = true;
        if self.is_alive() {
            self.withdraw_prompts();
            self.clear_pi_queue(cause);
        }
        self.rpc.process().stop().await;
    }

    async fn compact(self: Arc<Self>, prompt: Prompt, instructions: String) {
        let message = {
            let mut state = self.state();
            if state.translator.is_running() {
                let failure = Failure::new(INVALID_REQUEST, "Pi compacts only an idle session");
                self.sink.answer(&prompt.request, Err(failure));
                return;
            }
            state.asked_compactions += 1;
            state.next_handled_command()
        };
        self.show_handled(&prompt, &message, prompt.cause);

        let mut command = json!({ "type": "compact" });
        if !instructions.is_empty() {
            command["customInstructions"] = instructions.into();
        }
        // The events of the compaction already tell the interface how it ended.
        let _ = self.call(command, prompt.cause).await;
        let mut state = self.state();
        state.asked_compactions -= 1;
        self.send_next(&mut state);
    }

    async fn read(self: Arc<Self>, mut output: mpsc::UnboundedReceiver<Output>) {
        while let Some(output) = output.recv().await {
            match output {
                Output::Line(line) => self.receive_line(line, None),
                Output::LongAnswer { line, entries } => self.receive_line(line, Some(entries)),
                Output::Typed(typed) => self.take_typed(typed),
                Output::Room(room) => self.sink.release(room),
                Output::ErrorLine(line) => self.rpc.receive_error_line(line),
                Output::Exited(note) => {
                    self.rpc.log().note(format!("{note} (session {})", self.id));
                    self.rpc.exited(note);
                }
            }
        }
        self.end();
    }

    fn take_typed(&self, typed: Typed) {
        match &mut self.state().typed {
            Some(waiting) => waiting.push(typed),
            None => self.sink.typed(&self.id, typed),
        }
    }

    /// The process is gone. Answers everything that waits for it.
    fn end(&self) {
        self.rpc.fail_calls();
        let mut state = self.state();
        state.has_ended = true;
        for prompt in state.queue.withdraw_all() {
            let failure = Failure::internal(EXITED);
            self.sink.answer(&prompt.request, Err(failure));
        }
        for dialog in state.dialogs.close_all() {
            self.cancel_question(&dialog);
        }
        for update in state.translator.break_off(EXITED) {
            self.update(update, None);
        }
        self.sink.session_ended(&self.id);
    }

    fn receive_line(self: &Arc<Self>, line: String, entries: Option<Entries>) {
        self.state().printed += 1;
        match json_line::parse(&line) {
            Ok(record) => self.receive(record, entries),
            Err(_) => self.rpc.log().text(Direction::FromAgent, line),
        }
    }

    fn receive(self: &Arc<Self>, record: Value, entries: Option<Entries>) {
        if record["type"] == "response" {
            return self.receive_answer(record, entries);
        }
        if let Some(backlog) = &mut self.state().backlog {
            backlog.live.push(record);
            return;
        }
        self.take_event(record, None);
    }

    /// `past` is the journal line that stands for an event from before this host.
    fn take_event(self: &Arc<Self>, record: Value, past: Option<usize>) {
        self.state().standing.keep(&record);
        match record["type"].as_str().unwrap_or_default() {
            "extension_ui_request" => self.receive_ui_request(record, past),
            "queue_update" => {
                let mut state = self.state();
                state.queue.update(&record);
                let seq = self.log_event(record, past, None, false);
                let mut params = state.queue.content();
                params["sessionId"] = self.id.as_str().into();
                let message = json!({ "jsonrpc": "2.0", "method": "_app.circus/queue", "params": params });
                self.sink.send(message, seq);
            }
            "bash_execution_update" => self.receive_shell_output(record, past),
            "entry_appended" if self.switches.want(&record["entry"]) => {
                let seq = self.log_event(record.clone(), past, None, false);
                self.tell_entries(vec![record["entry"].clone()], seq);
            }
            "thinking_level_changed" => {
                let mut state = self.state();
                state.config.state["thinkingLevel"] = record["level"].clone();
                if state.option_changes > 0 {
                    // A new model can change the level. Pi says so before it names the new model.
                    let reason = "The answer to the change gives all options";
                    self.log_event(record, past, Some(reason), false);
                    return;
                }
                let options = state.config.options();
                let seq = self.log_event(record, past, None, false);
                self.update(config_update(options), seq);
            }
            _ => self.receive_event(record, past),
        }
    }

    /// Writes an event to the journal, but not one of the past: they can be hundreds of megabytes. The journal of the
    /// former host has the ones that it heard.
    fn log_event(
        &self,
        record: Value,
        past: Option<usize>,
        skipped: Option<&'static str>,
        unknown: bool,
    ) -> Option<usize> {
        past.or_else(|| self.rpc.log_event(record, skipped, unknown))
    }

    fn receive_event(self: &Arc<Self>, record: Value, past: Option<usize>) {
        let mut state = self.state();
        let translation = state.translator.translate(&record);
        let kind = record["type"].as_str().unwrap_or_default().to_owned();
        if kind == "session_info_changed" {
            state.title = record["name"].as_str().map(str::to_owned);
        }
        let begins_answer = kind == "message_start" && record["message"]["role"] == "assistant";

        let asked = kind == "compaction_start" && record["reason"] == MANUAL && state.asked_compactions > 0;
        let kept = record["result"]["firstKeptEntryId"].as_str().map(str::to_owned);

        let (mut updates, skipped, unknown) = match translation {
            Translation::Updates(updates) => (updates, None, false),
            Translation::Skipped(reason) => (Vec::new(), Some(reason), false),
            Translation::Unknown => (Vec::new(), None, true),
        };
        if asked && let Some(compaction) = updates.last_mut() {
            add_meta(compaction, COMPACTION_REASON, &MANUAL.into());
        }
        let seq = self.log_event(record, past, skipped, unknown);
        for update in updates {
            let message = (update["sessionUpdate"] == "user_message").then(|| update["messageId"].clone());
            self.update(update, seq);
            if let Some(message) = message
                && let Some(prompt) = state.queue.message_started()
            {
                let result = json!({ "messageId": message });
                self.sink.answer(&prompt.request, Ok(Outcome { result, cause: seq }));
            }
        }

        match kind.as_str() {
            "agent_start" if state.held => self.tell_pi(json!({ "type": "abort" }), seq),
            // The session asks once after it caught up.
            _ if state.backlog.is_some() => {}
            "agent_start" => {
                tokio::spawn(self.clone().look_for_folder());
            }
            // Pi has the message of the user in its file now, so the user can go back to it during the work.
            "message_start" if begins_answer && state.translator.has_message_without_cursor() => {
                let session = self.clone();
                // After a failure, the end of the work asks again.
                tokio::spawn(async move { session.tell_cursors().await });
            }
            "turn_end" => {
                tokio::spawn(self.clone().refresh(false));
            }
            "compaction_end" => {
                let session = self.clone();
                let compaction = state.translator.compaction().to_owned();
                tokio::spawn(async move {
                    // After a failure, the next replay takes the cursors back.
                    let _ = session.read_compacted(&compaction, kept).await;
                    session.refresh(false).await;
                });
            }
            "agent_settled" => {
                tokio::spawn(self.clone().refresh(true));
            }
            _ => {}
        }
        self.send_next(&mut state);
    }

    fn receive_answer(self: &Arc<Self>, mut record: Value, entries: Option<Entries>) {
        let mut state = self.state();
        if record["command"] == "get_entries" && record["success"] == true {
            let data = &record["data"];
            let last_entry = match &entries {
                Some(entries) => entries.last_id(),
                None => last_id(data["entries"].as_array().map_or(&[], Vec::as_slice)),
            };
            self.checkpoint(&state, last_entry, &data["leafId"]);
        }
        if !state.queue.awaits_answer(&record["id"]) {
            drop(state);
            self.rpc.receive_answer(record, entries);
            return;
        }

        let disposition = record["data"]["disposition"].take();
        record["data"]["disposition"] = disposition.clone();
        let error = (record["success"] != true).then(|| record["error"].as_str().unwrap_or("Pi refused").to_owned());
        let seq = self.rpc.receive_answer(record, entries);

        if let Some(error) = error {
            // The prompt and the start of the compaction crossed.
            if state.translator.compacts() {
                state.queue.postponed();
            } else if let Some(prompt) = state.queue.refused() {
                let failure = rpc::refusal(error).caused_by(seq);
                self.sink.answer(&prompt.request, Err(failure));
            }
        } else {
            let disposition = disposition.as_str().unwrap_or_default();
            match state.queue.accepted(disposition) {
                Accepted::MessageFollows => {}
                Accepted::Handled(prompt) => {
                    let message = state.next_handled_command();
                    self.show_handled(&prompt, &message, seq);
                }
                Accepted::Withdrawn => {
                    state.queue.clear();
                    self.spawn_clear(seq);
                    if disposition == "started" {
                        self.tell_pi(json!({ "type": "abort" }), seq);
                    }
                }
            }
        }
        self.send_next(&mut state);
    }

    fn receive_ui_request(self: &Arc<Self>, record: Value, past: Option<usize>) {
        let mut state = self.state();
        if let Some(takes_audio) = voice::declared(&record) {
            let seq = self.log_event(record, past, None, false);
            if takes_audio != mem::replace(&mut state.takes_audio, takes_audio) {
                let update = json!({ "sessionUpdate": "session_info_update", "_meta": { AUDIO: takes_audio } });
                self.update(update, seq);
            }
            return;
        }
        if let Some(on_subscription) = subscription_told(&record) {
            self.log_event(record, past, None, false);
            if on_subscription != mem::replace(&mut state.on_subscription, on_subscription) {
                tokio::spawn(self.clone().refresh(false));
            }
            return;
        }
        if let Some(told) = limits::told(&record) {
            let seq = self.log_event(record, past, None, false);
            // The ones from before this host are old, and the host asks for new ones.
            if past.is_none() && self.switches.wants_limits() {
                state.limits_provider = told["provider"].as_str().map(str::to_owned);
                self.limits.take(&told, seq);
            }
            return;
        }
        let pi_id = record["id"].clone();
        match state.dialogs.show(&self.id, &record) {
            Shown::Question { id, request, limit } => {
                let seq = self.log_event(record, past, None, false);
                self.sink.send(request, seq);
                if let Some(limit) = limit {
                    let session = self.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(limit).await;
                        let expired = {
                            let mut state = session.state();
                            state.standing.drop_question(&pi_id);
                            state.dialogs.expire(&id)
                        };
                        if expired {
                            session.cancel_question(&id.into());
                        }
                    });
                }
            }
            Shown::Update(update) => {
                let seq = self.log_event(record, past, None, false);
                self.update(update, seq);
            }
            Shown::Notification(message) => {
                let seq = self.log_event(record, past, None, false);
                self.sink.send(message, seq);
            }
            Shown::Skipped(reason) => {
                self.log_event(record, past, Some(reason), false);
            }
            Shown::Unknown => {
                self.log_event(record, past, None, true);
            }
        }
    }

    fn receive_shell_output(&self, record: Value, past: Option<usize>) {
        let state = self.state();
        let update = record["id"].as_str().and_then(|id| state.terminals.get(id)).map(|shell| {
            let output = record["delta"].as_str().unwrap_or_default();
            history::shell_output(&shell.terminal, output)
        });
        let unknown = update.is_none();
        let seq = self.log_event(record, past, None, unknown);
        if let Some(update) = update {
            self.update(update, seq);
        }
    }

    /// Asks for what Pi does not send by itself: the usage, and after the work also cursors and settings.
    async fn refresh(self: Arc<Self>, settled: bool) {
        if let Err(failure) = self.try_refresh(settled).await
            && self.is_alive()
            && !self.state().closes
        {
            let update = notice("warning", "Pi did not report its state", None);
            self.update(update, None);
            self.rpc.log().note(format!("Session {}: {failure:?}", self.id));
        }
    }

    async fn try_refresh(&self, settled: bool) -> Result<(), Failure> {
        if settled {
            self.tell_cursors().await?;
            self.tell_config().await?;
        }
        // The last, because the first look at a large archive takes seconds.
        self.tell_usage().await
    }

    async fn tell_config(&self) -> Result<(), Failure> {
        let before = self.state().config.options();
        let cause = self.load_config(None).await?;
        let options = self.state().config.options();
        if options != before {
            self.update(config_update(options), cause);
        }
        Ok(())
    }

    async fn tell_usage(&self) -> Result<(), Failure> {
        let mut archive = self.archive.lock().await;
        let stats = loop {
            let mut stats = self.call(json!({ "type": "get_session_stats" }), None).await?;
            // Only a session in memory has no file.
            let Some(file) = stats.result["sessionFile"].as_str().map(PathBuf::from) else { break stats };
            // After a cut, Pi counts again: its answer can be from before it.
            if !archive.follow(file).await? {
                archive.cut().add_to(&mut stats.result);
                break stats;
            }
        };
        let on_subscription = self.state().on_subscription;
        self.update(usage_update(&stats.result, on_subscription), stats.cause);
        Ok(())
    }

    /// An extension of Pi, such as Teleport, moves a session between two runs. No event tells it.
    async fn look_for_folder(self: Arc<Self>) {
        // A failure means that the process is gone, and `end` tells it.
        if let Ok(current) = self.call(json!({ "type": "get_state" }), None).await {
            self.follow_folder(&current).await;
        }
    }

    /// A session that moves gets a new file.
    async fn follow_folder(&self, current: &Outcome) {
        let Some(file) = current.result["sessionFile"].as_str() else {
            return;
        };
        if self.state().file.as_deref() == Some(file) {
            return;
        }
        // Pi writes the file of a new session with its first answer. Until then the session is where it started.
        let Ok(folder) = stored::folder_of(file).await else {
            return;
        };
        let mut state = self.state();
        state.file = Some(file.to_owned());
        if state.translator.folder() != folder {
            let update = json!({ "sessionUpdate": "session_info_update", "_meta": { FOLDER: folder } });
            state.translator.move_to(folder);
            self.update(update, current.cause);
        }
    }

    async fn load_config(&self, cause: Option<usize>) -> Result<Option<usize>, Failure> {
        // Without this first answer the process ended before it opened the session.
        let mut current = self.call(json!({ "type": "get_state" }), cause).await.map_err(|failure| {
            if self.is_alive() {
                failure
            } else {
                Failure::new(NOT_FOUND, format!("Pi did not open session {}", self.id))
            }
        })?;
        self.follow_folder(&current).await;
        let mut models = self.call(json!({ "type": "get_available_models" }), cause).await?;
        let mut levels = self.call(json!({ "type": "get_available_thinking_levels" }), cause).await?;

        let mut state = self.state();
        state.title = current.result["sessionName"].as_str().map(str::to_owned);
        state.config = Config {
            state: current.result.take(),
            models: take_list(&mut models.result["models"]),
            thinking_levels: take_list(&mut levels.result["levels"]),
        };
        Ok(levels.cause)
    }

    fn send_next(&self, state: &mut State) {
        while state.takes_prompts()
            && let Some(prompt) = state.queue.next()
        {
            let id = self.rpc.new_id();
            match self.rpc.send(&id, prompt.command.clone(), prompt.cause) {
                Ok(()) => state.queue.submitted(id, prompt),
                Err(_) => {
                    let failure = Failure::internal(EXITED);
                    self.sink.answer(&prompt.request, Err(failure));
                }
            }
        }
    }

    fn show_handled(&self, prompt: &Prompt, message: &str, cause: Option<usize>) {
        let text = prompt.command["message"].as_str().unwrap_or_default();
        let update = json!({
            "sessionUpdate": "user_message",
            "messageId": message,
            "content": [text_block(text)],
        });
        self.update(update, cause);
        let result = json!({ "messageId": message });
        self.sink.answer(&prompt.request, Ok(Outcome { result, cause }));
    }

    fn stop_work(self: &Arc<Self>, cause: Option<usize>) {
        self.clear_pi_queue(cause);
        self.tell_pi(json!({ "type": "abort" }), cause);
    }

    fn clear_pi_queue(self: &Arc<Self>, cause: Option<usize>) {
        self.state().queue.clear();
        self.spawn_clear(cause);
    }

    /// Empties the queues of Pi. The prompts that stay are sent again after its answer.
    fn spawn_clear(self: &Arc<Self>, cause: Option<usize>) {
        let session = self.clone();
        tokio::spawn(async move {
            // A failure means that the process is gone, and `end` answers what is left.
            let _ = session.call(json!({ "type": "clear_queue" }), cause).await;
            let mut state = session.state();
            state.queue.cleared();
            session.send_next(&mut state);
        });
    }

    fn tell_pi(&self, command: Value, cause: Option<usize>) {
        // An error means that the process is stopping, and its work ends with it.
        let _ = self.rpc.send(&self.rpc.new_id(), command, cause);
    }

    /// The IDs of the questions that wait for an answer.
    pub fn open_questions(&self) -> Vec<Value> {
        self.state().dialogs.open().map(|request| request["id"].clone()).collect()
    }

    /// Asks these questions once more, if they still wait. A replay removes them from every window that shows the
    /// session.
    pub fn ask_again(&self, questions: &[Value]) {
        let state = self.state();
        for request in state.dialogs.open().filter(|request| questions.contains(&request["id"])) {
            self.sink.send(request.clone(), None);
        }
    }

    fn cancel_question(&self, id: &Value) {
        let params = json!({ "requestId": id });
        let message = json!({ "jsonrpc": "2.0", "method": "$/cancel_request", "params": params });
        self.sink.send(message, None);
    }

    fn update(&self, update: Value, cause: Option<usize>) {
        self.sink.update(&self.id, update, cause);
    }

    /// For the slow tasks that no event waits for. The history takes what comes after the end of the session for new.
    fn update_while_open(&self, updates: Vec<Value>, cause: Option<usize>) -> Result<(), Failure> {
        let state = self.state();
        if state.has_ended {
            return Err(Failure::internal(EXITED));
        }
        updates.into_iter().for_each(|update| self.update(update, cause));
        Ok(())
    }

    async fn call(&self, command: Value, cause: Option<usize>) -> Result<Outcome, Failure> {
        self.rpc.call(command, cause).await
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("no code panics while it holds the state")
    }
}

/// Works until the session is gone.
async fn follow_background(session: Weak<Session>, mut terminals: watch::Receiver<HashMap<String, CommandTerminal>>) {
    while terminals.changed().await.is_ok() {
        let Some(session) = session.upgrade() else { return };
        let mut state = session.state();
        let commands = background_of(&terminals.borrow_and_update(), &session.id);
        // The end of the replay tells the first list.
        if state.background.is_some() && session.tell_background(&mut state, commands, None) {
            session.update(state.translator.state(), None);
        }
    }
}

impl State {
    fn takes_prompts(&self) -> bool {
        self.asked_compactions == 0 && self.translator.takes_prompts()
    }

    /// Pi does not store these prompts, so their messages are missing in a replay.
    fn next_handled_command(&mut self) -> String {
        self.handled_commands += 1;
        format!("command-{}", self.handled_commands)
    }
}

/// The text after `/compact`. Pi offers the compaction as a request, not as a command.
fn compact_instructions(message: &str) -> Option<&str> {
    let rest = message.strip_prefix("/compact")?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim())
}

fn usage_update(stats: &Value, on_subscription: bool) -> Value {
    let mut update = json!({
        "sessionUpdate": "usage_update",
        "used": stats["contextUsage"]["tokens"],
        "size": stats["contextUsage"]["contextWindow"],
        "cost": { "amount": stats["cost"], "currency": "USD" },
        "cumulativeUsage": token_counts(&stats["tokens"]),
    });
    if on_subscription {
        update["_meta"] = json!({ SUBSCRIPTION: true });
    }
    update
}

/// The bridge says it in a status line, as in [`voice`].
fn subscription_told(request: &Value) -> Option<bool> {
    (request["method"] == "setStatus" && request["statusKey"] == "circus:subscription")
        .then(|| request["statusText"] == "true")
}

fn config_update(options: Vec<Value>) -> Value {
    json!({ "sessionUpdate": "config_option_update", "configOptions": options })
}

fn take_list(value: &mut Value) -> Vec<Value> {
    match value.take() {
        Value::Array(list) => list,
        _ => Vec::new(),
    }
}
