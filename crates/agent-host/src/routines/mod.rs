//! The routines of the clowns: work that a clown does at set times. Here is what Circus knows of them and of their runs.
//! The server starts the runs, see `server/routines`.

pub mod schedule;
mod told;

use std::{
    fmt::{self, Debug, Formatter},
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use jiff::{Timestamp, ZonedDateTime};
use rusqlite::{
    Connection, OptionalExtension, Row, ToSql, params,
    types::{Assign, FromSql, FromSqlError, FromSqlResult, ValueRef},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};

use crate::work::{Change, New, Topic, Work};
use schedule::When;
use told::Results;

pub const ROUTINES: Topic = Topic {
    name: "routines",
    steps: &[
        "CREATE TABLE routines (
        id TEXT PRIMARY KEY,
        version INTEGER NOT NULL,
        clown TEXT NOT NULL,
        about TEXT NOT NULL,
        next INTEGER,
        paused TEXT,
        failures INTEGER NOT NULL DEFAULT 0,
        edit TEXT
    ) STRICT;
    CREATE TABLE runs (
        id TEXT PRIMARY KEY,
        version INTEGER NOT NULL,
        routine TEXT NOT NULL,
        agent TEXT NOT NULL,
        session TEXT,
        started INTEGER NOT NULL,
        ended INTEGER,
        state TEXT NOT NULL,
        important INTEGER NOT NULL DEFAULT 0,
        text TEXT,
        untold INTEGER NOT NULL DEFAULT 0
    ) STRICT;
    CREATE INDEX runs_of_routine ON runs (routine, id);",
        // The run is over, but its row and the end of its chat can be missing.
        "ALTER TABLE runs ADD COLUMN unsettled INTEGER NOT NULL DEFAULT 0",
    ],
};
/// After so many failures in a row, a routine pauses.
const MAX_FAILURES: u32 = 3;
/// An older run is closed: the lists do not have it any more.
pub const KEPT_RUNS: usize = 20;

pub struct Routines {
    work: Arc<Work>,
    now: Clock,
    results: Results,
}

/// Tells the time of this computer. A test brings its own one.
pub type Clock = Arc<dyn Fn() -> ZonedDateTime + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Routine {
    pub id: String,
    pub version: i64,
    pub clown: String,
    #[serde(flatten)]
    pub about: About,
    /// The next start. Nothing while the routine is paused.
    pub next: Option<Timestamp>,
    /// Why the routine does not start by itself.
    pub paused: Option<Pause>,
    /// How many of the last runs failed one after another.
    pub failures: u32,
    /// The last thing that the clown did with it by itself, until the user takes it back.
    pub edit: Option<Edit>,
}

