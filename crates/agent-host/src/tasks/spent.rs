//! How much time, tokens and money each task took. A period goes from the moment when a chat takes a task to the moment
//! when it ends the task or lets it go. What the chat and its helpers use counts for the period of that time.
//!
//! An agent without news about each call of its model tells the tokens only at the end of its turn, and the last answer
//! about a task comes after its end. So a period gets everything of a turn in which it was still open.

use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard},
};

use anyhow::Result;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{Reader, TASKS, Tasks, now};
use crate::{
    convert::meta::{COST, SUBSCRIPTION},
    list::Chat,
    work::Change,
};

pub(super) const TABLES: &str = "
    CREATE TABLE task_periods (
        id TEXT PRIMARY KEY,
        task TEXT NOT NULL,
        agent TEXT NOT NULL,
        session TEXT NOT NULL,
        started TEXT NOT NULL,
        ended TEXT,
        worked INTEGER NOT NULL DEFAULT 0,
        works_since TEXT
    ) STRICT;
    CREATE INDEX task_periods_of_task ON task_periods (task);
    CREATE INDEX task_periods_of_chat ON task_periods (agent, session, started);
    CREATE TABLE task_usage (
        period TEXT NOT NULL,
        agent TEXT NOT NULL,
        model TEXT NOT NULL,
        is_helper INTEGER NOT NULL,
        input INTEGER,
        cached INTEGER,
        output INTEGER,
        cost REAL,
        on_subscription INTEGER,
        PRIMARY KEY (period, agent, model, is_helper)
    ) STRICT;
";
/// Helpers can have helpers. A wrong file must not make an endless way up.
const MOST_OWNERS: usize = 8;
const DOLLAR: &str = "USD";

#[derive(Clone, Debug, Serialize)]
pub struct Spent {
    pub started: String,
    /// Nothing while a chat works on the task.
    pub ended: Option<String>,
    /// The milliseconds of all periods, also those in which the chat waited.
    pub clock_ms: i64,
    /// The milliseconds in which the agent of the task worked, without its helpers.
    pub worked_ms: i64,
    pub usage: Vec<Usage>,
}

/// What one model of one agent used. A number that the agent did not tell is missing.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    pub agent: String,
    #[serde(default)]
    pub model: String,
    /// The helpers of the agent used it.
    #[serde(default)]
    pub is_helper: bool,
    /// With the tokens from the cache.
    pub input: Option<u64>,
    pub cached: Option<u64>,
    pub output: Option<u64>,
    /// In dollars, at the prices of the API.
    pub cost: Option<f64>,
    /// Nothing if nobody knows who pays.
    pub on_subscription: Option<bool>,
}

/// The periods of a task in an earlier time.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EarlierPeriod {
    agent: String,
    session: String,
    started: Timestamp,
    ended: Timestamp,
    worked_ms: i64,
    usage: Vec<Usage>,
}

#[derive(Debug, Serialize)]
pub struct Statistics {
    pub tasks: Vec<SpentOn>,
}

#[derive(Debug, Serialize)]
pub struct SpentOn {
    pub number: String,
    #[serde(flatten)]
    pub spent: Spent,
}

/// What the sessions do now, by their ID.
#[derive(Default)]
pub(super) struct Turns(Mutex<HashMap<String, Turn>>);

#[derive(Default)]
struct Turn {
    /// The start of the turn that runs, or of the last one.
    began: Option<Timestamp>,
    runs: bool,
    /// The agent tells the price of each call, so the sum of the session says nothing new.
    has_prices: bool,
    /// The last sum of the whole session.
    sum: Option<f64>,
    on_subscription: Option<bool>,
}

#[derive(Debug, PartialEq)]
enum News {
    Works,
    Rests,
    Used(Usage),
}

