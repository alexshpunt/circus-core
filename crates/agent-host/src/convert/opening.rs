//! Two requests at once must not open the same session twice.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use tokio::sync::OwnedMutexGuard;

/// A lock for each session. One session can need seconds to open, and the others do not wait for it.
#[derive(Default)]
pub struct OpeningLocks(Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>);

impl OpeningLocks {
    pub async fn lock(&self, session: &str) -> OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.0.lock().expect("no code panics while it holds the locks");
            locks.entry(session.to_owned()).or_default().clone()
        };
        lock.lock_owned().await
    }
}
