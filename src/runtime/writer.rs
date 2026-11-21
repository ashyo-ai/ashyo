use std::sync::PoisonError;
use std::time::{Duration, Instant};

use log::{error, info};

use crate::chat::{Chat, Commit, Store};
use crate::report::Chain;

use super::{Error, Runtime, StreamEvent, catalog};

pub(super) const WRITE_INTERVAL: Duration = Duration::from_secs(3);

impl Runtime {
    pub(super) fn write_due(&self, now: Instant) {
        {
            let mut shared = self.lock();
            if now < shared.next_write {
                return;
            }
            while shared.next_write <= now {
                shared.next_write += WRITE_INTERVAL;
            }
        }
        self.flush();
    }

    pub fn start_flush(&self) {
        self.spawn_worker("flush", Runtime::flush_last, |runtime, failures| {
            let failures = failures.unwrap_or_else(|error| vec![error.to_string()]);
            runtime.lock().publish(StreamEvent::Flushed { failures });
        });
    }

    pub fn flush_last(&self) -> Vec<String> {
        let unforked = std::mem::take(&mut self.state.wait_while(|shared| !shared.forks.is_empty()).unforked);
        unforked.into_iter().map(|(_, failure)| failure).chain(self.flush()).collect()
    }

    pub fn forget_fork_failure(&self, id: &str) {
        self.lock().unforked.retain(|(fork, _)| fork != id);
    }

    pub fn flush(&self) -> Vec<String> {
        let _writer = self.state.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let (commits, cleanups) = {
            let mut guard = self.lock();
            let shared = &mut *guard;
            if shared.streams() {
                return Vec::new();
            }
            let unsaved = shared.open_chats.values().filter(|chat| chat.unsaved());
            let mut names: Vec<(String, String)> = (unsaved.chain(shared.closed.values()))
                .map(|chat| (chat.id.clone(), Runtime::chat_name(shared, chat)))
                .collect();
            names.sort_unstable();
            let commits: Vec<(Store, Commit)> = (names.into_iter())
                .filter_map(|(id, name)| {
                    let chat = shared.open_chats.get_mut(&id).or(shared.closed.get_mut(&id))?;
                    let store = self.store(&name);
                    let commit = chat.take_commit(&store);
                    Some((store, commit))
                })
                .collect();
            shared.writing.extend(commits.iter().map(|(_, commit)| commit.meta.id.clone()));
            (commits, std::mem::take(&mut shared.cleanups))
        };
        let mut failures = Vec::new();
        let mut cleanups = cleanups;
        let mut commits = commits.into_iter();
        while let Some((store, commit)) = commits.next() {
            if self.lock().streams() {
                let mut guard = self.lock();
                let shared = &mut *guard;
                for (_, commit) in std::iter::once((store, commit)).chain(commits.by_ref()) {
                    let id = commit.meta.id.clone();
                    shared.writing.retain(|writing| *writing != id);
                    if let Some(chat) = shared.open_chats.get_mut(&id).or(shared.closed.get_mut(&id)) {
                        chat.restore_commit(commit);
                    }
                }
                self.state.settled.notify_all();
                shared.sweeping.retain(|id| !cleanups.contains(id));
                shared.cleanups.extend(cleanups);
                return failures;
            }
            failures.extend(self.write_commit(&store, commit, &mut cleanups));
        }
        let swept = self.sweep_written(&cleanups);
        let mut shared = self.lock();
        shared.sweeping.retain(|id| !cleanups.contains(id));
        shared.cleanups.extend(cleanups[swept..].iter().cloned());
        self.state.settled.notify_all();
        failures
    }

    fn write_commit(&self, store: &Store, commit: Commit, cleanups: &mut Vec<String>) -> Option<String> {
        let id = commit.meta.id.clone();
        let written = store.commit(&commit);
        let stamp = store.stamp();
        let mut guard = self.lock();
        let shared = &mut *guard;
        shared.writing.retain(|writing| *writing != id);
        match written {
            Ok(orphaning) => {
                info!("Saved chat {id}");
                shared.failing.remove(&id);
                shared.unswept.insert(id.clone());
                if orphaning {
                    shared.orphaned.insert(id.clone());
                }
                if let Some(chat) = shared.open_chats.get_mut(&id).or(shared.closed.get_mut(&id)) {
                    chat.land_commit(&commit);
                }
                shared.catalog.insert(id.clone(), catalog::entry_at(&*self.storage, commit.meta, store.name(), stamp));
                if shared.closed.get(&id).is_some_and(|chat| !chat.unwritten()) {
                    shared.closed.remove(&id);
                    shared.sweeping.push(id.clone());
                    cleanups.push(id);
                    shared.publish(StreamEvent::Saved);
                }
                None
            }
            Err(failure) => {
                let chat = catalog::display_name(&commit.meta);
                if let Some(open) = shared.open_chats.get_mut(&id).or(shared.closed.get_mut(&id)) {
                    Chat::restore_commit(open, commit);
                }
                let first = shared.failing.insert(id.clone());
                if first {
                    error!("Could not save chat {id}: {}", Chain(&failure));
                }
                let error = Error::NotSaved { chat, source: Box::new(failure.into()) };
                let text = error.to_string();
                if first {
                    shared.publish(StreamEvent::WriteFailed { chat_id: id, error });
                }
                Some(text)
            }
        }
    }

    pub(super) fn sweep_open_chats(&self) {
        let _writer = self.state.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let open: Vec<String> = self.lock().open_chats.keys().cloned().collect();
        self.sweep_written(&open);
        self.state.settled.notify_all();
    }

    fn sweep_written(&self, ids: &[String]) -> usize {
        for (index, id) in ids.iter().enumerate() {
            let (name, scan) = {
                let mut shared = self.lock();
                if shared.streams() {
                    return index;
                }
                if shared.writing.contains(id) {
                    shared.cleanups.push(id.clone());
                    continue;
                }
                let loading = shared.loading.contains(id)
                    || shared.open_chats.get(id).is_some_and(|chat| chat.unloaded.is_some());
                if loading || !shared.unswept.remove(id) {
                    continue;
                }
                shared.sweeping.push(id.clone());
                (shared.catalog.get(id).map(|entry| entry.name.clone()), shared.orphaned.remove(id))
            };
            let swept = match name.map(|name| self.store(&name)).filter(Store::stored) {
                Some(store) if scan => store.sweep(id),
                Some(store) => store.vacuum(),
                None => Ok(()),
            };
            let failed = swept.is_err();
            if let Err(failure) = swept {
                error!("Could not sweep the context store of chat {id}: {}", Chain(&failure));
            }
            let mut shared = self.lock();
            if failed && scan {
                shared.orphaned.insert(id.clone());
            }
            shared.sweeping.retain(|sweeping| sweeping != id);
        }
        ids.len()
    }
}
