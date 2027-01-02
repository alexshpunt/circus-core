//! The home of a chat: the computer whose list of chats has it. Its tasks, its memory and the history of all chats are there.
//! An agent can work on another machine, and then the host there asks the home over the core.

use std::{
    fmt::{self, Debug, Formatter},
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{
    connection::{Asked as Message, Recalled},
    instructions::Instructions,
    keeper::Keepers,
    list::Chat,
    waiting::waiting,
};

/// Gives the text that an agent gets after a compaction.
pub const TASK_AGAIN: &str = "/tasks/again";
/// Gives the records that help with a message.
pub const RECALL: &str = "/memory/recall";

/// What an agent can ask about its work. The host answers it also for an agent on another machine, and nothing else.
const OF_AGENTS: [&str; 34] = [
    "/todo",
    "/tasks/own",
    "/tasks/read",
    "/tasks/find",
    "/tasks/new",
    "/tasks/edit",
    "/tasks/edit-all",
    "/tasks/milestones",
    "/tasks/milestones/read",
    "/tasks/milestones/new",
    "/tasks/milestones/edit",
    "/tasks/milestones/remove",
    "/tasks/note",
    "/tasks/take",
    "/tasks/leave",
    "/tasks/end",
    "/tasks/import",
    "/tasks/restore",
    "/tasks/copy",
    TASK_AGAIN,
    "/memory/list",
    "/memory/search",
    "/memory/show",
    "/memory/add",
    "/memory/correct",
    "/memory/delete",
    "/memory/undo",
    "/memory/catalog",
    "/memory/import",
    "/memory/export",
    RECALL,
    "/history/search",
    "/history/show",
    "/history/prompt",
];

pub fn is_of_agents(path: &str) -> bool {
    OF_AGENTS.contains(&path)
}

/// Where a chat of this machine belongs, as far as the lists tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Belongs {
    /// It is in the list of this computer.
    Here,
    /// It was in the list that another computer brought with its instructions, or an agent there is its owner.
    Elsewhere,
    Unknown,
}

pub struct Home {
    instructions: Arc<Instructions>,
    keepers: Keepers,
}

/// What the home answered.
#[derive(Debug, Deserialize)]
pub struct Answer {
    /// The status of HTTP.
    pub status: u16,
    pub text: String,
}

impl Answer {
    fn read<T: DeserializeOwned>(self) -> Result<T> {
        if self.status != 200 {
            bail!("{}", self.text);
        }
        serde_json::from_str(&self.text).context("read the answer of the home")
    }
}

/// The answer of the core.
#[derive(Deserialize)]
struct Asked {
    answer: Option<Answer>,
    computers: Vec<Computer>,
}

/// One that does not have the chat.
#[derive(Deserialize)]
struct Computer {
    name: String,
    problem: Option<String>,
}

impl Debug for Home {
    fn fmt(&self, formatter: &mut Formatter) -> fmt::Result {
        formatter.write_str("Home")
    }
}

impl Home {
    pub fn new(instructions: Arc<Instructions>, keepers: Keepers) -> Self {
        Self { instructions, keepers }
    }

    pub fn keepers(&self) -> &Keepers {
        &self.keepers
    }

    /// Nothing if this machine is the home of the chat. An error if the home is another computer that does not answer: what
    /// this machine knows would be wrong then.
    pub async fn ask(&self, chat: &Chat, path: &str, body: &Value) -> Result<Option<Answer>> {
        let (instructions, own) = (self.instructions.clone(), chat.clone());
        let (chats, belongs) = waiting(move || instructions.belongs(&own)).await?;
        if belongs == Belongs::Here {
            return Ok(None);
        }
        let asked = self.keepers.ask_computers(&json!({ "chats": chats, "path": path, "body": body })).await;
        let computers = match asked.and_then(|asked| Ok(serde_json::from_value::<Asked>(asked)?)) {
            Ok(Asked { answer: Some(answer), .. }) => return Ok(Some(answer)),
            _ if belongs == Belongs::Unknown => return Ok(None),
            Ok(Asked { computers, .. }) => computers,
            Err(error) => return Err(error.context("The computer that has this chat was not asked")),
        };
        let problems: Vec<_> = computers
            .iter()
            .filter_map(|Computer { name, problem }| Some(format!("{name} {}", problem.as_ref()?)))
            .collect();
        if problems.is_empty() {
            bail!(
                "No computer has this chat in its list any more, so its tasks, memory and history are not known here"
            );
        }
        bail!("The computer that has this chat does not answer. {}", problems.join(". "))
    }

    /// The task and the steps for the agent after a compaction. Nothing if it has none.
    pub async fn task_again(&self, chat: &Chat) -> Result<Option<String>> {
        let answer = self.ask(chat, TASK_AGAIN, &json!({})).await?;
        Ok(answer.map(Answer::read::<Option<String>>).transpose()?.flatten())
    }

    /// The records that help with the message. Nothing if none does.
    pub async fn recall(&self, Message { chat, message, reply }: &Message) -> Result<Option<Recalled>> {
        let answer = self.ask(chat, RECALL, &json!({ "message": message, "reply": reply })).await?;
        Ok(answer.map(Answer::read::<Option<Recalled>>).transpose()?.flatten())
    }

    pub fn is_elsewhere(&self, chat: &Chat) -> Result<bool> {
        Ok(self.instructions.belongs(chat)?.1 == Belongs::Elsewhere)
    }
}
