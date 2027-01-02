//! The clowns: permanent agents of the user, each with one chat and a home folder. Here is what Circus knows of them.
//! What a clown knows of itself is in its home, and only the clown writes there after its creation.

mod follows;
mod told;

use std::{
    env,
    fmt::{self, Debug, Formatter},
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, Row, params, types::Type};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub use follows::{FOLLOWS, UNKNOWN_SIZE};
pub use told::Opening;

use crate::{
    asides,
    list::{self, Chat, ClownChat, Former},
    server::from_home,
    told::Told,
    waiting::waiting,
    work::{New, Topic, Work},
};

/// An interface names a clown with it when it opens the first session of the clown.
pub const CLOWN: &str = "app.circus/clown";

/// Each clown gets it when its session opens. It is not in the home, so an update changes no file of a clown.
const PROMPT: &str = include_str!("prompt.md");
const IN_HOME: &str = include_str!("in-home.md");
const IN_PROJECT: &str = include_str!("in-project.md");
const IN_FOLDER: &str = include_str!("in-folder.md");
/// Names the topic, and the instructions in Pi.
pub const NAME: &str = "clowns";
pub const CLOWNS: Topic = Topic {
    name: NAME,
    steps: &[
        "CREATE TABLE clowns (
        id TEXT PRIMARY KEY,
        version INTEGER NOT NULL,
        name TEXT NOT NULL,
        folder TEXT NOT NULL,
        agent TEXT NOT NULL,
        session TEXT,
        model TEXT,
        level TEXT,
        icon TEXT,
        color TEXT,
        chosen INTEGER NOT NULL DEFAULT 0,
        archived INTEGER NOT NULL DEFAULT 0
    ) STRICT;",
        "
        ALTER TABLE clowns ADD COLUMN closed_projects TEXT NOT NULL DEFAULT '[]';
        ALTER TABLE clowns ADD COLUMN personal_memory INTEGER NOT NULL DEFAULT 1;
        CREATE TABLE former_clowns (id TEXT PRIMARY KEY, name TEXT NOT NULL) STRICT;
    ",
        "
        ALTER TABLE clowns ADD COLUMN built_in TEXT;
        CREATE UNIQUE INDEX built_in_clowns ON clowns (built_in);
    ",
        told::TABLE,
        "
        ALTER TABLE clowns ADD COLUMN project TEXT;
        ALTER TABLE clowns ADD COLUMN works_in TEXT;
    ",
        "ALTER TABLE clowns ADD COLUMN former TEXT NOT NULL DEFAULT '[]';",
        follows::TABLE,
        "ALTER TABLE clowns ADD COLUMN private INTEGER NOT NULL DEFAULT 0;",
    ],
};
const COLUMNS: &str =
    "id, version, name, folder, built_in, agent, session, model, level, icon, color, chosen, archived,
    project, works_in, former, private";
/// Every window loads the icon with the list of chats.
const MAX_ICON_BYTES: usize = 128 * 1024;
const MAX_FOLDER_CHARS: usize = 60;
/// What a clown in a project reads of its own AGENTS.md with its instructions. The rest is in the file.
const MAX_ABOUT_CHARS: usize = 20_000;

