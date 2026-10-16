use std::collections::{HashMap, HashSet};
use std::mem;
use std::path::Path;
use std::sync::Arc;

use super::{Chat, Meta, Result, State, Timestamp, Turn};
use crate::context::Snapshot;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Unsaved {
    changed: HashSet<String>,
    appended: HashSet<String>,
    removed: Vec<String>,
    bare: Vec<String>,
    records: Vec<String>,
    copies: HashMap<String, String>,
    state: bool,
    fresh: bool,
    held: Option<Turn>,
    landing: Vec<String>,
}

impl Unsaved {
    pub(super) fn fresh() -> Unsaved {
        Unsaved { fresh: true, ..Unsaved::default() }
    }

    pub(super) fn change(&mut self, id: &str) {
        if !self.changed.contains(id) {
            self.changed.insert(id.to_owned());
        }
    }

    pub(super) fn append(&mut self, id: &str) {
        self.appended.insert(id.to_owned());
    }

    pub(super) fn remove(&mut self, id: &str) {
        self.changed.remove(id);
        if !self.appended.remove(id) {
            self.removed.push(id.to_owned());
        }
    }

    pub(super) fn remove_if_bare(&mut self, id: String) {
        self.bare.push(id);
    }

    pub(super) fn bare(&self) -> &[String] {
        &self.bare
    }

    pub(super) fn touched(&self) -> impl Iterator<Item = &String> {
        self.changed.iter().chain(&self.appended)
    }

    pub(super) fn removed(&self) -> &[String] {
        &self.removed
    }

    pub(super) fn is_changed(&self, id: &str) -> bool {
        self.changed.contains(id)
    }

    pub(super) fn is_appended(&self, id: &str) -> bool {
        self.appended.contains(id)
    }

    pub(super) fn held(&self) -> Option<&Turn> {
        self.held.as_ref()
    }

    pub(super) fn copies(&self) -> &HashMap<String, String> {
        &self.copies
    }

    pub(crate) fn change_state(&mut self) {
        self.state = true;
    }

    pub(crate) fn change_state_unless_fresh(&mut self) {
        self.state |= !self.fresh;
    }

    pub(crate) fn record(&mut self, message_id: &str) {
        if !self.records.iter().any(|id| id == message_id) {
            self.records.push(message_id.to_owned());
        }
    }

    pub(crate) fn holds_record(&self, message_id: &str) -> bool {
        self.records.iter().chain(&self.landing).any(|id| id == message_id)
    }

    pub(super) fn copy(&mut self, copy: &str, original: &str) {
        if self.holds_record(original) {
            self.records.push(copy.to_owned());
        }
        let origin = self.copies.get(original).map_or(original, String::as_str).to_owned();
        self.copies.insert(copy.to_owned(), origin);
    }

    fn is_empty(&self) -> bool {
        self.changed.is_empty()
            && self.appended.is_empty()
            && self.removed.is_empty()
            && self.bare.is_empty()
            && self.records.is_empty()
            && self.copies.is_empty()
            && !self.state
    }

    fn take(&mut self) -> Unsaved {
        let held = self.held.take();
        let taken = mem::take(self);
        self.held = held;
        self.landing.clone_from(&taken.records);
        taken
    }

    fn landed(&mut self, written: &Unsaved) {
        self.landing.retain(|id| !written.records.contains(id));
    }

    fn restore(&mut self, failed: Unsaved) {
        self.landed(&failed);
        for origin in self.copies.values_mut() {
            if let Some(root) = failed.copies.get(origin) {
                origin.clone_from(root);
            }
        }
        self.changed.extend(failed.changed);
        self.appended.extend(failed.appended);
        self.removed.splice(0..0, failed.removed);
        self.bare.splice(0..0, failed.bare);
        for id in failed.records {
            self.record(&id);
        }
        self.copies.extend(failed.copies);
        self.state |= failed.state;
        self.fresh |= failed.fresh;
    }
}

#[derive(Debug)]
pub(crate) struct Commit {
    pub(crate) meta: Meta,
    pub(crate) state: State,
    pub(crate) turns: Arc<Vec<Turn>>,
    pub(crate) unsaved: Unsaved,
    pub(crate) records: Vec<(String, String, String, Arc<Snapshot>)>,
    saved_before: Option<Timestamp>,
}

impl Chat {
    pub fn unwritten(&self) -> bool {
        self.unsaved.fresh || self.unsaved()
    }

    pub fn unsaved(&self) -> bool {
        !self.unsaved.is_empty() || self.time_modified.is_some_and(|modified| self.time_saved < Some(modified))
    }

    pub(crate) fn hold(&mut self, id: &str) -> Result<()> {
        self.unsaved.held = Some(self.find_turn(id)?.clone());
        Ok(())
    }

    pub(crate) fn untouched(&self, message_id: &str) -> bool {
        let held =
            self.unsaved.held.as_ref().and_then(|before| before.alternates.iter().find(|m| m.id() == message_id));
        held.is_some_and(|before| self.find_message(message_id).is_ok_and(|now| now == before))
    }

    pub(crate) fn release(&mut self) {
        if let Some(before) = self.unsaved.held.take()
            && self.find_turn(&before.id).is_ok_and(|turn| *turn != before)
        {
            self.unsaved.change(&before.id);
        }
    }

    pub(super) fn standing(&self, id: &str) -> Result<&Turn> {
        match &self.unsaved.held {
            Some(before) if before.id == id => Ok(before),
            _ => self.find_turn(id),
        }
    }

    pub fn keep_snapshot(&mut self, message_id: &str, snapshot: Snapshot) {
        self.unsaved.record(message_id);
        self.snapshot_origins.remove(message_id);
        self.prompt_snapshots.insert(message_id.to_owned(), Arc::new(snapshot));
    }

    pub fn save(&mut self, path: &Path) -> Result<()> {
        let commit = self.take_commit();
        match super::database::commit(path, &commit) {
            Ok(()) => {
                self.land_commit(&commit);
                Ok(())
            }
            Err(failure) => {
                self.restore_commit(commit);
                Err(failure)
            }
        }
    }

    pub(crate) fn take_commit(&mut self) -> Commit {
        let saved_before = self.time_saved;
        self.time_saved = Some(Timestamp::now());
        let meta = self.meta();
        let unsaved = self.unsaved.take();
        let records = (unsaved.records.iter())
            .filter_map(|id| {
                let snapshot = self.prompt_snapshots.get(id)?;
                let made_for =
                    Some(self.snapshot_origin(id)).filter(|origin| self.message_turn(origin).is_ok()).unwrap_or(id);
                let turn = self.message_turn(made_for).ok()?;
                Some((id.clone(), made_for.to_owned(), turn.id.clone(), Arc::clone(snapshot)))
            })
            .collect();
        Commit { meta, state: self.state.clone(), turns: Arc::clone(&self.turns), unsaved, records, saved_before }
    }

    pub(crate) fn land_commit(&mut self, commit: &Commit) {
        self.unsaved.landed(&commit.unsaved);
    }

    pub(crate) fn restore_commit(&mut self, commit: Commit) {
        if self.time_saved == commit.meta.time_saved {
            self.time_saved = commit.saved_before;
        }
        self.unsaved.restore(commit.unsaved);
    }
}
