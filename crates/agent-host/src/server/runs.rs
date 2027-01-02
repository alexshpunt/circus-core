//! Starts the routines of the clowns at their times. A run is a chat of its own, most of the time a fork of the chat of
//! the clown. The runner gives it the task, follows it to its end and brings the result into the chat of the clown.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use anyhow::{Context, Result};
use serde_json::{Value, json};
use tokio::{
    task::AbortHandle,
    time::{Instant, MissedTickBehavior, interval, sleep},
};

use super::{
    Failure, Host,
    closing::CLOSE_LIMIT,
    helpers::{OPEN_LIMIT, set_options},
    titles::set_title,
};
use crate::{
    clowns::{CLOWN, Clown, Clowns, Wanted},
    connection::{Connection, OWN_REQUEST},
    convert::{meta::FROM_CORE, text_block},
    history::{About, Conversation, Owner},
    journal::Reader,
    keeper::{Keepers, Knock, Life},
    routines::{Listed, Removed, Routine, Routines, Run, State},
    waiting::waiting,
};

/// The type of the entry in the chat of the clown, which the interface shows as a row.
const RESULT: &str = "routine-result";
/// A sleep of the computer stops a longer wait, so the runner looks at the clock instead.
const LOOK_AT_CLOCK: Duration = Duration::from_secs(5);
const LOOK_AT_RUN: Duration = Duration::from_secs(1);
/// The end of a helper or of a command in the background reaches the agent a moment later and wakes it.
const REST: Duration = Duration::from_secs(3);
const DELETED: &str = "The routine was deleted before the clown began";
/// The first messages for a clown that an agent made.
const BEGIN: &str = "<circus from=\"Circus\">Another agent of this project made you just now. Your AGENTS.md has your task. \
    Begin with it. If it has set times, make a routine for it.</circus>";
const INTRODUCE: &str = "<circus from=\"Circus\">Another agent of this project made you just now. Introduce yourself to \
    your user in a few words.</circus>";
const ENDED: &str = "The agent ended before the work was done";

pub struct Runner {
    host: Arc<Host>,
    clowns: Arc<Clowns>,
    routines: Arc<Routines>,
    keepers: Keepers,
    /// The tasks that follow the runs, by the ID of the run.
    tasks: Mutex<HashMap<String, AbortHandle>>,
}

/// The chat of a run.
struct Chat {
    connection: Arc<Connection>,
    agent: String,
    session: String,
    /// Has everything since the start of the work.
    news: Reader,
    /// The agent got the task from a former host.
    is_taken_over: bool,
}

/// What the agent did after the last message to it.
struct LastWork {
    message: String,
    /// The agent ended its work with a message.
    has_ended: bool,
}

impl Runner {
    pub fn new(host: Arc<Host>, clowns: Arc<Clowns>, routines: Arc<Routines>, keepers: Keepers) -> Arc<Self> {
        Arc::new(Self { host, clowns, routines, keepers, tasks: Mutex::default() })
    }

    /// Works until the host ends.
    pub async fn keep_time(self: Arc<Self>) {
        if let Err(error) = self.go_on().await {
            println!("The runs of the former host have no end: {error:#}");
        }
        loop {
            if let Err(error) = self.start_due().await {
                println!("The routines wait: {error:#}");
            }
            sleep(LOOK_AT_CLOCK).await;
        }
    }

    /// Takes over what the former host left: runs that work on, results that no model got, and results that no chat
    /// shows.
    pub async fn go_on(self: &Arc<Self>) -> Result<()> {
        self.end_lost().await?;
        let (routines, clowns) = (self.routines.clone(), self.clowns.clone());
        let open = waiting(move || {
            for run in routines.untold()? {
                let routine = routines.find(&run.routine)?;
                if let Some((agent, session)) = clowns.find(&routine.clown)?.and_then(chat_of) {
                    routines.tell_model(&agent, &session, &routine, &run);
                }
            }
            anyhow::Ok([routines.unsettled()?, routines.open_runs()?].concat())
        });
        for run in open.await? {
            let (routine, clown) = self.owner_of(&run.routine).await?;
            self.follow(run, routine, clown);
        }
        Ok(())
    }

