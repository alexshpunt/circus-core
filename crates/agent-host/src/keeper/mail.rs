//! Messages from the terminal that no host took yet. They outlive the keeper.

use std::io;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::files::SessionFiles;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Letter {
    pub id: String,
    pub text: String,
    /// Core wrote it and not the user. A letter from before this field has none.
    #[serde(default)]
    pub from_core: bool,
}

/// The letters in their order. The file always has the same ones.
pub struct Mail(Vec<Letter>);

impl Mail {
    pub fn open(files: &SessionFiles) -> io::Result<Self> {
        let text = files.mail()?;
        let letters = text.lines().map(serde_json::from_str);
        Ok(Self(letters.collect::<Result<_, _>>()?))
    }

    pub fn add(&mut self, text: String, from_core: bool, files: &SessionFiles) -> io::Result<Letter> {
        let letter = Letter { id: Uuid::now_v7().to_string(), text, from_core };
        self.0.push(letter.clone());
        self.save(files)?;
        Ok(letter)
    }

    pub fn taken(&mut self, id: &str, files: &SessionFiles) -> io::Result<()> {
        self.0.retain(|letter| letter.id != id);
        self.save(files)
    }

    pub fn letters(&self) -> &[Letter] {
        &self.0
    }

    fn save(&self, files: &SessionFiles) -> io::Result<()> {
        let lines = self.0.iter().map(|letter| {
            let line = serde_json::to_string(letter).expect("a letter has only text");
            line + "\n"
        });
        files.write_mail(&lines.collect::<String>())
    }
}