pub struct Clowns {
    work: Arc<Work>,
    /// Has the homes.
    folder: PathBuf,
    told: Told<Vec<Former>>,
    histories: told::Histories,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Clown {
    pub id: String,
    pub version: i64,
    /// Its home.
    pub folder: String,
    /// The folder of the project or of the chat from which it came. A clown without one works in its home.
    pub works_in: Option<String>,
    /// The name that the interface has for a clown that comes with Circus. The user made the others.
    pub built_in: Option<String>,
    #[serde(flatten)]
    pub about: About,
}

/// What an interface can change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct About {
    pub name: String,
    pub agent: String,
    /// Nothing before the first message.
    pub session: Option<String>,
    pub model: Option<String>,
    pub level: Option<String>,
    /// A name from the library of the interface, or a picture as a `data:` URL.
    pub icon: Option<String>,
    pub color: Option<String>,
    /// The user chose the icon, so the clown must not change it.
    pub chosen: bool,
    pub archived: bool,
    /// The row in the list of the project to which the clown is bound: it works in its folder and reads what its agents
    /// read. The clown is not a part of the project and stays when it goes. Nothing for a clown that is bound to none.
    pub project: Option<String>,
    /// The chats that the clown had with its former agents, the oldest first. It reads them as its present one.
    #[serde(default)]
    pub former: Vec<Former>,
    /// It came out of a private project: while it is bound to none, its chat and the chats under it stay closed to other
    /// agents.
    #[serde(default)]
    pub private: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct Wanted {
    pub(crate) name: String,
    /// In the words of the user. A clown without one takes any work.
    #[serde(default)]
    pub(crate) task: String,
    pub(crate) agent: String,
    pub(crate) model: Option<String>,
    pub(crate) level: Option<String>,
    pub(crate) icon: Option<String>,
    pub(crate) color: Option<String>,
    /// A clown that is bound to a project needs both, see [`About::project`] and [`Clown::works_in`]. `works_in` alone is
    /// the folder of a chat that becomes a clown.
    pub(crate) project: Option<String>,
    pub(crate) works_in: Option<String>,
    /// Its chat, if it began before the clown.
    pub(crate) session: Option<String>,
    /// See [`About::private`].
    #[serde(default)]
    pub(crate) private: bool,
}

impl Clowns {
    pub fn new(work: Arc<Work>, folder: PathBuf) -> Self {
        let told = Told::new(work.clone(), &CLOWNS, told::NAME, asides::CLOWN);
        Self { work, folder, told, histories: told::Histories::default() }
    }