    /// Starts each routine whose time is there.
    pub async fn start_due(self: &Arc<Self>) -> Result<()> {
        let routines = self.routines.clone();
        for routine in waiting(move || routines.due()).await? {
            let id = routine.id;
            if let Err(error) = self.start(&id, false).await {
                println!("A routine does not start: {error:#}");
            }
        }
        Ok(())
    }

    /// Returns nothing if the last run is not over. A clown in the archive works only when the user asks for it.
    pub async fn start(self: &Arc<Self>, routine: &str, by_hand: bool) -> Result<Option<Run>> {
        let (routine, clown) = self.owner_of(routine).await?;
        let (routines, id, agent) = (self.routines.clone(), routine.id.clone(), clown.about.agent.clone());
        let is_away = clown.about.archived && !by_hand;
        let run =
            waiting(move || if is_away { routines.skip(&id).map(|()| None) } else { routines.begin(&id, &agent) });
        let run = run.await?;
        if let Some(run) = &run {
            self.follow(run.clone(), routine, clown);
        }
        Ok(run)
    }

    /// Makes a clown that another agent wants, and lets it begin with its task. Its chat opens first, so the windows never
    /// see it without one. It learns with the first message that it is a clown.
    pub(super) async fn make_clown(&self, mut wanted: Wanted) -> Result<Clown, Failure> {
        let connection = self.host.running(self.host.slot(&wanted.agent)?).await?;
        let params = json!({ "cwd": wanted.works_in, "mcpServers": [] });
        let mut opened = connection.ask("session/new", params, OPEN_LIMIT).await?;
        let session = opened["sessionId"].as_str().context("the agent named no session")?.to_owned();
        let made = async {
            let known = opened["configOptions"].take();
            let known = self.host.set_usual_options(&connection, &wanted.agent, &session, known).await;
            set_options(&connection, &session, known, choice(&wanted.model, &wanted.level)).await?;
            wanted.session = Some(session.clone());
            let has_task = !wanted.task.trim().is_empty();
            let clowns = self.clowns.clone();
            Ok::<_, Failure>((waiting(move || clowns.create(wanted)).await?, has_task))
        };
        let (clown, has_task) = match made.await {
            Ok(made) => made,
            Err(failure) => {
                let _ = connection.ask("session/close", json!({ "sessionId": session }), CLOSE_LIMIT).await;
                return Err(failure);
            }
        };
        if let Err(failure) = set_title(&connection, &session, &clown.about.name).await {
            println!("The chat of a clown has no title: {}", failure.message);
        }
        let start = if has_task { BEGIN } else { INTRODUCE };
        connection.send(prompt(&format!("{OWN_REQUEST}clown/{}", clown.id), &session, start))?;
        Ok(clown)
    }

    async fn owner_of(&self, routine: &str) -> Result<(Routine, Clown)> {
        let (routines, clowns, id) = (self.routines.clone(), self.clowns.clone(), routine.to_owned());
        waiting(move || {
            let routine = routines.find(&id)?;
            let clown = clowns.find(&routine.clown)?.context("The clown does not exist any more")?;
            Ok((routine, clown))
        })
        .await
    }

    /// For the end of the host. The runs work on, and the next host follows them.
    pub fn leave_all(&self) {
        for (_, task) in self.tasks().drain() {
            task.abort();
        }
    }

    /// The user deleted the routine of these runs, so their chats go too.
    pub async fn end(&self, Removed { routine, runs }: Removed) {
        for run in runs {
            // Its task closes the chat as soon as it is open.
            if run.session.is_none() {
                continue;
            }
            if let Some(task) = self.tasks().remove(&run.id) {
                task.abort();
            }
            if let Err(failure) = self.forget(&run, &routine, None).await {
                println!("The chat of a deleted routine stays: {}", failure.message);
            }
        }
    }

    /// The clown is gone, and its routines go with it.
    pub async fn end_clown(&self, clown: &str) -> Result<()> {
        let (routines, id) = (self.routines.clone(), clown.to_owned());
        for removed in waiting(move || routines.remove_all(&id)).await? {
            self.end(removed).await;
        }
        Ok(())
    }

