//! Many records at once, to bring them from another program or to give them to one.

use std::collections::HashMap;

use anyhow::Result;
use jiff::{Timestamp, ZonedDateTime};
use serde::{Deserialize, Serialize};

use super::{Content, Draft, MEMORY, Memory, Place, Record, Refused, Rights, What, keep, links, open_catalog, tables};
use crate::{list::Chat, work::New};

#[derive(Debug, Deserialize)]
pub struct Import {
    #[serde(default)]
    pub catalogs: Vec<About>,
    pub records: Vec<Imported>,
}

/// A new catalog needs its description. A catalog that has records keeps its own.
#[derive(Debug, Deserialize)]
pub struct About {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Deserialize)]
pub struct Imported {
    #[serde(flatten)]
    pub draft: Draft,
    /// The chat that stored it first. Without one, it is the chat that imports.
    pub from: Option<Chat>,
}

/// What became of the records.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub added: usize,
    pub corrected: usize,
    pub unchanged: usize,
}

impl Memory {
    /// Stores all of them or none. A record with the name of an old one corrects it, so a second import brings only what
    /// changed in the meantime. The links can lead to a record that comes later.
    pub fn import(&self, by: Option<&Chat>, rights: &Rights, place: &Place, import: Import) -> Result<Counts> {
        self.work.change(&MEMORY, |change| {
            if !(rights.writes)(place) {
                return Err(Refused::closed(place).into());
            }
            let abouts: HashMap<_, _> =
                import.catalogs.iter().map(|about| (about.name.trim().to_lowercase(), &*about.description)).collect();
            let mut catalogs = HashMap::new();
            // By the catalog and the name, as a twin is found.
            let mut old = HashMap::new();
            let mut counts = Counts::default();
            let mut changed = Vec::new();
            for Imported { draft, from } in import.records {
                let key = draft.catalog.trim().to_lowercase();
                if !catalogs.contains_key(&key) {
                    let about = draft.about.as_deref().or(abouts.get(&key).copied());
                    let catalog = open_catalog(change, place, &draft.catalog, about)?.id;
                    for record in tables::records(change, "NOT is_deleted AND catalog = ?", [&catalog])? {
                        old.insert((catalog.clone(), record.content.name.to_lowercase()), Some(record));
                    }
                    catalogs.insert(key.clone(), catalog);
                }
                let content = Content {
                    catalog: catalogs[&key].clone(),
                    name: draft.name,
                    summary: draft.summary,
                    kind: draft.kind,
                    date: draft.date.unwrap_or_else(|| ZonedDateTime::now().date()),
                    text: draft.text,
                    is_deleted: false,
                }
                .checked()?;
                // Nothing stays in its place, so that the same name in this import is found.
                let known = old.insert((content.catalog.clone(), content.name.to_lowercase()), None);
                let (what, before, record) = match known {
                    Some(Some(record)) => (What::Corrected, Some(record.clone()), Record { content, ..record }),
                    Some(None) => {
                        let twice = format!("The import has the record {} of {} twice", content.name, draft.catalog);
                        return Err(Refused(twice).into());
                    }
                    None => {
                        let New { id, version } = change.add();
                        let record = Record {
                            number: tables::next_number(change)?,
                            id,
                            version,
                            place: place.clone(),
                            content,
                            from: from.or_else(|| by.cloned()),
                            added: Timestamp::now(),
                        };
                        tables::insert(change, &record)?;
                        // A link finds it by its name.
                        tables::save_content(change, &record)?;
                        (What::Added, None, record)
                    }
                };
                changed.push((what, before, record));
            }

            let names = links::Names::of(change, place)?;
            for (what, before, mut record) in changed {
                record.content.text = names.to_numbers(&record.content.text);
                if before.as_ref().is_some_and(|before| before.content == record.content) {
                    counts.unchanged += 1;
                    continue;
                }
                if before.is_some() {
                    record.version = change.replace("memory_records", &record.id, record.version)?;
                    counts.corrected += 1;
                } else {
                    counts.added += 1;
                }
                let targets = links::targets(change, before.as_ref(), &record.content.text, rights)?;
                keep(change, &record, what, by, &targets)?;
            }
            Ok(counts)
        })
    }

    /// All records of this place. Their links have names in place of numbers, as [Self::import] takes them.
    pub fn export(&self, place: &Place) -> Result<Vec<Record>> {
        self.work.read(|database| {
            let names = links::Names::of(database, place)?;
            let all = tables::records(database, "NOT is_deleted ORDER BY number", [])?.into_iter();
            let own = all.filter(|record| record.place == *place).map(|mut record| {
                record.content.text = names.to_names(&record.content.text);
                record
            });
            Ok(own.collect())
        })
    }
}