impl Turns {
    fn turns(&self) -> MutexGuard<'_, HashMap<String, Turn>> {
        self.0.lock().expect("no code panics while it holds the turns")
    }

    fn began(&self, session: &str) -> Option<Timestamp> {
        self.turns().get(session)?.began
    }

    fn runs(&self, session: &str) -> bool {
        self.turns().get(session).is_some_and(|turn| turn.runs)
    }

    fn stop(&self, session: &str) {
        if let Some(turn) = self.turns().get_mut(session) {
            turn.runs = false;
        }
    }

    fn hear(&self, message: &Value) -> Option<(String, News)> {
        if message["method"].is_null() {
            // Only the answer about a new session names it. The sum of an older one begins with what it used before.
            let session = message["result"]["sessionId"].as_str()?;
            self.turns().entry(session.to_owned()).or_default().sum.get_or_insert(0.0);
            return None;
        }
        let update = &message["params"]["update"];
        let kind = update["sessionUpdate"].as_str()?;
        if !matches!(kind, "state_update" | "token_usage" | "usage_update") {
            return None;
        }
        let session = message["params"]["sessionId"].as_str()?;
        let mut turns = self.turns();
        let news = turns.entry(session.to_owned()).or_default().hear(kind, update)?;
        Some((session.to_owned(), news))
    }
}

impl Turn {
    fn hear(&mut self, kind: &str, update: &Value) -> Option<News> {
        match kind {
            "state_update" => {
                let runs = update["state"] != "idle";
                if runs == self.runs {
                    return None;
                }
                self.runs = runs;
                if runs {
                    self.began = Some(Timestamp::now());
                }
                Some(if runs { News::Works } else { News::Rests })
            }
            "token_usage" => {
                let cost = dollars(&update["_meta"][COST]);
                self.has_prices |= cost.is_some();
                let count = |name: &str| update["usage"][name].as_u64();
                Some(News::Used(Usage {
                    model: update["model"].as_str().unwrap_or_default().to_owned(),
                    input: count("inputTokens"),
                    cached: count("cachedReadTokens"),
                    output: count("outputTokens"),
                    cost,
                    on_subscription: self.on_subscription,
                    ..Usage::default()
                }))
            }
            _ => {
                self.on_subscription = update["_meta"][SUBSCRIPTION].as_bool();
                let sum = dollars(&update["cost"])?;
                let before = self.sum.replace(sum)?;
                // A new process of an agent can count from zero again.
                let cost = if sum < before { sum } else { sum - before };
                (!self.has_prices && cost > 0.0).then(|| {
                    News::Used(Usage { cost: Some(cost), on_subscription: self.on_subscription, ..Usage::default() })
                })
            }
        }
    }
}

fn dollars(cost: &Value) -> Option<f64> {
    cost["amount"].as_f64().filter(|_| cost["currency"] == DOLLAR)
}

impl Tasks {
    /// Hears a new message of the agent. `model` is the one that the session has now.
    pub fn hear(&self, agent: &str, model: impl FnOnce(&str) -> Option<String>, message: &Value) -> Result<()> {
        let Some((session, news)) = self.turns.hear(message) else { return Ok(()) };
        let chat = Chat { agent: agent.to_owned(), session };
        match news {
            News::Works => self.follow_work(&chat, true),
            News::Rests => self.follow_work(&chat, false),
            News::Used(mut usage) => {
                if usage.model.is_empty() {
                    usage.model = model(&chat.session).unwrap_or_default();
                }
                usage.agent.clone_from(&chat.agent);
                self.count(chat, usage)
            }
        }
    }

    /// The process of the session is gone.
    pub fn session_ended(&self, agent: &str, session: &str) -> Result<()> {
        self.turns.stop(session);
        self.follow_work(&Chat { agent: agent.to_owned(), session: session.to_owned() }, false)
    }

    fn follow_work(&self, chat: &Chat, works: bool) -> Result<()> {
        if self.work.read(|database| open_period(database, chat))?.is_none() {
            return Ok(());
        }
        self.work.change(&TASKS, |change| {
            let Some(period) = open_period(change, chat)? else { return Ok(()) };
            advance(change, &period, works)?;
            if !works {
                change.tell_again([period.task]);
            }
            Ok(())
        })
    }

