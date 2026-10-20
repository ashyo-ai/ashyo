use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::{iter, mem};

use uuid::Uuid;

use super::{Chat, Meta, Result, State, Store, Timestamp, Turn};
use crate::context::Snapshot;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Unsaved {
    changed: HashSet<Uuid>,
    appended: HashSet<Uuid>,
    removed: Vec<Uuid>,
    bare: Vec<Uuid>,
    records: Vec<Uuid>,
    copies: HashMap<Uuid, Uuid>,
    state: bool,
    draft: bool,
    fresh: bool,
    held: Option<Arc<Turn>>,
    landing: Vec<Uuid>,
    landing_copies: HashMap<Uuid, Uuid>,
}

impl Unsaved {
    pub(super) fn fresh() -> Unsaved {
        Unsaved { fresh: true, ..Unsaved::default() }
    }

    pub(super) fn change(&mut self, id: Uuid) {
        self.changed.insert(id);
    }

    pub(super) fn append(&mut self, id: Uuid) {
        self.appended.insert(id);
    }

    pub(super) fn remove(&mut self, id: Uuid) {
        self.changed.remove(&id);
        if !self.appended.remove(&id) {
            self.removed.push(id);
        }
    }

    pub(super) fn remove_if_bare(&mut self, id: Uuid) {
        self.bare.push(id);
    }

    pub(super) fn bare(&self) -> &[Uuid] {
        &self.bare
    }

    pub(super) fn touched(&self) -> impl Iterator<Item = Uuid> {
        self.changed.iter().chain(&self.appended).copied()
    }

    pub(super) fn removed(&self) -> &[Uuid] {
        &self.removed
    }

    pub(super) fn is_appended(&self, id: Uuid) -> bool {
        self.appended.contains(&id)
    }

    pub(super) fn held(&self) -> Option<&Turn> {
        self.held.as_deref()
    }

    pub(super) fn copies(&self) -> &HashMap<Uuid, Uuid> {
        &self.copies
    }

    pub(crate) fn change_state(&mut self) {
        self.state = true;
    }

    pub(crate) fn change_state_unless_fresh(&mut self) {
        self.state |= !self.fresh;
    }

    pub(crate) fn record(&mut self, message_id: Uuid) {
        if !self.records.contains(&message_id) {
            self.records.push(message_id);
        }
    }

    pub(crate) fn holds_record(&self, message_id: Uuid) -> bool {
        self.records.iter().chain(&self.landing).any(|&id| id == message_id)
    }

    pub(crate) fn origins(&self, copy: Uuid) -> impl Iterator<Item = Uuid> + '_ {
        iter::successors(Some(copy), |at| self.copies.get(at).or_else(|| self.landing_copies.get(at)).copied())
    }

    pub(super) fn copy(&mut self, copy: Uuid, original: Uuid) {
        if self.holds_record(original) {
            self.records.push(copy);
        }
        let origin = self.copies.get(&original).copied().unwrap_or(original);
        self.copies.insert(copy, origin);
    }

    fn is_empty(&self) -> bool {
        self.changed.is_empty()
            && self.appended.is_empty()
            && self.removed.is_empty()
            && self.bare.is_empty()
            && self.records.is_empty()
            && self.copies.is_empty()
            && !self.state
            && !self.draft
    }

    fn take(&mut self) -> Unsaved {
        let held = self.held.take();
        let taken = mem::take(self);
        self.held = held;
        self.landing.clone_from(&taken.records);
        self.landing_copies.clone_from(&taken.copies);
        taken
    }

    fn landed(&mut self, written: &Unsaved) {
        self.landing.retain(|id| !written.records.contains(id));
        self.landing_copies.retain(|copy, _| !written.copies.contains_key(copy));
    }

    fn restore(&mut self, failed: Unsaved) {
        self.landed(&failed);
        for origin in self.copies.values_mut() {
            if let Some(&root) = failed.copies.get(origin) {
                *origin = root;
            }
        }
        self.changed.extend(failed.changed);
        self.appended.extend(failed.appended);
        self.removed.splice(0..0, failed.removed);
        self.bare.splice(0..0, failed.bare);
        for id in failed.records {
            self.record(id);
        }
        self.copies.extend(failed.copies);
        self.state |= failed.state;
        self.draft |= failed.draft;
        self.fresh |= failed.fresh;
    }
}