/// What a routine is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct About {
    pub name: String,
    pub task: String,
    pub when: When,
    /// Which results go into the chat of the clown.
    #[serde(default)]
    pub tell: Tell,
    /// The run does not know the chat of the clown.
    #[serde(default)]
    pub clean: bool,
    /// Without one, the same as the clown.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub level: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tell {
    #[default]
    All,
    /// Important results and failures.
    Important,
    Failures,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pause {
    User,
    Clown,
    Failures,
    /// Its only time was there.
    Over,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edit {
    pub at: Timestamp,
    /// In the words of the clown.
    pub reason: Option<String>,
    /// Nothing if the clown made the routine then.
    pub before: Option<About>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By<'a> {
    User,
    Clown { reason: Option<&'a str> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Run {
    pub id: String,
    #[serde(skip)]
    version: i64,
    pub routine: String,
    pub agent: String,
    /// Nothing until its chat opened.
    pub session: Option<String>,
    pub started: Timestamp,
    pub ended: Option<Timestamp>,
    pub state: State,
    pub important: bool,
    /// The last message, or why it failed.
    pub text: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// The agent did not get the task yet.
    Opening,
    Running,
    /// The user has to answer.
    Waiting,
    Done,
    Failed,
}

/// A routine with its last runs, the newest first.
#[derive(Debug, Serialize)]
pub struct Listed {
    #[serde(flatten)]
    pub routine: Routine,
    pub runs: Vec<Run>,
}

/// A deleted routine with all its runs. A run without a session opens its chat only after this.
#[derive(Debug)]
pub struct Removed {
    pub routine: Routine,
    pub runs: Vec<Run>,
}

#[derive(Debug)]
pub enum Undone {
    Changed(Routine),
    Removed(Removed),
}

impl Routines {
    pub fn new(work: Arc<Work>, now: Clock) -> Self {
        Self { work, now, results: Results::default() }
    }

    pub fn now(&self) -> ZonedDateTime {
        (self.now)()
    }

    /// The oldest first, of all clowns or of one.
    pub fn list(&self, clown: Option<&str>) -> Result<Vec<Listed>> {
        self.work.read(|database| {
            let mut find = database.prepare("SELECT * FROM routines WHERE ?1 IS NULL OR clown = ?1 ORDER BY id")?;
            let routines = find.query_map([clown], Routine::read)?.collect::<rusqlite::Result<Vec<_>>>()?;
            let mut find = database.prepare("SELECT * FROM runs WHERE routine = ? ORDER BY id DESC LIMIT ?")?;
            let with_runs = routines.into_iter().map(|routine| {
                let runs = find.query_map(params![routine.id, KEPT_RUNS as i64], Run::read)?;
                Ok(Listed { runs: runs.collect::<rusqlite::Result<_>>()?, routine })
            });
            with_runs.collect()
        })
    }

    pub fn find(&self, id: &str) -> Result<Routine> {
        self.work.read(|database| routine(database, id))
    }

    pub fn add(&self, clown: &str, about: About, by: By) -> Result<Routine> {
        let now = self.now();
        let about = about.checked()?;
        about.when.check(&now)?;
        self.work.change(&ROUTINES, |change| {
            check_name(change, clown, &about.name, None)?;
            let New { id, version } = change.add();
            let next = about.when.next(&now, None)?;
            let edit = by.edit(&now, None);
            let clown = clown.to_owned();
            let routine = Routine { id, version, clown, about, next, paused: None, failures: 0, edit };
            change.execute(
                "INSERT INTO routines (id, version, clown, about) VALUES (?, 0, ?, '')",
                params![routine.id, routine.clown],
            )?;
            routine.save(change)?;
            Ok(routine)
        })
    }

    /// `changes`: fields of [`About`] with their new values.
    pub fn change(&self, id: &str, from: i64, changes: Map<String, Value>, by: By) -> Result<Routine> {
        let now = self.now();
        self.update(id, from, |change, routine| {
            let mut about = serde_json::to_value(&routine.about)?;
            about.as_object_mut().expect("it is a struct").extend(changes);
            let about = serde_json::from_value::<About>(about)?.checked()?;
            check_name(change, &routine.clown, &about.name, Some(id))?;
            if about.when != routine.about.when {
                about.when.check(&now)?;
            }
            let before = std::mem::replace(&mut routine.about, about);
            routine.plan_again(&now, &before)?;
            // The user can take back only what the clown did last.
            routine.edit = by.edit(&now, Some(before));
            Ok(())
        })
    }

    /// Pauses the routine, or lets it start by itself again.
    pub fn switch(&self, id: &str, from: i64, is_on: bool, by: By) -> Result<Routine> {
        let now = self.now();
        self.update(id, from, |_, routine| {
            if is_on {
                routine.about.when.check(&now)?;
                routine.next = routine.about.when.next(&now, None)?;
                routine.paused = None;
                routine.failures = 0;
            } else {
                routine.next = None;
                routine.paused = Some(if by == By::User { Pause::User } else { Pause::Clown });
            }
            Ok(())
        })
    }

    /// Takes back what the clown did last. A routine that the clown made then goes away.
    pub fn undo(&self, id: &str, from: i64) -> Result<Undone> {
        let edit = self.find(id)?.edit.context("The clown changed nothing here")?;
        let Some(before) = edit.before else {
            return self.remove(id, from).map(Undone::Removed);
        };
        let now = self.now();
        let undone = self.update(id, from, |change, routine| {
            // Another routine can have the old name now.
            check_name(change, &routine.clown, &before.name, Some(id))?;
            let after = std::mem::replace(&mut routine.about, before);
            routine.plan_again(&now, &after)?;
            routine.edit = None;
            Ok(())
        });
        undone.map(Undone::Changed)
    }

    pub fn remove(&self, id: &str, from: i64) -> Result<Removed> {
        self.work.change(&ROUTINES, |change| {
            change.replace("routines", id, from)?;
            let removed = Removed { routine: routine(change, id)?, runs: runs(change, id)? };
            change.execute("DELETE FROM routines WHERE id = ?", [id])?;
            change.execute("DELETE FROM runs WHERE routine = ?", [id])?;
            Ok(removed)
        })
    }

    /// The clown is gone.
    pub fn remove_all(&self, clown: &str) -> Result<Vec<Removed>> {
        let listed = self.list(Some(clown))?.into_iter();
        listed.map(|Listed { routine, .. }| self.remove(&routine.id, routine.version)).collect()
    }

    /// The routines whose time is there.
    pub fn due(&self) -> Result<Vec<Routine>> {
        let now = self.now().timestamp().as_millisecond();
        self.work.read(|database| {
            let mut find = database.prepare("SELECT * FROM routines WHERE next <= ? ORDER BY next")?;
            Ok(find.query_map([now], Routine::read)?.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Plans the next start, and this one never comes.
    pub fn skip(&self, id: &str) -> Result<()> {
        let now = self.now();
        self.work.change(&ROUTINES, |change| {
            let mut routine = routine(change, id)?;
            routine.go_on(change, &now)
        })
    }

    /// Begins a run and plans the next one. Nothing while the last run is not over: a routine never runs twice at the
    /// same time, and the time counts as used. `agent` is the one of the clown.
    pub fn begin(&self, id: &str, agent: &str) -> Result<Option<Run>> {
        let now = self.now();
        self.work.change(&ROUTINES, |change| {
            let mut routine = routine(change, id)?;
            routine.go_on(change, &now)?;
            let find = "SELECT EXISTS (SELECT 1 FROM runs WHERE routine = ? AND ended IS NULL)";
            if change.query_row(find, [id], |row| row.get(0))? {
                return Ok(None);
            }
            let New { id, version } = change.add();
            let run = Run {
                id,
                version,
                routine: routine.id,
                agent: agent.to_owned(),
                session: None,
                started: now.timestamp(),
                ended: None,
                state: State::Opening,
                important: false,
                text: None,
            };
            change.execute(
                "INSERT INTO runs (id, version, routine, agent, started, state) VALUES (?, 0, ?, ?, 0, '')",
                [&run.id, &run.routine, &run.agent],
            )?;
            run.save(change)?;
            Ok(Some(run))
        })
    }

    /// The runs that are not over, such as after a restart of the host.
    pub fn open_runs(&self) -> Result<Vec<Run>> {
        self.work.read(|database| {
            let mut find = database.prepare("SELECT * FROM runs WHERE ended IS NULL ORDER BY id")?;
            Ok(find.query_map([], Run::read)?.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// The run of this chat, if the chat is one.
    pub fn run_of(&self, agent: &str, session: &str) -> Result<Option<Run>> {
        self.work.read(|database| {
            let find = "SELECT * FROM runs WHERE agent = ? AND session = ?";
            Ok(database.query_row(find, [agent, session], Run::read).optional()?)
        })
    }

    /// Returns nothing if the user deleted the routine meanwhile.
    pub fn opened(&self, run: &str, session: &str) -> Result<Option<Run>> {
        self.update_run(run, |run| run.session = Some(session.to_owned()))
    }

    /// The agent has the task.
    pub fn started(&self, run: &str) -> Result<()> {
        self.update_run(run, |run| run.state = State::Running).map(drop)
    }

    /// The clown says itself that the run failed. The run goes on until its end.
    pub fn mark_failed(&self, run: &str, reason: &str) -> Result<()> {
        self.update_run(run, |run| run.text = Some(reason.to_owned())).map(drop)
    }

    pub fn mark_important(&self, run: &str) -> Result<()> {
        self.update_run(run, |run| run.important = true).map(drop)
    }

    /// Whether the run waits for the user.
    pub fn set_waiting(&self, run: &str, is_waiting: bool) -> Result<()> {
        let state = if is_waiting { State::Waiting } else { State::Running };
        self.update_run(run, |run| run.state = state).map(drop)
    }

    /// The run is over. Its result is the last message, or why it failed. Returns nothing if the user deleted the
    /// routine meanwhile.
    pub fn finish(&self, run: &str, result: Result<String, String>) -> Result<Option<(Routine, Run)>> {
        let ended = self.now().timestamp();
        self.work.change(&ROUTINES, |change| {
            let Some(mut run) = open_run(change, run)? else {
                return Ok(None);
            };
            let result = run.text.take().map_or(result, Err);
            let has_failed = result.is_err();
            run.version = change.replace("runs", &run.id, run.version)?;
            run.ended = Some(ended);
            run.state = if has_failed { State::Failed } else { State::Done };
            run.text = Some(result.unwrap_or_else(|reason| reason));
            run.save(change)?;
            change.execute("UPDATE runs SET unsettled = 1 WHERE id = ?", [&run.id])?;

            let mut routine = routine(change, &run.routine)?;
            if run.is_told(routine.about.tell) {
                change.execute("UPDATE runs SET untold = 1 WHERE id = ?", [&run.id])?;
            }
            if has_failed || routine.failures > 0 {
                routine.version = change.replace("routines", &routine.id, routine.version)?;
                routine.count(has_failed);
                routine.save(change)?;
            }
            Ok(Some((routine, run)))
        })
    }

    /// The runs that are over, but the host ended before it showed their results and closed their chats.
    pub fn unsettled(&self) -> Result<Vec<Run>> {
        self.work.read(|database| {
            let mut find = database.prepare("SELECT * FROM runs WHERE unsettled ORDER BY ended")?;
            Ok(find.query_map([], Run::read)?.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// The chat of the clown has the result, and the chat of the run closed if nobody needs it.
    pub fn settled(&self, run: &str) -> Result<()> {
        self.work.change(&ROUTINES, |change| {
            change.execute("UPDATE runs SET unsettled = 0 WHERE id = ?", [run])?;
            Ok(())
        })
    }

    /// The runs whose results the models of their clowns do not have yet, the oldest first.
    pub fn untold(&self) -> Result<Vec<Run>> {
        self.work.read(|database| {
            let mut find = database.prepare("SELECT * FROM runs WHERE untold ORDER BY ended")?;
            Ok(find.query_map([], Run::read)?.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// All runs of a routine, also the ones that the lists leave out.
    pub fn runs(&self, routine: &str) -> Result<Vec<Run>> {
        self.work.read(|database| runs(database, routine))
    }

    /// Forgets the runs that no list has any more, and returns them. The models do not get their results any more.
    pub fn forget_old(&self, routine: &str) -> Result<Vec<Run>> {
        let runs = self.runs(routine)?;
        let old: Vec<_> = runs.into_iter().skip(KEPT_RUNS).filter(|run| run.ended.is_some()).collect();
        if !old.is_empty() {
            self.work.change(&ROUTINES, |change| {
                for run in &old {
                    change.execute("DELETE FROM runs WHERE id = ?", [&run.id])?;
                }
                Ok(())
            })?;
            // Else the results of a week without the user fill the next message.
            self.keep_from_model(&old);
        }
        Ok(old)
    }

    fn update(
        &self,
        id: &str,
        from: i64,
        work: impl FnOnce(&Connection, &mut Routine) -> Result<()>,
    ) -> Result<Routine> {
        self.work.change(&ROUTINES, |change| {
            let version = change.replace("routines", id, from)?;
            let mut routine = routine(change, id)?;
            work(change, &mut routine)?;
            routine.version = version;
            routine.save(change)?;
            Ok(routine)
        })
    }

    /// Nothing changes if the run is gone or over.
    fn update_run(&self, id: &str, work: impl FnOnce(&mut Run)) -> Result<Option<Run>> {
        self.work.change(&ROUTINES, |change: &mut Change| {
            let Some(mut run) = open_run(change, id)? else {
                return Ok(None);
            };
            run.version = change.replace("runs", id, run.version)?;
            work(&mut run);
            run.save(change)?;
            Ok(Some(run))
        })
    }
}

impl About {
    /// The name comes into a row and into commands, so it is one line.
    fn checked(mut self) -> Result<Self> {
        self.name = self.name.split_whitespace().collect::<Vec<_>>().join(" ");
        self.task = self.task.trim().to_owned();
        if self.name.is_empty() {
            bail!("A routine needs a name");
        }
        if self.task.is_empty() {
            bail!("A routine needs a task");
        }
        Ok(self)
    }
}

impl By<'_> {
    fn edit(self, now: &ZonedDateTime, before: Option<About>) -> Option<Edit> {
        let Self::Clown { reason } = self else {
            return None;
        };
        Some(Edit { at: now.timestamp(), reason: reason.map(str::to_owned), before })
    }
}

impl Run {
    /// Whether the result goes into the chat of the clown.
    pub fn is_told(&self, tell: Tell) -> bool {
        let has_failed = self.state == State::Failed;
        match tell {
            Tell::All => true,
            Tell::Important => has_failed || self.important,
            Tell::Failures => has_failed,
        }
    }

    fn read(row: &Row) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            version: row.get("version")?,
            routine: row.get("routine")?,
            agent: row.get("agent")?,
            session: row.get("session")?,
            started: time(row.get("started")?),
            ended: row.get::<_, Option<i64>>("ended")?.map(time),
            state: row.get::<_, Json<_>>("state")?.0,
            important: row.get("important")?,
            text: row.get("text")?,
        })
    }

    fn save(&self, database: &Connection) -> Result<()> {
        let Self { id, version, session, started, ended, state, important, text, routine: _, agent: _ } = self;
        database.execute(
            "UPDATE runs SET version = ?, session = ?, started = ?, ended = ?, state = ?, important = ?, text = ?
             WHERE id = ?",
            params![
                version,
                session,
                started.as_millisecond(),
                ended.map(Timestamp::as_millisecond),
                Json(state),
                important,
                text,
                id
            ],
        )?;
        Ok(())
    }
}

impl Routine {
    /// Plans the next start if the time of this one is there.
    fn go_on(&mut self, change: &mut Change, now: &ZonedDateTime) -> Result<()> {
        if self.next.is_none_or(|next| next > now.timestamp()) {
            return Ok(());
        }
        self.next = self.about.when.next(now, self.next)?;
        if self.next.is_none() {
            self.paused = Some(Pause::Over);
        }
        self.version = change.replace("routines", &self.id, self.version)?;
        self.save(change)
    }

    /// Counts the failures in a row. Too many of them pause the routine.
    fn count(&mut self, has_failed: bool) {
        self.failures = if has_failed { self.failures + 1 } else { 0 };
        if self.failures >= MAX_FAILURES && self.paused.is_none() {
            self.next = None;
            self.paused = Some(Pause::Failures);
        }
    }

    /// A new schedule of a routine that is not paused begins now.
    fn plan_again(&mut self, now: &ZonedDateTime, before: &About) -> Result<()> {
        let is_over = self.paused == Some(Pause::Over);
        if before.when != self.about.when && (self.paused.is_none() || is_over) {
            self.next = self.about.when.next(now, None)?;
            self.paused = self.next.is_none().then_some(Pause::Over);
        }
        Ok(())
    }

    fn read(row: &Row) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            version: row.get("version")?,
            clown: row.get("clown")?,
            about: row.get::<_, Json<_>>("about")?.0,
            next: row.get::<_, Option<i64>>("next")?.map(time),
            paused: row.get::<_, Option<Json<_>>>("paused")?.map(|paused| paused.0),
            failures: row.get("failures")?,
            edit: row.get::<_, Option<Json<_>>>("edit")?.map(|edit| edit.0),
        })
    }

    fn save(&self, database: &Connection) -> Result<()> {
        let Self { id, version, about, next, paused, failures, edit, clown: _ } = self;
        database.execute(
            "UPDATE routines SET version = ?, about = ?, next = ?, paused = ?, failures = ?, edit = ? WHERE id = ?",
            params![
                version,
                Json(about),
                next.map(Timestamp::as_millisecond),
                paused.map(Json),
                failures,
                edit.as_ref().map(Json),
                id
            ],
        )?;
        Ok(())
    }
}

/// The work of the host has the routines.
impl Debug for Routines {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        formatter.debug_struct("Routines").finish_non_exhaustive()
    }
}

/// A value of a column that is JSON.
struct Json<T>(T);

impl<T: Serialize> ToSql for Json<T> {
    fn to_sql(&self, to: Assign) -> rusqlite::Result<()> {
        let text = serde_json::to_string(&self.0);
        text.map_err(|error| rusqlite::Error::ToSqlConversionFailure(error.into()))?.to_sql(to)
    }
}

impl<T: DeserializeOwned> FromSql for Json<T> {
    fn column_result(value: ValueRef) -> FromSqlResult<Self> {
        serde_json::from_str(value.as_str()?).map(Self).map_err(|error| FromSqlError::Other(error.into()))
    }
}

fn time(milliseconds: i64) -> Timestamp {
    Timestamp::from_millisecond(milliseconds).unwrap_or(Timestamp::MIN)
}

fn routine(database: &Connection, id: &str) -> Result<Routine> {
    let found = database.query_row("SELECT * FROM routines WHERE id = ?", [id], Routine::read).optional()?;
    found.context("The routine does not exist any more")
}

fn runs(database: &Connection, routine: &str) -> Result<Vec<Run>> {
    let mut find = database.prepare("SELECT * FROM runs WHERE routine = ? ORDER BY id DESC")?;
    Ok(find.query_map([routine], Run::read)?.collect::<rusqlite::Result<_>>()?)
}

fn open_run(database: &Connection, id: &str) -> Result<Option<Run>> {
    let find = "SELECT * FROM runs WHERE id = ? AND ended IS NULL";
    Ok(database.query_row(find, [id], Run::read).optional()?)
}

/// The clown names its routines in commands.
fn check_name(database: &Connection, clown: &str, name: &str, own: Option<&str>) -> Result<()> {
    let find =
        "SELECT id FROM routines WHERE clown = ? AND json_extract(about, '$.name') = ? COLLATE NOCASE AND id IS NOT ?";
    if database.query_row(find, params![clown, name, own], |_| Ok(())).optional()?.is_some() {
        bail!("There is a routine {name} already");
    }
    Ok(())
}