    fn count(&self, chat: Chat, mut usage: Usage) -> Result<()> {
        let since = self.turns.began(&chat.session).unwrap_or_else(Timestamp::now);
        let mut next = Some(chat);
        for _ in 0..MOST_OWNERS {
            let Some(chat) = next else { return Ok(()) };
            if let Some(period) = self.work.read(|database| period_since(database, &chat, since))? {
                return self.work.change(&TASKS, |change| {
                    add_usage(change, &period, &usage)?;
                    if let Some(period) = open_period(change, &chat)?.filter(|_| !usage.is_helper) {
                        advance(change, &period, self.turns.runs(&chat.session))?;
                    }
                    Ok(())
                });
            }
            usage.is_helper = true;
            let owner = self.keepers.as_ref().and_then(|keepers| keepers.owner_of(&chat.session));
            next = owner.map(|owner| Chat { agent: owner.agent, session: owner.session });
        }
        Ok(())
    }

    /// A former host did not see the end of the work that it followed.
    pub(super) fn forget_work(&self) -> Result<()> {
        self.work.change(&TASKS, |change| {
            change.execute("UPDATE task_periods SET works_since = NULL WHERE works_since IS NOT NULL", [])?;
            Ok(())
        })
    }

    pub(super) fn begin_period(&self, change: &Change, task: &str, chat: &Chat) -> Result<()> {
        let now = now();
        let works_since = self.turns.runs(&chat.session).then_some(&now);
        let add = "INSERT INTO task_periods (id, task, agent, session, started, works_since) VALUES (?, ?, ?, ?, ?, ?)";
        let id = Uuid::now_v7().to_string();
        change.execute(add, params![id, task, chat.agent, chat.session, now, works_since])?;
        Ok(())
    }

    /// All tasks with a period that the window sees.
    pub fn statistics(&self) -> Result<Statistics> {
        let reader = self.user()?;
        self.work.read(|database| {
            let mut find = database.prepare_cached(
                "SELECT id, number, project FROM tasks WHERE id IN (SELECT task FROM task_periods) ORDER BY id",
            )?;
            let found = find.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            let found = found.collect::<rusqlite::Result<Vec<(String, String, String)>>>()?;
            let mut tasks = Vec::new();
            for (id, number, _) in found.into_iter().filter(|(_, _, project)| reader.can_see(project)) {
                tasks.extend(spent_on(database, &[id])?.map(|spent| SpentOn { number, spent }));
            }
            Ok(Statistics { tasks })
        })
    }
}

struct Period {
    id: String,
    task: String,
    works_since: Option<String>,
}

impl Period {
    fn read(row: &Row) -> rusqlite::Result<Self> {
        Ok(Self { id: row.get(0)?, task: row.get(1)?, works_since: row.get(2)? })
    }
}

fn open_period(database: &Connection, chat: &Chat) -> Result<Option<Period>> {
    let find = "SELECT id, task, works_since FROM task_periods WHERE agent = ? AND session = ? AND ended IS NULL";
    Ok(database.query_row(find, [&chat.agent, &chat.session], Period::read).optional()?)
}

/// The ID of the last period of the chat that was open at this time or later.
fn period_since(database: &Connection, chat: &Chat, since: Timestamp) -> Result<Option<String>> {
    let find = "SELECT id FROM task_periods WHERE agent = ? AND session = ? AND (ended IS NULL OR ended >= ?)
        ORDER BY started DESC, id DESC LIMIT 1";
    let since = format!("{since:.3}");
    Ok(database.query_row(find, [&chat.agent, &chat.session, &since], |row| row.get(0)).optional()?)
}

/// Adds the work since the last look.
fn advance(change: &Change, period: &Period, works: bool) -> Result<()> {
    let now = Timestamp::now();
    let worked = period.works_since.as_deref().map(|since| between(since, now)).transpose()?.unwrap_or_default();
    let keep = "UPDATE task_periods SET worked = worked + ?, works_since = ? WHERE id = ?";
    change.execute(keep, params![worked, works.then(|| format!("{now:.3}")), period.id])?;
    Ok(())
}

/// The chat of the task goes on with something else.
pub(super) fn end_period(change: &Change, task: &str) -> Result<()> {
    let find = "SELECT id, task, works_since FROM task_periods WHERE task = ? AND ended IS NULL";
    let Some(period) = change.query_row(find, [task], Period::read).optional()? else { return Ok(()) };
    advance(change, &period, false)?;
    change.execute("UPDATE task_periods SET ended = ? WHERE id = ?", [&now(), &period.id])?;
    Ok(())
}