#[derive(Debug)]
pub(crate) struct Commit {
    pub(crate) meta: Meta,
    pub(crate) state: State,
    pub(crate) whole: bool,
    pub(crate) turns: Arc<Vec<Arc<Turn>>>,
    pub(crate) removed: Vec<Uuid>,
    pub(crate) unsaved: Unsaved,
    pub(crate) records: Vec<(Uuid, Uuid, Uuid, Arc<Snapshot>)>,
    pub(crate) draft: String,
    saved_before: Option<Timestamp>,
}

impl Chat {
    pub fn unwritten(&self) -> bool {
        self.unsaved.fresh || self.unsaved()
    }

    pub fn unsaved(&self) -> bool {
        !self.unsaved.is_empty() || self.time_modified.is_some_and(|modified| self.time_saved < Some(modified))
    }

    pub fn set_draft(&mut self, draft: &str) {
        if self.draft != draft {
            draft.clone_into(&mut self.draft);
            self.unsaved.draft = true;
        }
    }

    pub(crate) fn hold(&mut self, id: Uuid) -> Result<()> {
        let index = self.turn_index(id)?;
        self.unsaved.held = Some(Arc::clone(&self.turns[index]));
        Ok(())
    }

    pub(crate) fn untouched(&self, turn: Uuid, message_id: Uuid) -> bool {
        let held = self.unsaved.held.as_ref().and_then(|before| before.alternates.iter().find(|m| m.id == message_id));
        held.is_some_and(|before| self.turn_message(turn, message_id).is_ok_and(|now| now == before))
    }

    pub(crate) fn release(&mut self) {
        if let Some(before) = self.unsaved.held.take()
            && self.find_turn(before.id).is_ok_and(|turn| **turn != *before)
        {
            self.unsaved.change(before.id);
        }
    }

    pub(super) fn standing(&self, id: Uuid) -> Result<&Turn> {
        match &self.unsaved.held {
            Some(before) if before.id == id => Ok(before),
            _ => self.find_turn(id).map(Arc::as_ref),
        }
    }

    pub fn keep_snapshot(&mut self, message_id: Uuid, snapshot: Snapshot) {
        self.context_marker = None;
        self.unsaved.record(message_id);
        self.snapshot_origins.remove(&message_id);
        self.prompt_snapshots.insert(message_id, Arc::new(snapshot));
    }

    pub fn save(&mut self, store: &Store) -> Result<()> {
        let commit = self.take_commit(store);
        match store.commit(&commit) {
            Ok(_) => {
                self.land_commit(&commit);
                Ok(())
            }
            Err(failure) => {
                self.restore_commit(commit);
                Err(failure)
            }
        }
    }

    pub(crate) fn take_commit(&mut self, store: &Store) -> Commit {
        let whole = !store.path().exists();
        let saved_before = self.time_saved;
        self.time_saved = Some(Timestamp::now());
        let meta = self.meta();
        let unsaved = self.unsaved.take();
        let records = (unsaved.records.iter())
            .filter_map(|&id| {
                let snapshot = self.prompt_snapshots.get(&id)?;
                let made_for =
                    Some(self.snapshot_origin(id)).filter(|&origin| self.message_turn(origin).is_ok()).unwrap_or(id);
                let turn = self.message_turn(made_for).ok()?;
                Some((id, made_for, turn.id, Arc::clone(snapshot)))
            })
            .collect();
        let (turns, removed) = if whole { (Arc::clone(&self.turns), Vec::new()) } else { self.touched_turns(&unsaved) };
        let (state, draft) = (self.state.clone(), self.draft.clone());
        Commit { meta, state, whole, turns, removed, unsaved, records, draft, saved_before }
    }

