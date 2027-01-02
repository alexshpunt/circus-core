//! Who an agent works for, who talks with it and which terminals it has, as Circus Core knows it. Agents change this
//! without the host, so the host listens to the core.

use std::{collections::HashSet, time::Duration};

use anyhow::{Context, Result};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    time::{sleep, timeout},
};

use super::{
    Keepers, Knock,
    files::{SessionFiles, helpers, session_in},
};
use crate::list::Chat;

const LISTEN_AGAIN: Duration = Duration::from_secs(1);
const KNOW_LIMIT: Duration = Duration::from_secs(10);

/// What the core knows about the agent in one terminal.
#[derive(Debug, PartialEq)]
struct Relation {
    terminal: String,
    /// The terminal of the agent that follows this one.
    owner: Option<String>,
    /// The chat of an owner on another computer.
    owner_chat: Option<Chat>,
    with_user: bool,
}

impl Keepers {
    /// Listens to the core until the host ends. `changed` gets each chat whose relation is another one now.
    pub async fn follow_relations(&self, changed: impl Fn(&Knock)) {
        loop {
            // The core can restart at any time. The next connection starts with everything that it knows.
            let _ = self.listen(&changed).await;
            sleep(LISTEN_AGAIN).await;
        }
    }

    /// Whether the core told its terminals since the start of the host.
    pub(super) fn knows_terminals(&self) -> bool {
        *self.knows_relations.borrow()
    }

    /// Waits until the host knows who talks with the agents. Right after its start it does not.
    pub(super) async fn relations_known(&self) -> Result<()> {
        let mut knows = self.knows_relations.subscribe();
        let known = timeout(KNOW_LIMIT, knows.wait_for(|knows| *knows)).await;
        known.context("Circus Core did not tell its terminals")?.context("the host ends")?;
        Ok(())
    }

    async fn listen(&self, changed: impl Fn(&Knock)) -> Result<()> {
        let mut events = self.core.events()?;
        let mut lines = BufReader::new(events.stdout.take().expect("the output is a pipe")).lines();
        while let Some(line) = lines.next_line().await? {
            let message: Value = serde_json::from_str(&line).context("read an event")?;
            let snapshot = known(&message);
            match snapshot {
                Some(terminals) => {
                    self.terminals.replace(terminals);
                    self.shells.replace(terminals);
                }
                None => {
                    self.terminals.apply(&message["params"]);
                    self.shells.apply(&message["params"]);
                    self.pass_notice(&message["params"]);
                }
            }
            for relation in self.relations(&message)? {
                if let Some(session) = self.learn(&relation)? {
                    changed(&session);
                }
            }
            if snapshot.is_some() {
                self.knows_relations.send_replace(true);
            }
        }
        Ok(())
    }

    fn relations(&self, message: &Value) -> Result<Vec<Relation>> {
        if let Some(relation) = told(message) {
            return Ok(vec![relation]);
        }
        let Some(terminals) = known(message) else {
            return Ok(Vec::new());
        };
        // A helper that nobody follows any more was released in the meantime.
        let helpers = helpers(self.folder()).context("read the helpers")?.into_iter();
        let helpers: HashSet<_> =
            helpers.filter_map(|session| SessionFiles::new(self.folder(), &session).start().ok()?.terminal).collect();
        let relations = terminals.iter().filter_map(found);
        Ok(relations.filter(|relation| relation.owner.is_some() || helpers.contains(&relation.terminal)).collect())
    }

    /// Returns the chat in the terminal if this is news.
    fn learn(&self, relation: &Relation) -> Result<Option<Knock>> {
        let Some((session, start)) = session_in(self.folder(), &relation.terminal) else {
            return Ok(None);
        };
        let files = SessionFiles::new(self.folder(), &session);
        let owner = relation.owner.as_deref().unwrap_or_default();
        let has_new_owner = files.owner().unwrap_or_default() != owner || files.owner_chat() != relation.owner_chat;
        if has_new_owner {
            // An agent that starts a chat writes its owner first.
            if files.owner().is_none() {
                files.mark_claimed().context("mark the claimed chat")?;
            }
            files.write_owner_chat(relation.owner_chat.as_ref()).context("write the chat of the owner")?;
            files.write_owner(owner).context("write the owner of the helper")?;
        }
        let has_new_talk = self.set_with_user(&relation.terminal, relation.with_user);
        Ok((has_new_owner || has_new_talk).then(|| Knock::new(&session, &start)))
    }
}

/// The relation in an event.
fn told(message: &Value) -> Option<Relation> {
    let event = &message["params"];
    if message["method"] != "event" || event["type"] != "follow" {
        return None;
    }
    let data = &event["data"];
    Some(Relation {
        terminal: event["terminal"].as_str()?.to_owned(),
        owner: data["parent"].as_str().filter(|_| data["followed"] == true).map(str::to_owned),
        owner_chat: serde_json::from_value(data["owner_chat"].clone()).unwrap_or_default(),
        with_user: data["with_user"] == true,
    })
}

/// All terminals: the first line has them, and the core sends them again after a listener that was too slow.
fn known(message: &Value) -> Option<&Vec<Value>> {
    let snapshot = if message["method"] == "missed" { &message["params"] } else { message };
    snapshot["terminals"].as_array()
}

fn found(terminal: &Value) -> Option<Relation> {
    let following = &terminal["following"];
    Some(Relation {
        terminal: terminal["address"].as_str()?.to_owned(),
        owner: terminal["parent"].as_str().filter(|_| following.is_object()).map(str::to_owned),
        owner_chat: serde_json::from_value(following["owner_chat"].clone()).unwrap_or_default(),
        with_user: following["with_user"] == true,
    })
}