/// The same chat goes on in another session.
pub(super) fn move_period(change: &Change, from: &Chat, to: &Chat) -> Result<()> {
    let keep = "UPDATE task_periods SET agent = ?, session = ?, works_since = NULL WHERE agent = ? AND session = ? AND ended IS NULL";
    change.execute(keep, [&to.agent, &to.session, &from.agent, &from.session])?;
    Ok(())
}

fn add_usage(change: &Connection, period: &str, usage: &Usage) -> Result<()> {
    // Of two numbers, a missing one does not hide the other.
    let add = "INSERT INTO task_usage (period, agent, model, is_helper, input, cached, output, cost, on_subscription)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
        ON CONFLICT (period, agent, model, is_helper) DO UPDATE SET
            input = coalesce(input + excluded.input, input, excluded.input),
            cached = coalesce(cached + excluded.cached, cached, excluded.cached),
            output = coalesce(output + excluded.output, output, excluded.output),
            cost = coalesce(cost + excluded.cost, cost, excluded.cost),
            on_subscription = coalesce(excluded.on_subscription, on_subscription)";
    let Usage { agent, model, is_helper, input, cached, output, cost, on_subscription } = usage;
    let [input, cached, output] = [input, cached, output].map(|count| count.map(u64::cast_signed));
    change.execute(add, params![period, agent, model, is_helper, input, cached, output, cost, on_subscription])?;
    Ok(())
}

/// Returns whether the task has the periods now. One that has some already keeps them.
pub(super) fn restore_periods(change: &mut Change, task: &str, periods: &[EarlierPeriod]) -> Result<bool> {
    let has_some = "SELECT EXISTS (SELECT 1 FROM task_periods WHERE task = ?)";
    if periods.is_empty() || change.query_row(has_some, [task], |row| row.get(0))? {
        return Ok(false);
    }
    for EarlierPeriod { agent, session, started, ended, worked_ms, usage } in periods {
        let id = Uuid::now_v7().to_string();
        let add =
            "INSERT INTO task_periods (id, task, agent, session, started, ended, worked) VALUES (?, ?, ?, ?, ?, ?, ?)";
        let (started, ended) = (format!("{started:.3}"), format!("{ended:.3}"));
        change.execute(add, params![id, task, agent, session, started, ended, worked_ms])?;
        for usage in usage {
            add_usage(change, &id, usage)?;
        }
    }
    change.tell_again([task.to_owned()]);
    Ok(true)
}

/// What the task and all its parts took, as far as the reader sees them.
pub(super) fn spent_with_parts(database: &Connection, reader: &Reader, id: &str) -> Result<Option<Spent>> {
    let mut find = database.prepare_cached(
        "WITH RECURSIVE parts (id) AS (
            SELECT ?1 UNION SELECT tasks.id FROM tasks JOIN parts ON tasks.parent = parts.id
        ) SELECT tasks.id, project FROM tasks JOIN parts ON parts.id = tasks.id",
    )?;
    let parts = find.query_map([id], |row| Ok((row.get(0)?, row.get(1)?)))?;
    let parts = parts.collect::<rusqlite::Result<Vec<(String, String)>>>()?.into_iter();
    let seen: Vec<_> =
        parts.filter(|(part, project)| part == id || reader.can_see(project)).map(|(id, _)| id).collect();
    spent_on(database, &seen)
}

/// The sum of the tasks. Nothing if nobody took one of them.
fn spent_on(database: &Connection, tasks: &[String]) -> Result<Option<Spent>> {
    let now = Timestamp::now();
    let (mut sum, mut works): (Option<Spent>, bool) = (None, false);
    let mut find = database.prepare_cached(
        "SELECT id, started, ended, worked, works_since FROM task_periods WHERE task = ? ORDER BY started",
    )?;
    for task in tasks {
        let mut periods = find.query([task])?;
        while let Some(row) = periods.next()? {
            let (id, started, ended): (String, String, Option<String>) = (row.get(0)?, row.get(1)?, row.get(2)?);
            let (mut worked, works_since): (i64, Option<String>) = (row.get(3)?, row.get(4)?);
            let end = ended.as_deref().map(str::parse).transpose()?.unwrap_or(now);
            if let Some(since) = works_since {
                worked += between(&since, now)?;
            }
            works |= ended.is_none();
            let spent = sum.get_or_insert_with(|| Spent {
                started: started.clone(),
                ended: None,
                clock_ms: 0,
                worked_ms: 0,
                usage: Vec::new(),
            });
            spent.clock_ms += between(&started, end)?;
            spent.worked_ms += worked;
            spent.started = spent.started.clone().min(started);
            spent.ended = spent.ended.take().max(ended);
            for usage in usage_of(database, &id)? {
                match spent.usage.iter_mut().find(|known| known.is_of_same(&usage)) {
                    Some(known) => known.add(&usage),
                    None => spent.usage.push(usage),
                }
            }
        }
    }
    Ok(sum.map(|spent| Spent { ended: spent.ended.filter(|_| !works), ..spent }))
}