    /// The former host can end after it deleted a clown and before it deleted the routines.
    async fn end_lost(&self) -> Result<()> {
        let (routines, clowns) = (self.routines.clone(), self.clowns.clone());
        let lost = waiting(move || {
            let mut lost = HashSet::new();
            for Listed { routine, .. } in routines.list(None)? {
                if clowns.find(&routine.clown)?.is_none() {
                    lost.insert(routine.clown);
                }
            }
            anyhow::Ok(lost)
        });
        for clown in lost.await? {
            self.end_clown(&clown).await?;
        }
        Ok(())
    }

    fn follow(self: &Arc<Self>, run: Run, routine: Routine, clown: Clown) {
        let (runner, id) = (self.clone(), run.id.clone());
        // The task must find itself in the list at its end.
        let mut tasks = self.tasks();
        let task = tokio::spawn(async move {
            let id = run.id.clone();
            if let Err(failure) = runner.work(run, &routine, &clown).await {
                println!("The end of a run of {} is lost: {}", routine.about.name, failure.message);
            }
            runner.tasks().remove(&id);
        });
        tasks.insert(id, task.abort_handle());
    }

    async fn work(&self, run: Run, routine: &Routine, clown: &Clown) -> Result<(), Failure> {
        if run.ended.is_some() {
            return self.settle(&run, routine, clown).await;
        }
        let result = match self.open(&run, routine, clown).await {
            Ok(chat) => self.wait_for_end(chat, &run, routine).await.map_err(|error| format!("{error:#}")),
            Err(failure) => Err(failure.message),
        };
        let (routines, id) = (self.routines.clone(), run.id);
        // The user can delete the routine meanwhile.
        let Some((routine, run)) = waiting(move || routines.finish(&id, result)).await? else {
            return Ok(());
        };
        if run.is_told(routine.about.tell)
            && let Some((agent, session)) = chat_of(self.owner_of(&routine.id).await?.1)
        {
            self.routines.tell_model(&agent, &session, &routine, &run);
        }
        self.settle(&run, &routine, clown).await
    }

    /// Does what is left after the end of a run. The former host can have done a part of it.
    async fn settle(&self, run: &Run, routine: &Routine, clown: &Clown) -> Result<(), Failure> {
        if run.is_told(routine.about.tell) {
            self.show(routine, run).await?;
        }
        // The user finds the others in the sidebar.
        if run.state == State::Done {
            self.close(run, routine, Some(clown)).await?;
        }
        let (routines, id) = (self.routines.clone(), run.id.clone());
        waiting(move || routines.settled(&id)).await?;
        let (routines, id) = (self.routines.clone(), routine.id.clone());
        for old in waiting(move || routines.forget_old(&id)).await? {
            self.forget(&old, routine, Some(clown)).await?;
        }
        Ok(())
    }