    fn touched_turns(&self, unsaved: &Unsaved) -> (Arc<Vec<Arc<Turn>>>, Vec<Uuid>) {
        let mut touched: Vec<usize> = unsaved.touched().filter_map(|id| self.turn_index(id).ok()).collect();
        touched.sort_unstable();
        touched.dedup();
        let removed = unsaved.removed().iter().copied().filter(|&id| self.placed_index(id).is_none()).collect();
        (Arc::new(touched.into_iter().map(|index| Arc::clone(&self.turns[index])).collect()), removed)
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

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;
    use crate::chat::{Message, Patch, SettingsPatch};
    use crate::config::{Config, ProviderKey};
    use crate::context::{Plan, RequestType};
    use crate::prompt::Inputs;

    fn replied(name: &str, prompts: &[&str]) -> (Store, Chat, Uuid) {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/chat").join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut config = Config::default();
        let mut chat = Chat::new(None);
        let provider = Patch::from(ProviderKey::all().next());
        chat.update_settings(&mut config, &SettingsPatch { connection_provider: provider, ..Default::default() })
            .unwrap();
        for text in prompts {
            chat.register_turn(Turn::new(Message::human(&chat, &config, (*text).to_owned())));
        }
        let inputs = Inputs::freeze(&chat, &config).unwrap();
        let prompt = Snapshot::from_plan(Plan::new(Vec::new()), inputs, None, RequestType::Completion, None);
        let message = Message::model(&chat, &config);
        let reply = message.id;
        chat.register_turn(Turn::new(message));
        chat.keep_snapshot(reply, prompt);
        (Store::new(dir.join("chat.db")), chat, reply)
    }

    fn moved(chat: &mut Chat, from: usize, to: usize) -> Uuid {
        let id = chat.path()[from].id;
        chat.move_turns(&[id], to).unwrap();
        chat.path()[to].alternates[0].id
    }

    #[test]
    fn a_reply_moved_while_its_failed_write_was_under_way_keeps_its_record_under_its_copy() {
        let (store, mut chat, reply) = replied("record-moved-landing", &["Hello there."]);
        let commit = chat.take_commit(&store);
        let reply_turn = chat.message_turn(reply).unwrap().id;
        chat.move_turns(&[reply_turn], 0).unwrap();
        let copy = chat.path()[0].alternates[0].id;
        chat.restore_commit(commit);
        chat.save(&store).unwrap();
        assert!(store.records().unwrap().unwrap().record(copy).unwrap().is_some());
    }

    #[test]
    fn a_copy_of_a_copy_made_while_the_first_copys_write_failed_keeps_the_record() {
        let (store, mut chat, _) = replied("record-copy-chain", &["Hello there.", "Go on."]);
        chat.save(&store).unwrap();
        moved(&mut chat, 2, 1);
        let commit = chat.take_commit(&store);
        let second = moved(&mut chat, 1, 0);
        chat.restore_commit(commit);
        chat.save(&store).unwrap();
        assert!(store.records().unwrap().unwrap().record(second).unwrap().is_some());
    }

    #[test]
    fn a_save_takes_only_the_touched_turns_and_leaves_the_chats_turn_list_its_own() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/chat/touched");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let store = Store::new(dir.join("chat.db"));
        let mut chat = Chat::new(None);
        let said = |chat: &mut Chat| {
            chat.register_turn(Turn::new(Message::human(chat, &Config::default(), "Hi.".to_owned())));
            chat.turns.last().unwrap().id
        };
        let ids: Vec<Uuid> = (0..4).map(|_| said(&mut chat)).collect();
        chat.save(&store).unwrap();
        chat.toggle_turn(ids[3]).unwrap();
        chat.toggle_turn(ids[1]).unwrap();
        let new = said(&mut chat);
        chat.toggle_turn(new).unwrap();
        let taken = chat.take_commit(&store);
        let written: Vec<Uuid> = taken.turns.iter().map(|turn| turn.id).collect();
        assert_eq!(written, [ids[1], ids[3], new], "each touched turn once, in the chat's order");
        let list = Arc::as_ptr(&chat.turns);
        chat.toggle_turn(ids[0]).unwrap();
        assert_eq!(Arc::as_ptr(&chat.turns), list, "a change while the write is under way copies no turn list");
        store.commit(&taken).unwrap();
        chat.land_commit(&taken);
        chat.save(&store).unwrap();
        assert_eq!(store.open().unwrap(), chat.to_bundle(), "the file reopens as the chat stands");
    }
}