impl Usage {
    fn is_of_same(&self, other: &Self) -> bool {
        (&self.agent, &self.model, self.is_helper) == (&other.agent, &other.model, other.is_helper)
    }

    fn add(&mut self, other: &Self) {
        fn plus<T: std::ops::Add<Output = T> + Copy>(one: Option<T>, other: Option<T>) -> Option<T> {
            one.zip(other).map(|(one, other)| one + other).or(one).or(other)
        }
        self.input = plus(self.input, other.input);
        self.cached = plus(self.cached, other.cached);
        self.output = plus(self.output, other.output);
        self.cost = plus(self.cost, other.cost);
        self.on_subscription = other.on_subscription.or(self.on_subscription);
    }
}

fn usage_of(database: &Connection, period: &str) -> Result<Vec<Usage>> {
    let mut find = database.prepare_cached(
        "SELECT agent, model, is_helper, input, cached, output, cost, on_subscription FROM task_usage
            WHERE period = ? ORDER BY is_helper, agent, model",
    )?;
    let found = find.query_map([period], |row| {
        let count = |at| Ok::<_, rusqlite::Error>(row.get::<_, Option<i64>>(at)?.map(i64::unsigned_abs));
        Ok(Usage {
            agent: row.get(0)?,
            model: row.get(1)?,
            is_helper: row.get(2)?,
            input: count(3)?,
            cached: count(4)?,
            output: count(5)?,
            cost: row.get(6)?,
            on_subscription: row.get(7)?,
        })
    })?;
    Ok(found.collect::<rusqlite::Result<_>>()?)
}

/// The milliseconds. A clock that went back gives none.
fn between(from: &str, to: Timestamp) -> Result<i64> {
    Ok((to.as_millisecond() - from.parse::<Timestamp>()?.as_millisecond()).max(0))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn told(update: Value) -> Value {
        json!({ "method": "session/update", "params": { "sessionId": "s", "update": update } })
    }

    fn sum(amount: f64) -> Value {
        told(json!({ "sessionUpdate": "usage_update", "cost": { "amount": amount, "currency": "USD" } }))
    }

    fn cost(news: Option<(String, News)>) -> Option<f64> {
        match news?.1 {
            News::Used(usage) => usage.cost,
            _ => None,
        }
    }

    #[test]
    fn a_sum_of_the_session_counts_only_what_is_new() {
        let turns = Turns::default();
        assert_eq!(cost(turns.hear(&sum(5.0))), None, "nobody knows how much of it is from now");
        assert_eq!(cost(turns.hear(&sum(5.5))), Some(0.5));
        assert_eq!(cost(turns.hear(&sum(5.5))), None);
        assert_eq!(cost(turns.hear(&sum(0.25))), Some(0.25), "a new process counts from zero");
    }

    #[test]
    fn the_whole_sum_of_a_new_session_is_new() {
        let turns = Turns::default();
        turns.hear(&json!({ "id": 1, "result": { "sessionId": "s" } }));
        assert_eq!(cost(turns.hear(&sum(2.0))), Some(2.0));
    }

    #[test]
    fn prices_of_calls_do_not_count_twice() {
        let turns = Turns::default();
        turns.hear(&sum(1.0));
        let call = json!({ "sessionUpdate": "token_usage", "usage": {}, "_meta": { COST: { "amount": 0.5, "currency": "USD" } } });
        assert_eq!(cost(turns.hear(&told(call))), Some(0.5));
        assert_eq!(cost(turns.hear(&sum(1.5))), None);
    }
}
