use std::path::PathBuf;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use log::{error, info};

use crate::chat::{Chat, Commit, State, Store};
use crate::report::Chain;

use super::{Error, Runtime, StreamEvent, catalog};

pub(super) const WRITE_INTERVAL: Duration = Duration::from_secs(3);

pub(super) type Apply = Arc<dyn Fn(&mut State) -> bool + Send + Sync>;

#[derive(Clone)]
pub(super) struct Rewrite {
    pub(super) id: String,
    pub(super) label: String,
    pub(super) noun: String,
    pub(super) name: String,
    pub(super) apply: Apply,
    pub(super) failed: bool,
}

impl Rewrite {
    pub(super) fn same(&self, other: &Rewrite) -> bool {
        self.id == other.id && Arc::ptr_eq(&self.apply, &other.apply)
    }
}

impl Runtime {
    pub(super) fn write_due(&self) {
        {
            let mut shared = self.lock();
            let now = Instant::now();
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
        self.spawn_worker(
            "flush",
            |runtime| runtime.flush(),
            |runtime, failures| {
                let failures = failures.unwrap_or_else(|| vec![Error::Panicked("flush").to_string()]);
                runtime.lock().publish(StreamEvent::Flushed { failures });
            },
        );
    }

    pub fn flush(&self) -> Vec<String> {
        let _writer = self.state.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let (commits, rewrites, cleanups) = {
            let mut guard = self.lock();
            let shared = &mut *guard;
            if shared.streams() {
                return Vec::new();
            }
            let mut paths: Vec<(String, PathBuf)> = (shared.registered_chats.values().filter(|chat| chat.unsaved()))
                .chain(shared.closed.values())
                .map(|chat| (chat.id.clone(), self.chat_path(shared, chat)))
                .collect();
            paths.sort_unstable();
            let commits: Vec<(Store, Commit)> = (paths.into_iter())
                .filter_map(|(id, path)| {
                    let chat = shared.registered_chats.get_mut(&id).or(shared.closed.get_mut(&id))?;
                    let store = Store::new(path);
                    let commit = chat.take_commit(&store);
                    Some((store, commit))
                })
                .collect();
            shared.writing.extend(commits.iter().map(|(_, commit)| commit.meta.id.clone()));
            let rewrites: Vec<Rewrite> = shared.rewrites.to_vec();
            (commits, rewrites, std::mem::take(&mut shared.cleanups))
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
                    if let Some(chat) = shared.registered_chats.get_mut(&id).or(shared.closed.get_mut(&id)) {
                        chat.restore_commit(commit);
                    }
                }
                shared.cleanups.extend(cleanups);
                return failures;
            }
            failures.extend(self.write_commit(&store, commit, &mut cleanups));
        }
        for rewrite in rewrites {
            if self.lock().streams() {
                break;
            }
            failures.extend(self.write_rewrite(&rewrite));
        }
        let swept = self.sweep_written(&cleanups);
        self.lock().cleanups.extend(cleanups[swept..].iter().cloned());
        failures
    }

    fn write_commit(&self, store: &Store, commit: Commit, cleanups: &mut Vec<String>) -> Option<String> {
        let id = commit.meta.id.clone();
        let written = store.commit(&commit);
        let stamp = catalog::stamp(store.path());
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
                if let Some(chat) = shared.registered_chats.get_mut(&id).or(shared.closed.get_mut(&id)) {
                    chat.land_commit(&commit);
                }
                shared.catalog.insert(id.clone(), catalog::entry_at(commit.meta, store.path().to_owned(), stamp));
                if shared.closed.get(&id).is_some_and(|chat| !chat.unwritten()) {
                    shared.closed.remove(&id);
                    cleanups.push(id.clone());
                    shared.publish(StreamEvent::Saved { chat_id: id });
                }
                None
            }
            Err(failure) => {
                let chat = catalog::display_name(&commit.meta);
                if let Some(open) = shared.registered_chats.get_mut(&id).or(shared.closed.get_mut(&id)) {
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

    fn write_rewrite(&self, rewrite: &Rewrite) -> Option<String> {
        let store = {
            let mut shared = self.lock();
            let listed = shared.catalog.get(&rewrite.id).map(|entry| entry.path.clone());
            let Some(path) = listed.filter(|path| path.exists()) else {
                shared.rewrites.retain(|pending| !pending.same(rewrite));
                return None;
            };
            let queued = shared.rewrites.iter().any(|pending| pending.same(rewrite));
            if !queued || shared.loading.contains(&rewrite.id) || shared.writing.contains(&rewrite.id) {
                return None;
            }
            shared.writing.push(rewrite.id.clone());
            Store::new(path)
        };
        let rewritten = store.rewrite_state(|state| (rewrite.apply)(state));
        let stamp = rewritten.as_ref().is_ok_and(Option::is_some).then(|| catalog::stamp(store.path()));
        let mut shared = self.lock();
        shared.writing.retain(|writing| *writing != rewrite.id);
        match rewritten {
            Ok(listed) => {
                shared.rewrites.retain(|pending| !pending.same(rewrite));
                if let (Some(meta), Some(stamp)) = (listed, stamp) {
                    shared.catalog.insert(meta.id.clone(), catalog::entry_at(meta, store.path().to_owned(), stamp));
                }
                shared.publish(StreamEvent::Saved { chat_id: rewrite.id.clone() });
                None
            }
            Err(failure) => {
                let Rewrite { id, label, noun, name, .. } = rewrite;
                if !rewrite.failed {
                    error!("Chat {id} still names the old {noun} {name:?}: {}", Chain(&failure));
                }
                let error = Error::StillNamed {
                    chat: label.clone(),
                    noun: noun.clone(),
                    name: name.clone(),
                    source: Box::new(failure.into()),
                };
                let text = error.to_string();
                for pending in shared.rewrites.iter_mut().filter(|pending| pending.same(rewrite)) {
                    pending.failed = true;
                }
                if !rewrite.failed {
                    shared.publish(StreamEvent::WriteFailed { chat_id: id.clone(), error });
                }
                Some(text)
            }
        }
    }

    pub(super) fn sweep_open_chats(&self) {
        let _writer = self.state.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let open: Vec<String> = self.lock().registered_chats.keys().cloned().collect();
        self.sweep_written(&open);
    }

    fn sweep_written(&self, ids: &[String]) -> usize {
        for (index, id) in ids.iter().enumerate() {
            let (path, scan) = {
                let mut shared = self.lock();
                if shared.streams() {
                    return index;
                }
                if shared.writing.contains(id) {
                    shared.cleanups.push(id.clone());
                    continue;
                }
                let loading = shared.registered_chats.get(id).is_some_and(|chat| chat.unloaded.is_some());
                if loading || !shared.unswept.remove(id) {
                    continue;
                }
                shared.sweeping.push(id.clone());
                (shared.catalog.get(id).map(|entry| entry.path.clone()), shared.orphaned.remove(id))
            };
            let swept = match path.filter(|path| path.is_file()).map(Store::new) {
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
