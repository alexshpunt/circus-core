//! What `circus --skill` prints: an overview, and a text for each extension and each subject of `circus`. All of it comes
//! from files, so it also works without a core. Only the list of the commands needs a core that runs.

use std::collections::BTreeMap;
use std::path::Path;

use agent_host::extensions::commands::Command;
use agent_host::extensions::skills::{self, FIRST, Skill};

use super::{
    extensions::{self, OfProject},
    manual,
};
use crate::paths::Paths;
use crate::rpc::RpcError;

const REPOSITORY: &str = "https://github.com/alexshpunt/circus-core/blob/develop";
/// The place of the list in the overview.
const LIST: &str = "<!-- skills -->\n";
/// This skill also has the part [`FILES`] of all others.
const PLACES: &str = "places";
const FILES: &str = "\n## Files\n";

/// Prints the overview without words, a skill with one, and a page of it with two.
pub(super) fn show(words: &[&str]) -> Result<String, RpcError> {
    let known = Known::read()?;
    match *words {
        [] => Ok(known.overview()),
        [name] => known.skill(name, None),
        [name, page] => known.skill(name, Some(page)),
        _ => Err(RpcError::new("usage", "a skill has a name and at most one page", "see `circus --skill`")),
    }
}

struct Known {
    skills: Vec<Skill>,
    off: Vec<String>,
    /// What a name in braces stands for in each text.
    places: BTreeMap<&'static str, String>,
}

impl Known {
    fn read() -> Result<Self, RpcError> {
        let paths = Paths::from_env()?;
        let home =
            std::env::home_dir().ok_or_else(|| RpcError::new("unavailable", "the user has no home folder", ""))?;
        let agents = crate::agents::folder(&paths);
        let mut skills = built_in();
        for skill in skills::find(&home, &agents) {
            match skills.iter_mut().find(|other| other.name == skill.name) {
                // Its commands stand in place of the built-in ones too.
                Some(other) => *other = skill,
                None => skills.push(skill),
            }
        }
        let here = extensions::here();
        for OfProject { name, id, folder } in here.extensions {
            // A text of Circus itself always wins.
            if !skills.iter().any(|skill| skill.name == name.to_string()) {
                skills.push(skills::of_project(&name, &id, &folder, &agents));
            }
        }
        let off = here.off.unwrap_or_else(|| skills::turned_off(&agents));
        Ok(Self { skills, off, places: places(&paths, &home, &agents) })
    }

    fn overview(&self) -> String {
        // Only an extension that says nothing about itself needs its commands here.
        let has_silent = self.skills.iter().any(|skill| about(skill).is_none());
        let commands = if has_silent { extensions::listed() } else { Vec::new() };
        let rows = self.skills.iter().map(|skill| {
            let off = if self.is_off(skill) { " (off)" } else { "" };
            let about = about(skill).unwrap_or_else(|| {
                let of_skill = commands.iter().filter(|command| command.extension.to_string() == skill.name);
                of_skill.map(|command| format!("`circus {}`", command.usage)).collect::<Vec<_>>().join(", ")
            });
            format!("- `{}`{off}: {}\n", skill.name, about.replace('\n', " "))
        });
        self.fill(&manual::manual().replace(LIST, &rows.collect::<String>()), None)
    }

    fn skill(&self, name: &str, page: Option<&str>) -> Result<String, RpcError> {
        let commands = extensions::listed();
        let by_command = || {
            let command = commands.iter().find(|command| command.words.first().is_some_and(|word| word == name))?;
            self.skills.iter().find(|skill| skill.name == command.extension.to_string())
        };
        let skill = self.skills.iter().find(|skill| skill.name == name).or_else(by_command).ok_or_else(|| {
            let names: Vec<_> = self.skills.iter().map(|skill| skill.name.as_str()).collect();
            RpcError::new(
                "usage",
                format!("there is no skill {name:?}"),
                format!("choose one of: {}", names.join(", ")),
            )
        })?;
        let text = match page {
            Some(page) => page_of(skill, page)?,
            None => self.first(skill, &commands),
        };
        Ok(self.fill(&text, Some(skill)))
    }

    fn first(&self, skill: &Skill, commands: &[Command]) -> String {
        let mut text = match skill.texts.get(FIRST) {
            Some(text) => split_header(text).1.to_owned(),
            None => made(skill),
        };
        if skill.name == PLACES {
            text += &self.files();
        }
        if self.is_off(skill) {
            let note = "This extension is off, and its commands do not work. Your user can turn it on in Settings > Extensions.";
            text = format!("> {note}\n\n{text}");
        }
        let named = skill.texts.values().map(String::as_str).collect::<Vec<_>>().join("\n");
        let more =
            commands.iter().filter(|command| command.extension.to_string() == skill.name && !names(&named, command));
        let more: String =
            more.map(|command| format!("- `circus {}`: {}\n", command.usage, command.description)).collect();
        if !more.is_empty() {
            let title = if skill.texts.contains_key(FIRST) { "More commands" } else { "Commands" };
            text += &format!("\n## {title}\n\n{more}\n`circus <command> --help` shows the options of one.\n");
        }
        let pages = skill.texts.iter().filter(|(page, _)| *page != FIRST);
        let pages: String = pages
            .map(|(page, text)| format!("- `circus --skill {} {page}`: {}\n", skill.name, title_of(text)))
            .collect();
        if !pages.is_empty() {
            text += &format!("\n## Pages\n\n{pages}");
        }
        text
    }

