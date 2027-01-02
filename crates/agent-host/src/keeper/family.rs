//! A helper with all helpers under it. They end together.

use anyhow::{Context, Result};

use super::{Keepers, Knock, files::helpers};
use crate::list::Chat;

/// A chat in the family of a helper.
pub struct Member {
    pub chat: Knock,
    pub terminal: String,
    /// The terminal of the agent that it works for.
    pub owner: Option<String>,
    /// The user wrote to it.
    pub with_user: bool,
    /// No agent started it.
    pub is_claimed: bool,
}

impl Keepers {
    /// The chat in this terminal, then all helpers under it. A helper always comes after its owner. Empty if the
    /// terminal has no chat.
    pub async fn family(&self, terminal: &str) -> Result<Vec<Member>> {
        self.relations_known().await?;
        let mut family: Vec<_> = self.session_in(terminal).and_then(|chat| self.member(chat)).into_iter().collect();
        if family.is_empty() {
            return Ok(family);
        }
        let sessions = helpers(self.folder()).context("read the helpers")?.into_iter();
        let mut others: Vec<_> = sessions
            .filter_map(|session| {
                let start = self.files(&session).start().ok()?;
                let member = self.member(Knock::new(&session, &start))?;
                // The core can give an old address to another chat.
                let owner = self.session_in(member.owner.as_deref()?)?;
                Some((owner.session, member))
            })
            .collect();
        let mut next = 0;
        while let Some(owner) = family.get(next).map(|member| member.chat.session.clone()) {
            let (under, rest): (Vec<_>, Vec<_>) = others.into_iter().partition(|(of, _)| *of == owner);
            others = rest;
            family.extend(under.into_iter().map(|(_, member)| member));
            next += 1;
        }
        Ok(family)
    }

    fn member(&self, chat: Knock) -> Option<Member> {
        let files = self.files(&chat.session);
        let terminal = files.start().ok()?.terminal?;
        Some(Member {
            owner: files.owner().filter(|owner| !owner.is_empty()),
            with_user: self.talks_with_user(&terminal),
            is_claimed: files.is_claimed(),
            terminal,
            chat,
        })
    }

    /// Whether the agent said something that no host settled yet. An agent that sleeps or ended has nothing.
    pub fn has_unread(&self, session: &str) -> bool {
        self.files(session).transcript().metadata().is_ok_and(|file| file.len() > 0)
    }

    /// The agent of `next` goes on with the work of the one of `session`: it gets the helpers and the programs in the
    /// background, and the owner.
    pub async fn hand_over(&self, session: &str, next: &str) -> Result<()> {
        let (Some(terminal), Some(to)) = (self.address_of(session), self.address_of(next)) else {
            return Ok(());
        };
        let (files, new) = (self.files(session), self.files(next));
        // Otherwise the host takes the next agent for a chat that its owner did not start.
        if !files.is_claimed()
            && new.owner().is_none()
            && let Some(owner) = files.owner().filter(|owner| !owner.is_empty())
        {
            new.write_owner_chat(files.owner_chat().as_ref())?;
            new.write_owner(&owner).context("write the owner of the helper")?;
        }
        for machine in files.machines() {
            self.add_machine(next, &machine)?;
        }
        let chat = Chat { agent: new.start().context("read the next agent")?.program.agent, session: next.to_owned() };
        self.core.hand_over(&terminal, &to, &chat).await.context("give the helpers to the next agent")
    }

    /// Ends the terminal of the chat for its owner. The core also ends one that sleeps.
    pub async fn end_for(&self, owner: &str, member: &Member) -> Result<()> {
        // Another command can have ended it meanwhile.
        let Ok(start) = self.files(&member.chat.session).start() else {
            return Ok(());
        };
        self.core.kill_for(owner, &member.terminal, &start.label).await
    }

    /// Removes what the chat left, also after a kill of its keeper.
    pub async fn forget(&self, session: &str) -> Result<()> {
        self.close(session).await?;
        self.files(session).remove_transcript().context("remove what the agent said")
    }
}