    /// Opens the chat of a new run and gives it the task, or finds the chat of a run that works already.
    async fn open(&self, run: &Run, routine: &Routine, clown: &Clown) -> Result<Chat, Failure> {
        let slot = self.host.slot(&run.agent)?;
        let connection = self.host.running(slot).await?;
        let mut params = json!({ "cwd": clown.cwd(), "mcpServers": [], "_meta": { CLOWN: clown.id } });
        let agent = run.agent.clone();

        // A clown that got another agent has no chat with this one.
        let origin = clown.about.session.as_ref().filter(|_| !routine.about.clean);

        if let Some(session) = run.session.clone() {
            let news = self.host.journal.read_after(usize::MAX).without_native();
            let mut resume = params.clone();
            resume["sessionId"] = session.as_str().into();
            match connection.ask("session/resume", resume, OPEN_LIMIT).await {
                Ok(mut opened) => {
                    let chat = Chat { connection, agent, session, news, is_taken_over: true };
                    if run.state == State::Opening {
                        // The former host ended before it knew that the agent has the task.
                        if !self.has_task(&chat, routine).await? {
                            let known = opened["configOptions"].take();
                            return self.begin(chat, run, routine, clown, known).await;
                        }
                        let (routines, id) = (self.routines.clone(), run.id.clone());
                        waiting(move || routines.started(&id)).await?;
                    }
                    self.hear_helpers(&chat.session).await?;
                    return Ok(chat);
                }
                Err(failure) if run.state != State::Opening => return Err(failure.into()),
                Err(failure) => {
                    println!("A run of {} gets a new chat: {failure:#}", routine.about.name);
                    if let Err(failure) = self.close(run, routine, Some(clown)).await {
                        println!("The former chat of the run stays: {}", failure.message);
                    }
                }
            }
        }

        let method = if origin.is_some() { "session/fork" } else { "session/new" };
        if let Some(origin) = origin {
            params["sessionId"] = origin.as_str().into();
        }
        let mut opened = connection.ask(method, params, OPEN_LIMIT).await?;
        let session = opened["sessionId"].as_str().context("the agent named no session")?.to_owned();
        let (routines, id, name) = (self.routines.clone(), run.id.clone(), session.clone());
        if waiting(move || routines.opened(&id, &name)).await?.is_none() {
            let mut lost = run.clone();
            lost.session = Some(session);
            self.close(&lost, routine, Some(clown)).await?;
            return Err(Failure::refused(DELETED));
        }

        let known = opened["configOptions"].take();
        let news = self.host.journal.read_after(usize::MAX).without_native();
        let chat = Chat { connection, agent, session, news, is_taken_over: false };
        self.begin(chat, run, routine, clown, known).await
    }

    /// Gives the run its options and its task. `known` are the options of its open chat.
    async fn begin(
        &self,
        chat: Chat,
        run: &Run,
        routine: &Routine,
        clown: &Clown,
        mut known: Value,
    ) -> Result<Chat, Failure> {
        let Chat { connection, agent, session, .. } = &chat;
        let is_fork = clown.about.session.is_some() && !routine.about.clean;
        if !is_fork {
            known = self.host.set_usual_options(connection, agent, session, known).await;
            known = set_options(connection, session, known, choice(&clown.about.model, &clown.about.level)).await?;
        }
        set_options(connection, session, known, choice(&routine.about.model, &routine.about.level)).await?;
        if let Err(failure) = set_title(connection, session, &routine.about.name).await {
            println!("A run has no title: {}", failure.message);
        }

        let news = self.host.journal.read_after(usize::MAX).without_native();
        chat.send(&request(run), &task(routine))?;
        let (routines, id) = (self.routines.clone(), run.id.clone());
        waiting(move || routines.started(&id)).await?;
        Ok(Chat { news, is_taken_over: false, ..chat })
    }

    /// Whether the agent got the task from the former host. Its chat can begin with the conversation of the clown.
    async fn has_task(&self, chat: &Chat, routine: &Routine) -> Result<bool> {
        let updates = chat.last_updates().await?;
        let mut requests = updates.iter().rev().filter(|update| update["sessionUpdate"] == "user_message");
        Ok(requests.next().is_some_and(|request| text_of(request).contains(&sender(routine))))
    }

    /// Opens the helpers of this chat that are awake. An agent tells its state when it opens a session, and until then
    /// a host does not know that it works.
    async fn hear_helpers(&self, session: &str) -> Result<()> {
        for Knock { agent, session, folder } in self.helpers_of(session)? {
            let opened = async {
                if !self.keepers.is_awake(&session).await? {
                    return Ok(());
                }
                let connection = self.host.running(self.host.slot(&agent)?).await?;
                let params = json!({ "sessionId": session, "cwd": folder, "mcpServers": [] });
                connection.ask("session/resume", params, OPEN_LIMIT).await?;
                Ok::<_, Failure>(())
            };
            if let Err(failure) = opened.await {
                println!("A run does not know whether its helper {session} works: {}", failure.message);
            }
        }
        Ok(())
    }