    /// The files of each skill, below its name.
    fn files(&self) -> String {
        let parts = self.skills.iter().filter_map(|skill| {
            let (_, after) = skill.texts.get(FIRST)?.split_once(FILES)?;
            let part = after.split("\n## ").next().unwrap_or(after);
            Some(format!("\n## Files of `{}`\n\n{}\n", skill.name, self.fill(part.trim(), Some(skill))))
        });
        parts.collect()
    }

    fn is_off(&self, skill: &Skill) -> bool {
        self.off.contains(&skill.name)
    }

    /// Puts the real places into the text. An unknown name in braces stays, because it can be a part of an example.
    fn fill(&self, text: &str, skill: Option<&Skill>) -> String {
        let common = self.places.iter().map(|(name, place)| ((*name).to_owned(), place.clone()));
        let packages = skill.into_iter().flat_map(|skill| &skill.packages);
        let own = packages.map(|(name, folder)| (name.to_string(), folder.display().to_string()));
        let folder = skill.and_then(|skill| skill.folder.as_ref());
        let folder = folder.map(|folder| ("folder".to_owned(), folder.display().to_string()));
        common
            .chain(own)
            .chain(folder)
            .fold(text.to_owned(), |text, (name, place)| text.replace(&format!("{{{name}}}"), &place))
    }
}

fn places(paths: &Paths, home: &Path, agents: &Path) -> BTreeMap<&'static str, String> {
    let circus = home.join(".circus");
    let places = [
        ("home", home),
        ("config", &paths.config),
        ("state", &paths.state),
        ("agents", agents),
        ("settings", &agents.join("settings.json")),
        ("log", &paths.state.join("agents.log")),
        ("circus", &circus),
        ("extensions", &circus.join("extensions")),
    ];
    places.into_iter().map(|(name, place)| (name, place.display().to_string())).collect()
}

fn built_in() -> Vec<Skill> {
    let mut skills: Vec<Skill> = Vec::new();
    for text in &manual::SKILLS {
        // Outside of the repository only full addresses lead to its files.
        let content = text.read().replace("](../", &format!("]({REPOSITORY}/"));
        let texts = BTreeMap::from([(text.page.to_owned(), content)]);
        match skills.last_mut().filter(|skill| skill.name == text.skill) {
            Some(skill) => skill.texts.extend(texts),
            None => skills.push(Skill {
                name: text.skill.to_owned(),
                title: None,
                description: None,
                instructions: String::new(),
                texts,
                folder: None,
                packages: BTreeMap::new(),
            }),
        }
    }
    skills
}

/// A skill for an extension whose author wrote none.
fn made(skill: &Skill) -> String {
    let title = skill.title.as_ref().unwrap_or(&skill.name);
    let folder = skill.folder.as_ref().map(|_| "Its files are in `{folder}`.".to_owned());
    let parts = [skill.description.clone(), Some(skill.instructions.clone()), folder];
    let parts = parts.into_iter().flatten().filter(|part| !part.trim().is_empty());
    parts.fold(format!("# {title}\n"), |text, part| format!("{text}\n{}\n", part.trim()))
}

fn page_of(skill: &Skill, page: &str) -> Result<String, RpcError> {
    if let Some(text) = skill.texts.get(page).filter(|_| page != FIRST) {
        return Ok(split_header(text).1.to_owned());
    }
    let pages: Vec<_> = skill.texts.keys().map(String::as_str).filter(|page| *page != FIRST).collect();
    let hint = match pages.as_slice() {
        [] => format!("it has no pages: run `circus --skill {}`", skill.name),
        pages => format!("choose one of: {}", pages.join(", ")),
    };
    Err(RpcError::new("usage", format!("the skill {} has no page {page:?}", skill.name), hint))
}

/// One line for the overview.
fn about(skill: &Skill) -> Option<String> {
    let of_text = skill.texts.get(FIRST).and_then(|text| description_in(split_header(text).0?));
    of_text.or_else(|| skill.description.clone()).or_else(|| skill.title.clone())
}

/// Splits a text into the lines between the two `---` at its top and the rest.
fn split_header(text: &str) -> (Option<&str>, &str) {
    let split = text.strip_prefix("---").and_then(|rest| rest.split_once("\n---"));
    match split {
        Some((header, rest)) => (Some(header), rest.trim_start()),
        None => (None, text),
    }
}

fn description_in(header: &str) -> Option<String> {
    let value = header.lines().find_map(|line| line.strip_prefix("description:"))?.trim();
    Some(serde_json::from_str(value).unwrap_or_else(|_| value.to_owned()))
}

/// The first heading.
fn title_of(text: &str) -> &str {
    split_header(text).1.lines().find_map(|line| line.strip_prefix("# ")).unwrap_or_default()
}

fn names(text: &str, command: &Command) -> bool {
    let words = format!("circus {}", command.words.join(" "));
    text.split(&words).skip(1).any(|after| after.starts_with(['`', ' ', '\n']))
}
