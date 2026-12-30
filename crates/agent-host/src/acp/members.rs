//! The running processes of one agent and their sessions.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};

use super::member::Member;

#[derive(Default)]
pub struct Members(Mutex<Running>);

#[derive(Default)]
struct Running {
    all: Vec<Arc<Member>>,
    /// A process has one session of the user, and it can have sessions of subagents.
    sessions: HashMap<String, Arc<Member>>,
}

impl Members {
    pub fn add(&self, member: &Arc<Member>) {
        self.running().all.push(member.clone());
    }

    /// Lets the messages to the session find its process. A new process can come before the old one is removed.
    pub fn learn_session(&self, session: &str, member: &Arc<Member>) {
        let mut running = self.running();
        let known = running.sessions.get(session);
        if !known.is_some_and(|known| known.is_alive()) {
            running.sessions.insert(session.to_owned(), member.clone());
        }
    }

    pub fn of_session(&self, session: &str) -> Option<Arc<Member>> {
        let member = self.running().sessions.get(session).cloned();
        member.filter(|member| member.is_alive())
    }

    /// The newest process with an open session.
    pub fn newest_open(&self) -> Option<Arc<Member>> {
        self.all().into_iter().rev().find(|member| member.is_alive() && member.is_open())
    }

    pub fn all(&self) -> Vec<Arc<Member>> {
        self.running().all.clone()
    }

    pub fn remove(&self, gone: &Arc<Member>) {
        let mut running = self.running();
        running.all.retain(|member| !Arc::ptr_eq(member, gone));
        running.sessions.retain(|_, member| !Arc::ptr_eq(member, gone));
    }

    fn running(&self) -> MutexGuard<'_, Running> {
        self.0.lock().expect("no code panics while it holds the processes")
    }
}