    /// Returns the last message of the run, or fails with the reason why it has no result.
    async fn wait_for_end(&self, mut chat: Chat, run: &Run, routine: &Routine) -> Result<String> {
        let mut lives = self.keepers.lives();
        let mut now = Now::new(&chat, run);
        // An agent that ended together with the former host forgot that it worked.
        let mut can_be_broken = chat.is_taken_over;
        let mut told_waiting = run.state == State::Waiting;
        let mut busy = Instant::now();
        let mut looks = interval(LOOK_AT_RUN);
        looks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                line = chat.news.next() => match line {
                    Ok(Some(line)) => now.read(&line.json),
                    Ok(None) => std::future::pending().await,
                    // Too slow for this many lines. The next ones tell enough.
                    Err(_) => chat.news = self.host.journal.read_after(usize::MAX).without_native(),
                },
                Ok(Life::Lost(session)) = lives.recv() => {
                    if session == chat.session {
                        anyhow::bail!(ENDED);
                    }
                }
                _ = looks.tick() => {
                    if !chat.connection.is_alive() {
                        anyhow::bail!(ENDED);
                    }
                    let is_waiting = now.asks || !now.questions.is_empty();
                    if is_waiting != told_waiting {
                        let (routines, id) = (self.routines.clone(), run.id.clone());
                        waiting(move || routines.set_waiting(&id, is_waiting)).await?;
                        told_waiting = is_waiting;
                    }
                    if now.is_working || is_waiting || self.has_work(&chat.session, &now.working)? {
                        busy = Instant::now();
                    }
                    if busy.elapsed() < REST {
                        continue;
                    }
                    if let Some(reason) = now.failure {
                        anyhow::bail!(reason);
                    }
                    let last = chat.last_work().await?;
                    if can_be_broken && !last.has_ended {
                        can_be_broken = false;
                        chat.send(&format!("{}/again", request(run)), &again(routine))?;
                        now.is_working = true;
                        continue;
                    }
                    if !asks_user(&last.message) {
                        return Ok(last.message);
                    }
                    now.asks = true;
                }
            }
        }
    }

    /// Whether something will wake the agent of this chat: a command in the background or a helper.
    fn has_work(&self, session: &str, working: &HashSet<String>) -> Result<bool> {
        if self.keepers.terminals().follow().borrow().values().any(|terminal| terminal.runs_for(session)) {
            return Ok(true);
        }
        if working.is_empty() {
            return Ok(false);
        }
        Ok(self.helpers_of(session)?.iter().any(|helper| working.contains(&helper.session)))
    }

    /// The helpers of this chat, and the helpers of these.
    fn helpers_of(&self, session: &str) -> Result<Vec<Knock>> {
        let mut helpers = self.keepers.helpers()?;
        let owners: HashMap<_, _> = helpers
            .iter()
            .filter_map(|helper| Some((helper.session.session.clone(), helper.owner.as_ref()?.session.clone())))
            .collect();
        let works_for = |helper: &str| {
            let mut owner = owners.get(helper);
            // Two agents that own each other have no end.
            for _ in 0..owners.len() {
                match owner {
                    Some(name) if name == session => return true,
                    Some(name) => owner = owners.get(name),
                    None => return false,
                }
            }
            false
        };
        helpers.retain(|helper| works_for(&helper.session.session));
        Ok(helpers.into_iter().map(|helper| helper.session).collect())
    }

    /// Puts the result as a row into the chat of the clown, once. The model learns it with the next message.
    async fn show(&self, routine: &Routine, run: &Run) -> Result<(), Failure> {
        // The clown can have another chat since the start of the run.
        let (_, clown) = self.owner_of(&routine.id).await?;
        let Some((agent, session)) = chat_of(clown) else {
            return Ok(());
        };
        let data = json!({
            "routine": routine.id,
            "name": routine.about.name,
            "run": run.id,
            "agent": run.agent,
            "session": run.session,
            "state": run.state,
            "important": run.important,
            "text": run.text,
            "started": run.started,
            "ended": run.ended,
        });
        let host = self.host.clone();
        waiting(move || {
            let chat = Conversation { agent: &agent, session: &session };
            if host.store.entries(chat, RESULT)?.iter().all(|entry| entry["data"]["run"] != data["run"]) {
                // The next message for the model still has the result if the user closed the chat.
                host.keep_entry(chat, RESULT, &data)?;
            }
            anyhow::Ok(())
        })
        .await?;
        Ok(())
    }

    /// The user cannot open the run from its routine any more, so the pictures of its steps go. The texts stay.
    async fn forget(&self, run: &Run, routine: &Routine, clown: Option<&Clown>) -> Result<(), Failure> {
        self.close(run, routine, clown).await?;
        let Some(session) = run.session.clone() else {
            return Ok(());
        };
        let (store, clowns, agent) = (self.host.store.clone(), self.clowns.clone(), run.agent.clone());
        let instructions = self.host.instructions();
        waiting(move || {
            clowns.forget_session(&agent, &session)?;
            if let Some(instructions) = instructions {
                instructions.forget_session(&agent, &session)?;
            }
            store.let_pictures_go(Conversation { agent: &agent, session: &session })
        })
        .await?;
        self.host.store.empty_pictures_soon();
        Ok(())
    }

    /// Ends the process of the chat and takes it out of the sidebar. Its history stays.
    async fn close(&self, run: &Run, routine: &Routine, clown: Option<&Clown>) -> Result<(), Failure> {
        let Some(session) = run.session.clone() else {
            return Ok(());
        };
        let (store, agent, name) = (self.host.store.clone(), run.agent.clone(), session.clone());
        if waiting(move || store.is_closed(Conversation { agent: &agent, session: &name })).await? {
            return Ok(());
        }
        let connection = self.host.running(self.host.slot(&run.agent)?).await?;
        if run.ended.is_none() {
            connection.send(json!({
                "jsonrpc": "2.0",
                "method": "session/cancel",
                "params": { "sessionId": session },
            }))?;
        }
        let saved = connection.clone();
        waiting(move || saved.save()).await;
        connection.ask("session/close", json!({ "sessionId": session }), CLOSE_LIMIT).await?;
        self.keepers.forget(&session).await?;
        let owner = clown.cloned().and_then(chat_of).map(|(agent, session)| Owner { agent, session });
        let folder = clown.map(|clown| clown.cwd().to_owned());
        let about = About { title: Some(routine.about.name.clone()), folder, owner };
        let (store, agent, name) = (self.host.store.clone(), run.agent.clone(), session.clone());
        waiting(move || store.close_with_pictures(Conversation { agent: &agent, session: &name }, &about)).await?;
        self.host.announce_helper(&run.agent, &session)?;
        Ok(())
    }

    fn tasks(&self) -> MutexGuard<'_, HashMap<String, AbortHandle>> {
        self.tasks.lock().expect("no code panics while it holds the tasks")
    }
}

