use std::path::{Path, PathBuf};
use std::thread;
use std::time::Instant;

use log::info;

use crate::chat;

use super::{Error, PASS_INTERVAL, Result, Runtime, Shared};

struct Migrating<'a> {
    runtime: &'a Runtime,
    id: &'a str,
}

impl Drop for Migrating<'_> {
    fn drop(&mut self) {
        self.runtime.lock().migrating.retain(|migrating| migrating != self.id);
    }
}

impl Shared {
    fn streams(&self) -> bool {
        self.registered_chats.values().chain(&self.temporary_chat).any(|chat| chat.streaming)
    }
}

impl Runtime {
    pub(super) fn migrate_chat(&self, id: &str) -> Result<PathBuf> {
        let (path, version) = self.located(id)?;
        if version >= self.steps.len() {
            return Ok(chat::migrate(&path, version, self.steps, |_| {})?);
        }
        loop {
            let mut shared = self.lock();
            if !shared.closing(id) && !shared.streams() {
                shared.migrating.push(id.to_owned());
                break;
            }
            drop(shared);
            thread::sleep(PASS_INTERVAL);
        }
        let _migrating = Migrating { runtime: self, id };
        let (path, version) = self.located(id)?;
        let started = Instant::now();
        let moved = |moved: &Path| {
            if let Some(entry) = self.lock().catalog.get_mut(id) {
                entry.path = moved.to_owned();
            }
        };
        let migrated = chat::migrate(&path, version, self.steps, moved)?;
        if version < self.steps.len() {
            info!(
                "Migrated chat {id} from format version {version} to {} in {:?}",
                self.steps.len(),
                started.elapsed()
            );
        }
        Ok(migrated)
    }

    fn located(&self, id: &str) -> Result<(PathBuf, usize)> {
        let path = self.lock().catalog.get(id).map(|entry| entry.path.clone());
        let path = path.unwrap_or_else(|| self.paths.chats_dir.join(id));
        match chat::version(&path) {
            Err(chat::Error::NotAChat { .. }) => Err(Error::ChatNotFound),
            version => Ok((path, version?)),
        }
    }
}
