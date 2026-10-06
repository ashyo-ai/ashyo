use std::time::{Duration, Instant};

use log::{error, info};

use crate::chat;
use crate::report::Chain;

use super::{Result, Runtime, Shared, StreamEvent};

pub(super) const MERGE_DELAY: Duration = Duration::from_secs(5);

impl Runtime {
    pub fn merging(&self) -> Vec<String> {
        self.lock().merging.clone()
    }

    pub(super) fn start_merge(&self, shared: &mut Shared, id: &str) {
        if shared.merging.iter().any(|merging| merging == id) {
            return;
        }
        let chat_id = id.to_owned();
        let merged = id.to_owned();
        self.spawn_worker(
            "merge",
            move |runtime| runtime.merge(&chat_id),
            move |runtime, done| {
                match done {
                    Some(Ok(())) => {}
                    Some(Err(failure)) => error!("Could not merge chat {merged}'s journal: {}", Chain(&failure)),
                    None => {}
                }
                let mut shared = runtime.lock();
                shared.merging.retain(|merging| *merging != merged);
                shared.publish(StreamEvent::Merged { chat_id: merged });
            },
        );
        shared.merging.push(id.to_owned());
    }

    fn merge(&self, id: &str) -> Result<()> {
        let dir = self.paths.chats_dir.join(id);
        loop {
            let length = {
                let _shared = self.lock();
                if dir.is_dir() { chat::journal_length(&dir)? } else { 0 }
            };
            if length > 0 {
                let started = Instant::now();
                let merged = chat::merge_journal(&dir, length)?;
                let _shared = self.lock();
                if dir.is_dir() {
                    chat::commit_merge(&dir, &merged, length)?;
                    info!("Merged {length} bytes of chat {id}'s journal in {:?}", started.elapsed());
                } else {
                    chat::discard_merge(&merged);
                }
            }
            let mut shared = self.lock();
            let empty = !dir.is_dir() || chat::journal_length(&dir)? == 0;
            if empty {
                shared.journals.remove(id);
            }
            if empty || shared.registered_chats.contains_key(id) {
                shared.merging.retain(|merging| merging != id);
                return Ok(());
            }
        }
    }

    pub(super) fn merge_journals(&self) {
        let mut shared = self.lock();
        for id in shared.due_merges(Instant::now()) {
            self.start_merge(&mut shared, &id);
        }
    }
}

impl Shared {
    pub(super) fn due_merges(&self, now: Instant) -> Vec<String> {
        (self.journals.iter())
            .filter(|(id, changed)| {
                now.saturating_duration_since(**changed) >= MERGE_DELAY
                    && self.registered_chats.get(*id).is_some_and(|chat| !chat.streaming)
            })
            .map(|(id, _)| id.clone())
            .collect()
    }
}
