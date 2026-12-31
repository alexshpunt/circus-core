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
    clowns::{CLOWN, Clown, Clowns},
    connection::{Connection, OWN_REQUEST},
    convert::{meta::FROM_CORE, text_block},
    history::{About, Conversation, Owner},
    journal::Reader,
    keeper::{Keepers, Life},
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
const RESTARTED: &str = "Circus restarted before the clown began";
const DELETED: &str = "The routine was deleted before the clown began";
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

    /// Takes over what the former host left: runs that work on, and results that no model got.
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
            routines.open_runs()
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
        let result = match self.open(&run, routine, clown).await {
            Ok(chat) => self.wait_for_end(chat, &run).await.map_err(|error| format!("{error:#}")),
            Err(failure) => Err(failure.message),
        };
        let (routines, id) = (self.routines.clone(), run.id);
        // The user can delete the routine meanwhile.
        let Some((routine, run)) = waiting(move || routines.finish(&id, result)).await? else {
            return Ok(());
        };
        if run.is_told(routine.about.tell) {
            self.tell(&routine, &run).await?;
        }
        // The user finds the others in the sidebar.
        if run.state == State::Done {
            self.close(&run, &routine, Some(clown)).await?;
        }
        let (routines, id) = (self.routines.clone(), routine.id.clone());
        for old in waiting(move || routines.forget_old(&id)).await? {
            self.forget(&old, &routine, Some(clown)).await?;
        }
        Ok(())
    }

    /// Opens the chat of a new run and gives it the task, or finds the chat of a run that works already.
    async fn open(&self, run: &Run, routine: &Routine, clown: &Clown) -> Result<Chat, Failure> {
        let slot = self.host.slot(&run.agent)?;
        let connection = self.host.running(slot).await?;
        let mut params = json!({ "cwd": clown.folder, "mcpServers": [], "_meta": { CLOWN: clown.id } });
        let agent = run.agent.clone();

        if run.state != State::Opening {
            let session = run.session.clone().context("the run has no chat")?;
            let news = self.host.journal.read_after(usize::MAX).without_native();
            params["sessionId"] = session.as_str().into();
            connection.ask("session/resume", params, OPEN_LIMIT).await?;
            return Ok(Chat { connection, agent, session, news });
        }
        // The former host ended here, and nobody knows whether the agent got the task.
        if run.session.is_some() {
            return Err(Failure::refused(RESTARTED));
        }

        // A clown that got another agent has no chat with this one.
        let origin = clown.about.session.as_ref().filter(|_| !routine.about.clean);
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

        let mut known = opened["configOptions"].take();
        if origin.is_none() {
            known = self.host.set_usual_options(&connection, &agent, &session, known).await;
            known = set_options(&connection, &session, known, choice(&clown.about.model, &clown.about.level)).await?;
        }
        set_options(&connection, &session, known, choice(&routine.about.model, &routine.about.level)).await?;
        if let Err(failure) = set_title(&connection, &session, &routine.about.name).await {
            println!("A run has no title: {}", failure.message);
        }

        let news = self.host.journal.read_after(usize::MAX).without_native();
        connection.send(json!({
            "jsonrpc": "2.0",
            "id": request(run),
            "method": "session/prompt",
            "params": {
                "sessionId": session,
                "prompt": [text_block(&task(routine))],
                "_meta": { FROM_CORE: true },
            },
        }))?;
        let (routines, id) = (self.routines.clone(), run.id.clone());
        waiting(move || routines.started(&id)).await?;
        Ok(Chat { connection, agent, session, news })
    }

    /// Returns the last message of the run, or fails with the reason why it has no result.
    async fn wait_for_end(&self, mut chat: Chat, run: &Run) -> Result<String> {
        let mut lives = self.keepers.lives();
        let mut now = Now::new(&chat, run);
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
                    let last = self.last_message(&chat).await?;
                    if !asks_user(&last) {
                        return Ok(last);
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
        let helpers = self.keepers.helpers()?.into_iter();
        let owners: HashMap<_, _> =
            helpers.filter_map(|helper| Some((helper.session.session, helper.owner?.session))).collect();
        let works_for = |helper: &String| {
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
        Ok(working.iter().any(works_for))
    }

    async fn last_message(&self, Chat { connection, session, .. }: &Chat) -> Result<String> {
        let (connection, session) = (connection.clone(), session.clone());
        let page = waiting(move || connection.page(&session, None)).await?;
        // Before the last message of the user is the conversation that the run got from the clown.
        let after = page.updates.iter().rev().take_while(|update| update["sessionUpdate"] != "user_message");
        let mut texts = after.filter(|update| update["sessionUpdate"] == "agent_message").map(text_of);
        Ok(texts.find(|text| !text.is_empty()).unwrap_or_default())
    }

    /// Puts the result as a row into the chat of the clown. The model learns it with the next message.
    async fn tell(&self, routine: &Routine, run: &Run) -> Result<(), Failure> {
        // The clown can have another chat since the start of the run.
        let (_, clown) = self.owner_of(&routine.id).await?;
        let Some((agent, session)) = chat_of(clown) else {
            return Ok(());
        };
        self.routines.tell_model(&agent, &session, routine, run);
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
        // The next message for the model still has the result if the user closed the chat.
        waiting(move || host.keep_entry(Conversation { agent: &agent, session: &session }, RESULT, &data)).await?;
        Ok(())
    }

    /// The user cannot open the run from its routine any more, so the pictures of its steps go. The texts stay.
    async fn forget(&self, run: &Run, routine: &Routine, clown: Option<&Clown>) -> Result<(), Failure> {
        self.close(run, routine, clown).await?;
        let Some(session) = run.session.clone() else {
            return Ok(());
        };
        let (store, agent) = (self.host.store.clone(), run.agent.clone());
        waiting(move || store.let_pictures_go(Conversation { agent: &agent, session: &session })).await?;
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
        let folder = clown.map(|clown| clown.folder.clone());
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
            is_working: run.state == State::Opening,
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

fn task(routine: &Routine) -> String {
    let name = routine.about.name.replace(['"', '<', '>'], "'");
    let origin = if routine.about.clean { "" } else { " It began as a copy of your chat with the user." };
    format!(
        "<hc from=\"Routine {name}\">This is your routine {name}. Circus started it by its schedule, and your user did \
         not write now. This chat is only for this run.{origin}\n\n\
         Do the task below. Your last message is the result: Circus puts it into your chat with the user, so make it \
         short and complete. If your user must see it soon, run `hc routines important`. If you cannot do the task, run \
         `hc routines failed \"<reason>\"`. If you need an answer, end with a `question` block, and the run waits.\n\n\
         {}</hc>",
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
    fn only_a_question_that_stops_the_work_makes_a_run_wait() {
        assert!(asks_user("Which one?\n\n```question\nTea or coffee?\n```"));
        assert!(!asks_user("```question background\nTea or coffee?\n```"));
        assert!(!asks_user("Is this a question?"));
    }
}
