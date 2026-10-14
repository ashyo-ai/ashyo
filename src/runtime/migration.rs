use std::path::{Path, PathBuf};
use std::thread;
use std::time::Instant;

use log::info;

use crate::chat;

use super::{Error, PASS_INTERVAL, Result, Runtime, catalog};

struct Migrating<'a> {
    runtime: &'a Runtime,
    id: &'a str,
}

impl Drop for Migrating<'_> {
    fn drop(&mut self) {
        self.runtime.lock().migrating.retain(|migrating| migrating != self.id);
    }
}

impl Runtime {
    pub(super) fn migrate_chat(&self, id: &str) -> Result<(PathBuf, String)> {
        self.migrate(id, false)
    }

    pub(super) fn migrate_owned(&self, id: &str) -> Result<(PathBuf, String)> {
        self.migrate(id, true)
    }

    fn migrate(&self, id: &str, owned: bool) -> Result<(PathBuf, String)> {
        let id = self.lock().resolve(id);
        let (path, version) = self.located(&id)?;
        if version >= self.steps.len() {
            return Ok((chat::migrate(&path, version, self.steps, |_| {})?, id));
        }
        loop {
            let mut shared = self.lock();
            let busy = if owned { shared.migrating.contains(&id) } else { shared.closing(&id) };
            if !busy && !shared.streams() {
                shared.migrating.push(id.clone());
                break;
            }
            drop(shared);
            thread::sleep(PASS_INTERVAL);
        }
        let _migrating = Migrating { runtime: self, id: &id };
        let current = self.lock().resolve(&id);
        if current != id {
            return Ok((self.located(&current)?.0, current));
        }
        let (path, version) = self.located(&id)?;
        let started = Instant::now();
        let migrated = chat::migrate(&path, version, self.steps, |moved| self.moved(&id, moved))?;
        if version < self.steps.len() {
            info!(
                "Migrated chat {id} from format version {version} to {} in {:?}",
                self.steps.len(),
                started.elapsed()
            );
        }
        let current = self.lock().resolve(&id);
        Ok((migrated, current))
    }

    fn moved(&self, id: &str, path: &Path) {
        let listed = chat::listing(path).ok();
        let mut shared = self.lock();
        let previous = shared.catalog.remove(id);
        let Some(meta) = listed else {
            if let Some(mut entry) = previous {
                entry.path = path.to_owned();
                shared.catalog.insert(id.to_owned(), entry);
            }
            return;
        };
        if meta.id != id {
            info!("Chat {id} has the id {} from now on", meta.id);
            shared.aliases.insert(id.to_owned(), meta.id.clone());
        }
        shared.unswept.insert(meta.id.clone());
        shared.catalog.insert(meta.id.clone(), catalog::entry_at(meta, path.to_owned(), catalog::stamp(path)));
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