impl Chat {
    fn send(&self, id: &str, text: &str) -> Result<()> {
        self.connection.send(prompt(id, &self.session, text))
    }

    async fn last_updates(&self) -> Result<Vec<Value>> {
        let (connection, session) = (self.connection.clone(), self.session.clone());
        Ok(waiting(move || connection.page(&session, None)).await?.updates)
    }

    async fn last_work(&self) -> Result<LastWork> {
        Ok(LastWork::of(&self.last_updates().await?))
    }
}

impl LastWork {
    fn of(updates: &[Value]) -> Self {
        let is = |update: &Value, kind: &str| update["sessionUpdate"] == kind;
        // Before the last message of the user is the conversation that the run got from the clown.
        let after = updates.iter().rev().take_while(|update| !is(update, "user_message"));
        let mut steps = after.filter(|update| is(update, "agent_message") || is(update, "tool_call_update")).peekable();
        let has_ended = steps.peek().is_some_and(|last| is(last, "agent_message") && !text_of(last).is_empty());
        let mut texts = steps.filter(|update| is(update, "agent_message")).map(text_of);
        Self { message: texts.find(|text| !text.is_empty()).unwrap_or_default(), has_ended }
    }
}

/// What the journal told about a run until now.
struct Now {
    agent: String,
    session: String,
    /// The ID of the request with the task.
    task: String,
    is_working: bool,
    /// The last message asks something, and the user did not answer yet.
    asks: bool,
    /// Why the last work of the agent has no result.
    failure: Option<String>,
    /// The requests of the agent that the user has to answer.
    questions: HashSet<String>,
    /// All chats that work now, because helpers of this one can be there.
    working: HashSet<String>,
}