    /// The oldest first.
    pub fn list(&self) -> Result<Vec<Clown>> {
        self.work.read(|database| {
            let mut find = database.prepare(&format!("SELECT {COLUMNS} FROM clowns ORDER BY id"))?;
            let clowns = find.query_map([], read)?;
            Ok(clowns.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn find(&self, id: &str) -> Result<Option<Clown>> {
        self.work.read(|database| find(database, "id = ?", &[id]))
    }

    /// The clown with this chat.
    pub fn of_chat(&self, agent: &str, session: &str) -> Result<Option<Clown>> {
        self.work.read(|database| of_session(database, agent, session))
    }

    /// The clown that works in this chat: its own one, or that of a run of its routines.
    pub fn working_in(&self, agent: &str, session: &str) -> Result<Option<Clown>> {
        self.work.read(|database| working_in(database, agent, session))
    }

    /// The project of each chat of a clown, also of its former ones and of the runs of its routines: the list can have
    /// no row for them. A former chat also names the present one, which counts as the same chat.
    pub fn homes(&self) -> Result<Vec<ClownChat>> {
        self.work.read(|database| {
            let mut find = database.prepare_cached(
                "SELECT agent, session, project, NULL, NULL, private, id FROM clowns WHERE session IS NOT NULL
                 UNION ALL
                 SELECT former.value ->> 'agent', former.value ->> 'session', project, clowns.agent, clowns.session,
                     private, clowns.id
                 FROM clowns, json_each(clowns.former) AS former
                 UNION ALL
                 SELECT runs.agent, runs.session, project, NULL, NULL, private, clowns.id FROM runs
                 JOIN routines ON routines.id = runs.routine
                 JOIN clowns ON clowns.id = routines.clown WHERE runs.session IS NOT NULL",
            )?;
            let homes = find.query_map([], |row| {
                let project: Option<String> = row.get(2)?;
                let chat = Chat { agent: row.get(0)?, session: row.get(1)? };
                let present: Option<(String, Option<String>)> = row
                    .get::<_, Option<String>>(3)?
                    .map(|agent| Ok::<_, rusqlite::Error>((agent, row.get(4)?)))
                    .transpose()?;
                let present = present.and_then(|(agent, session)| Some(Chat { agent, session: session? }));
                let (private, id): (bool, String) = (row.get(5)?, row.get(6)?);
                let above = || if private { list::private_clown(&id) } else { list::CLOWNS.to_owned() };
                Ok(ClownChat { chat, project: project.unwrap_or_else(above), present })
            })?;
            Ok(homes.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn create(&self, wanted: Wanted) -> Result<Clown> {
        self.make(wanted, None)
    }

    /// The clown that comes with Circus under this name. The first call makes it, and each later one gives it as the user
    /// left it, also from the archive. So it comes to the user once.
    pub fn create_built_in(&self, built_in: &str, wanted: Wanted) -> Result<Clown> {
        match self.work.read(|database| find(database, "built_in = ?", &[built_in]))? {
            Some(clown) => Ok(clown),
            None => self.make(wanted, Some(built_in)),
        }
    }

    fn make(&self, wanted: Wanted, built_in: Option<&str>) -> Result<Clown> {
        let Wanted { name, task, agent, model, level, icon, color, project, works_in, session, private } = wanted;
        let name = name_of(&name)?;
        if project.is_some() && works_in.is_none() {
            bail!("A clown in a project needs the project and its folder");
        }
        let works_in = works_in
            .map(|folder| from_home(folder.as_ref(), &env::home_dir().unwrap_or_default()).display().to_string());
        let folder = self.make_home(&name, |home| write_home(home, &name, task.trim()))?;
        let path = folder.to_str().context("the path of the home is not UTF-8")?.to_owned();
        let about = About {
            name,
            agent,
            session,
            model,
            level,
            icon,
            color,
            chosen: false,
            archived: false,
            project,
            former: Vec::new(),
            private,
        };
        let created = self.work.change(&CLOWNS, |change| {
            // Another window can be faster.
            if let Some(built_in) = built_in
                && let Some(clown) = find(change, "built_in = ?", &[built_in])?
            {
                return Ok(clown);
            }
            if let Some(session) = &about.session
                && of_session(change, &about.agent, session)?.is_some()
            {
                bail!("This chat is a clown already");
            }
            let New { id, version } = change.add();
            change.execute(
                "INSERT INTO clowns (id, version, name, folder, built_in, agent, model, level, icon, color, session, project,
                 works_in, private) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    id,
                    version,
                    about.name,
                    path,
                    built_in,
                    about.agent,
                    about.model,
                    about.level,
                    about.icon,
                    about.color,
                    about.session,
                    about.project,
                    works_in,
                    about.private
                ],
            )?;
            Ok(Clown { id, version, folder: path.clone(), works_in, built_in: built_in.map(str::to_owned), about })
        });
        if !created.as_ref().is_ok_and(|clown| clown.folder == path) {
            // Nobody knows this home, and it has only what is from here.
            let _ = fs::remove_dir_all(&folder);
        }
        created
    }

    /// `changes`: fields of [`About`] with their new values.
    pub fn change(&self, id: &str, from: i64, changes: Map<String, Value>) -> Result<Clown> {
        self.work.change(&CLOWNS, |change| {
            let version = change.replace("clowns", id, from)?;
            let clown = find(change, "id = ?", &[id])?.context("the clown is gone")?;
            let mut about = serde_json::to_value(clown.about)?;
            about.as_object_mut().expect("it is a struct").extend(changes);
            let mut about: About = serde_json::from_value(about)?;
            about.name = name_of(&about.name)?;
            let clown = Clown { version, about, ..clown };
            save(change, &clown)?;
            Ok(clown)
        })
    }

    /// The home stays: it belongs to the user, and the clown could have work there. Its part of the memory stays too, so
    /// its name does. A clown that comes with Circus only loses its chat and goes into the archive, so that it does not come
    /// again as a new one. Answers whether the clown is gone.
    pub fn remove(&self, id: &str, from: i64) -> Result<bool> {
        self.work.change(&CLOWNS, |change| {
            let version = change.replace("clowns", id, from)?;
            let clown = find(change, "id = ?", &[id])?.context("the clown is gone")?;
            if clown.built_in.is_some() {
                let about = About { session: None, former: Vec::new(), archived: true, ..clown.about };
                save(change, &Clown { version, about, ..clown })?;
                return Ok(false);
            }
            change.execute("INSERT INTO former_clowns (id, name) SELECT id, name FROM clowns WHERE id = ?", [id])?;
            change.execute("DELETE FROM clowns WHERE id = ?", [id])?;
            Ok(true)
        })
    }

    /// The clown of this session changes its own icon.
    pub fn set_icon(&self, agent: &str, session: &str, icon: String) -> Result<Clown> {
        if !icon.starts_with("data:image/") {
            bail!("The icon is no picture");
        }
        if icon.len() > MAX_ICON_BYTES {
            bail!("The icon is too large: with its encoding it can have {} KB", MAX_ICON_BYTES / 1024);
        }
        self.work.change(&CLOWNS, |change| {
            let clown = of_session(change, agent, session)?.context("You are not a clown")?;
            if clown.about.chosen {
                bail!(
                    "Your user chose your icon, so it stays. Your user can permit a new one in the menu of your chat"
                );
            }
            let version = change.replace("clowns", &clown.id, clown.version)?;
            let clown = Clown { version, about: About { icon: Some(icon), ..clown.about }, ..clown };
            save(change, &clown)?;
            Ok(clown)
        })
    }

    /// What the agent of a session has to get if it is a clown. `params` are the ones of the request that opens the
    /// session, and a new session has no ID yet.
    pub async fn outfit(self: &Arc<Self>, agent: &str, session: Option<&str>, params: &Value) -> Option<Outfit> {
        let named = params["_meta"][CLOWN].as_str().map(str::to_owned);
        let (clowns, agent, session) = (self.clone(), agent.to_owned(), session.map(str::to_owned));
        let found = waiting(move || {
            clowns.work.read(|database| match (named, session) {
                (Some(id), _) => find(database, "id = ?", &[&id]),
                (None, Some(session)) => working_in(database, &agent, &session),
                (None, None) => Ok(None),
            })
        });
        match found.await {
            Ok(clown) => clown.map(|clown| Outfit {
                instructions: clown.instructions(),
                far_home: clown.works_in.is_some().then_some(clown.folder),
            }),
            Err(error) => {
                // The agent can work without it, and its home tells it the most.
                println!("A clown does not learn that it is one: {error:#}");
                None
            }
        }
    }

    /// A clown that is gone leaves its folder, so the next one with its name gets another one.
    fn make_home(&self, name: &str, write: impl FnOnce(&Path) -> io::Result<()>) -> Result<PathBuf> {
        let context = || format!("make a home in {}", self.folder.display());
        fs::create_dir_all(&self.folder).with_context(context)?;
        let plain = folder_name(name);
        let names = (1..).map(|number| if number == 1 { plain.clone() } else { format!("{plain}-{number}") });
        for name_of_folder in names {
            let home = self.folder.join(name_of_folder);
            match fs::create_dir(&home) {
                Ok(()) => {
                    let written = write(&home).with_context(context);
                    if written.is_err() {
                        // Nobody knows this home yet.
                        let _ = fs::remove_dir_all(&home);
                    }
                    return written.map(|()| home);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error).with_context(context),
            }
        }
        unreachable!("the numbers do not end")
    }
}

impl Clown {
    /// Where its sessions open.
    pub fn cwd(&self) -> &str {
        self.works_in.as_deref().unwrap_or(&self.folder)
    }

    fn instructions(&self) -> String {
        let place = match &self.works_in {
            None => IN_HOME.to_owned(),
            Some(folder) => {
                let text = if self.about.project.is_some() { IN_PROJECT } else { IN_FOLDER };
                // The agent reads only the AGENTS.md of the folder in which it works.
                text.replace("{work}", folder).replace("{about}", &self.own_words())
            }
        };
        // The words of the clown come last, so that nothing in them is replaced.
        let prompt = PROMPT.trim_end().replace("{name}", &self.about.name);
        prompt.replace("{place}", place.trim_end()).replacen("{folder}", &self.folder, 1)
    }

    fn own_words(&self) -> String {
        let words = fs::read_to_string(Path::new(&self.folder).join("AGENTS.md")).unwrap_or_default();
        words.trim().chars().take(MAX_ABOUT_CHARS).collect()
    }
}

/// What the agent of a clown gets when its session opens.
pub struct Outfit {
    pub instructions: String,
    /// Its home, if it works in another folder. Claude Code asks the user before it reads a file outside of its folders.
    pub far_home: Option<String>,
}

/// An agent of the host has the clowns.
impl Debug for Clowns {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        formatter.debug_struct("Clowns").field("folder", &self.folder).finish_non_exhaustive()
    }
}

/// Claude Code reads only its own file.
fn write_home(home: &Path, name: &str, task: &str) -> io::Result<()> {
    let task = if task.is_empty() { "Your user gave you no task of your own. Take any work." } else { task };
    fs::write(home.join("AGENTS.md"), format!("# {name}\n\nYour name is {name}.\n\n## Your task\n\n{task}\n"))?;
    fs::write(home.join("CLAUDE.md"), "@AGENTS.md\n")
}

/// The name comes into a heading and into the instructions, so it is one line.
fn name_of(text: &str) -> Result<String> {
    let name = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        bail!("A clown needs a name");
    }
    Ok(name)
}

/// Permitted on each system. Windows takes no dot at the end.
fn folder_name(name: &str) -> String {
    let is_plain = |c: char| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.');
    let plain: String = name.chars().take(MAX_FOLDER_CHARS).map(|c| if is_plain(c) { c } else { '-' }).collect();
    let plain = plain.trim_matches([' ', '.', '-']);
    if plain.is_empty() { "clown".to_owned() } else { plain.to_owned() }
}

fn read(row: &Row) -> rusqlite::Result<Clown> {
    Ok(Clown {
        id: row.get("id")?,
        version: row.get("version")?,
        folder: row.get("folder")?,
        works_in: row.get("works_in")?,
        built_in: row.get("built_in")?,
        about: About {
            name: row.get("name")?,
            agent: row.get("agent")?,
            session: row.get("session")?,
            model: row.get("model")?,
            level: row.get("level")?,
            icon: row.get("icon")?,
            color: row.get("color")?,
            chosen: row.get("chosen")?,
            archived: row.get("archived")?,
            project: row.get("project")?,
            former: serde_json::from_str(&row.get::<_, String>("former")?)
                .map_err(|error| rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(error)))?,
            private: row.get("private")?,
        },
    })
}

fn find(database: &Connection, condition: &str, values: &[&str]) -> Result<Option<Clown>> {
    let find = format!("SELECT {COLUMNS} FROM clowns WHERE {condition}");
    Ok(database.query_row(&find, rusqlite::params_from_iter(values), read).optional()?)
}

fn of_session(database: &Connection, agent: &str, session: &str) -> Result<Option<Clown>> {
    find(database, "agent = ? AND session = ?", &[agent, session])
}

fn working_in(database: &Connection, agent: &str, session: &str) -> Result<Option<Clown>> {
    if let Some(clown) = of_session(database, agent, session)? {
        return Ok(Some(clown));
    }
    // It does a routine in this chat, see [`crate::routines`].
    let of_run = "id = (SELECT clown FROM routines JOIN runs ON runs.routine = routines.id
        WHERE runs.agent = ? AND runs.session = ?)";
    find(database, of_run, &[agent, session])
}

fn save(database: &Connection, Clown { id, version, about, .. }: &Clown) -> Result<()> {
    let About { name, agent, session, model, level, icon, color, chosen, archived, project, former, private } = about;
    let former = serde_json::to_string(former)?;
    database.execute(
        "UPDATE clowns SET version = ?, name = ?, agent = ?, session = ?, model = ?, level = ?, icon = ?, color = ?,
         chosen = ?, archived = ?, project = ?, former = ?, private = ? WHERE id = ?",
        params![
            version, name, agent, session, model, level, icon, color, chosen, archived, project, former, private, id
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{env, process};

    use super::*;
    use crate::journal::Journal;

    #[test]
    fn a_clown_that_was_not_made_leaves_no_folder() {
        let folder = env::temp_dir().join(format!("clown-no-home-{}", process::id()));
        fs::create_dir_all(&folder).unwrap();
        let journal = Arc::new(Journal::create(&folder.join("journal")).unwrap());
        // No topic, so the file has no table for a clown.
        let work = Arc::new(Work::new(folder.join("work.sqlite"), &[], journal));
        let clowns = Clowns::new(work, folder.join("clowns"));
        let homes = || fs::read_dir(folder.join("clowns")).unwrap().count();

        let full_disk = |home: &Path| {
            fs::write(home.join("AGENTS.md"), "# A")?;
            Err(io::Error::from(io::ErrorKind::StorageFull))
        };
        clowns.make_home("Ada", full_disk).unwrap_err();
        assert_eq!(homes(), 0);

        let wanted = serde_json::json!({ "name": "Ada", "agent": "fake" });
        clowns.create(serde_json::from_value(wanted).unwrap()).unwrap_err();
        assert_eq!(homes(), 0);
        drop(clowns);
        // Windows keeps the files of the journal until its thread ends.
        let _ = fs::remove_dir_all(folder);
    }
}