impl Now {
    fn new(chat: &Chat, run: &Run) -> Self {
        Self {
            agent: chat.agent.clone(),
            session: chat.session.clone(),
            task: request(run),
            is_working: !chat.is_taken_over,
            asks: false,
            failure: None,
            questions: HashSet::new(),
            working: HashSet::new(),
        }
    }

    fn read(&mut self, json: &str) {
        // Most lines are parts of the messages of other agents.
        let is_answer = !self.questions.is_empty() && json.contains(r#""direction":"to_agent""#);
        if !is_answer
            && !json.contains(r#""state_update""#)
            && !json.contains(&self.session)
            && !json.contains(&self.task)
        {
            return;
        }
        let Ok(line) = serde_json::from_str::<Value>(json) else {
            return;
        };
        let message = &line["message"];
        let params = &message["params"];
        let is_own = line["agent"] == self.agent.as_str();
        let from_agent = line["direction"] == "from_agent";
        let Some(method) = message["method"].as_str() else {
            if !is_own {
                return;
            }
            if from_agent && message["id"] == self.task.as_str() && message.get("error").is_some() {
                self.is_working = false;
                self.failure = Some(reason(&message["error"]));
            }
            if line["direction"] == "to_agent" {
                self.questions.remove(&message["id"].to_string());
            }
            return;
        };
        if !from_agent {
            return;
        }
        let Some(session) = params["sessionId"].as_str() else {
            return;
        };
        let is_own = is_own && session == self.session;
        match method {
            "session/request_permission" | "elicitation/create" if is_own => {
                self.questions.insert(message["id"].to_string());
            }
            "session/update" if params["update"]["sessionUpdate"] == "state_update" => {
                let update = &params["update"];
                if update["state"] == "idle" {
                    self.working.remove(session);
                } else {
                    self.working.insert(session.to_owned());
                }
                if !is_own {
                    return;
                }
                match update["state"].as_str() {
                    // An agent that opens a session says this too, and then it has no reason.
                    Some("idle") if self.is_working && update["stopReason"].is_null() => {}
                    Some("idle") => {
                        self.is_working = false;
                        self.questions.clear();
                        self.failure = match update["stopReason"].as_str() {
                            Some("error") => Some(reason(&update["error"])),
                            Some("cancelled") => Some("The work was stopped".to_owned()),
                            Some("refusal") => Some("The model refused the task".to_owned()),
                            _ => None,
                        };
                    }
                    Some("running") => {
                        self.is_working = true;
                        self.asks = false;
                        self.failure = None;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

fn prompt(id: &str, session: &str, text: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/prompt",
        "params": { "sessionId": session, "prompt": [text_block(text)], "_meta": { FROM_CORE: true } },
    })
}

fn request(run: &Run) -> String {
    format!("{OWN_REQUEST}routine/{}", run.id)
}

fn reason(error: &Value) -> String {
    error["message"].as_str().unwrap_or("The agent failed").to_owned()
}

fn chat_of(clown: Clown) -> Option<(String, String)> {
    Some((clown.about.agent, clown.about.session?))
}

/// The level can depend on the model.
fn choice<'a>(
    model: &'a Option<String>,
    level: &'a Option<String>,
) -> impl Iterator<Item = (&'static str, &'a String)> {
    model.iter().map(|model| ("model", model)).chain(level.iter().map(|level| ("effort", level)))
}

fn text_of(update: &Value) -> String {
    let blocks = update["content"].as_array().into_iter().flatten();
    let text: String = blocks.filter_map(|block| block["text"].as_str()).collect();
    text.trim().to_owned()
}

/// A form in the last message, except one that the agent does not wait for.
fn asks_user(text: &str) -> bool {
    text.lines().any(|line| line.trim() == "```question")
}

fn name(routine: &Routine) -> String {
    routine.about.name.replace(['"', '<', '>'], "'")
}

/// The begin of each message for the agent of a run.
fn sender(routine: &Routine) -> String {
    format!("<circus from=\"Routine {}\">", name(routine))
}

/// For an agent that lost its work in a restart. The user sees this message in the chat too.
fn again(routine: &Routine) -> String {
    format!(
        "{}Circus restarted, and your work on this routine stopped before its end. Go on with the task where it \
         stopped, and do not repeat what is done already. Your last message is the result, also if all was done.</circus>",
        sender(routine)
    )
}

fn task(routine: &Routine) -> String {
    let (sender, name) = (sender(routine), name(routine));
    let origin = if routine.about.clean { "" } else { " It began as a copy of your chat with the user." };
    format!(
        "{sender}This is your routine {name}. Circus started it by its schedule, and your user did \
         not write now. This chat is only for this run.{origin}\n\n\
         Do the task below. Your last message is the result: Circus puts it into your chat with the user, so make it \
         short and complete. If your user must see it soon, run `circus routines important`. If you cannot do the task, run \
         `circus routines failed \"<reason>\"`. If you need an answer, end with a `question` block, and the run waits.\n\n\
         {}</circus>",
        routine.about.task
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Now {
        Now {
            agent: "fake".to_owned(),
            session: "s1".to_owned(),
            task: "task".to_owned(),
            is_working: true,
            asks: false,
            failure: None,
            questions: HashSet::new(),
            working: HashSet::new(),
        }
    }

    fn read(now: &mut Now, direction: &str, message: Value) {
        now.read(&json!({ "agent": "fake", "direction": direction, "message": message }).to_string());
    }

    fn state(session: &str, state: Value) -> Value {
        let mut update = json!({ "sessionUpdate": "state_update" });
        update.as_object_mut().unwrap().extend(state.as_object().unwrap().clone());
        json!({ "method": "session/update", "params": { "sessionId": session, "update": update } })
    }

    #[test]
    fn a_run_works_until_the_agent_says_why_it_stops() {
        let mut now = now();
        read(&mut now, "from_agent", state("s1", json!({ "state": "idle" })));
        assert!(now.is_working, "the session only opened");
        read(&mut now, "from_agent", state("s2", json!({ "state": "running" })));
        read(&mut now, "from_agent", state("s1", json!({ "state": "idle", "stopReason": "end_turn" })));
        assert!(!now.is_working && now.failure.is_none());
        assert_eq!(now.working, HashSet::from(["s2".to_owned()]));

        read(&mut now, "from_agent", state("s1", json!({ "state": "running" })));
        assert!(now.is_working);
        let error = json!({ "state": "idle", "stopReason": "error", "error": { "message": "No credits" } });
        read(&mut now, "from_agent", state("s1", error));
        assert_eq!(now.failure.as_deref(), Some("No credits"));
    }

    #[test]
    fn a_request_of_the_agent_waits_for_the_answer() {
        let mut now = now();
        let asked = json!({ "id": 7, "method": "session/request_permission", "params": { "sessionId": "s1" } });
        read(&mut now, "from_agent", asked);
        read(&mut now, "to_agent", json!({ "id": 8, "result": {} }));
        assert_eq!(now.questions.len(), 1);
        read(&mut now, "to_agent", json!({ "id": 7, "result": {} }));
        assert!(now.questions.is_empty());
    }

    #[test]
    fn work_without_a_last_message_has_no_end() {
        let update =
            |kind: &str, text: &str| json!({ "sessionUpdate": kind, "content": [{ "type": "text", "text": text }] });
        let task = update("user_message", "Do it");
        let words = update("agent_message", "I look.");
        let call = json!({ "sessionUpdate": "tool_call_update" });
        let has_ended = |updates: &[&Value]| {
            LastWork::of(&updates.iter().map(|update| (*update).clone()).collect::<Vec<_>>()).has_ended
        };
        assert!(has_ended(&[&task, &call, &words]));
        assert!(!has_ended(&[&task, &words, &call]));
        assert!(!has_ended(&[&words, &task]));
        assert!(!has_ended(&[&task, &update("agent_message", "")]));
        assert_eq!(LastWork::of(&[task, words, call]).message, "I look.");
    }

    #[test]
    fn only_a_question_that_stops_the_work_makes_a_run_wait() {
        assert!(asks_user("Which one?\n\n```question\nTea or coffee?\n```"));
        assert!(!asks_user("```question background\nTea or coffee?\n```"));
        assert!(!asks_user("Is this a question?"));
    }
}
