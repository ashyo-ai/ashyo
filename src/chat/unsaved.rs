use std::collections::HashSet;
use std::mem;
use std::sync::Arc;

use uuid::Uuid;

use super::{Chat, Meta, State, Store, Turn};
use crate::context::Snapshot;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Unsaved {
    changed: HashSet<Uuid>,
    appended: HashSet<Uuid>,
    moved: HashSet<Uuid>,
    removed: Vec<Uuid>,
    records: Vec<Uuid>,
    state: bool,
    draft: bool,
    inputs: usize,
    fresh: bool,
    landing: Vec<Uuid>,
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

    pub(super) fn reorder(&mut self, id: Uuid) {
        self.changed.insert(id);
        self.moved.insert(id);
    }

    pub(super) fn remove(&mut self, id: Uuid) {
        self.changed.remove(&id);
        self.moved.remove(&id);
        if !self.appended.remove(&id) {
            self.removed.push(id);
        }
    }

    pub(super) fn touched(&self) -> impl Iterator<Item = Uuid> {
        self.changed.iter().chain(&self.appended).copied()
    }

    pub(super) fn removed(&self) -> &[Uuid] {
        &self.removed
    }

    pub(super) fn is_placed(&self, id: Uuid) -> bool {
        self.appended.contains(&id) || self.moved.contains(&id)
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

    fn is_empty(&self) -> bool {
        self.changed.is_empty()
            && self.appended.is_empty()
            && self.removed.is_empty()
            && self.records.is_empty()
            && !self.state
            && !self.draft
            && self.inputs == 0
    }

    fn take(&mut self) -> Unsaved {
        let taken = mem::take(self);
        self.landing.clone_from(&taken.records);
        taken
    }

    fn landed(&mut self, written: &Unsaved) {
        self.landing.retain(|id| !written.records.contains(id));
    }

    fn restore(&mut self, failed: Unsaved) {
        self.landed(&failed);
        self.changed.extend(failed.changed);
        self.appended.extend(failed.appended);
        self.moved.extend(failed.moved);
        self.removed.splice(0..0, failed.removed);
        for id in failed.records {
            self.record(id);
        }
        self.state |= failed.state;
        self.draft |= failed.draft;
        self.inputs += failed.inputs;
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
    pub(crate) records: Vec<(Uuid, Arc<Snapshot>)>,
    pub(crate) draft: String,
    pub(crate) inputs: Vec<String>,
    pub(crate) input_count: usize,
}

impl Chat {
    pub fn unwritten(&self) -> bool {
        self.unsaved.fresh || self.unsaved()
    }

    pub fn unsaved(&self) -> bool {
        !self.unsaved.is_empty()
    }

    pub fn set_draft(&mut self, draft: &str) {
        if self.draft != draft {
            draft.clone_into(&mut self.draft);
            self.unsaved.draft = true;
        }
    }

    pub fn keep_input(&mut self, text: &str, limit: usize) {
        if text.is_empty() {
            return;
        }
        self.inputs.retain(|input| input != text);
        self.inputs.insert(0, text.to_owned());
        self.inputs.truncate(limit);
        self.unsaved.inputs += 1;
    }

    pub fn keep_snapshot(&mut self, message_id: Uuid, snapshot: Snapshot) {
        self.context_marker = None;
        self.unsaved.record(message_id);
        self.prompt_snapshots.insert(message_id, Arc::new(snapshot));
    }

    pub(crate) fn take_commit(&mut self, store: &Store) -> Commit {
        let whole = !store.stored();
        let meta = self.meta();
        let unsaved = self.unsaved.take();
        let records = (unsaved.records.iter())
            .filter_map(|&id| Some((id, Arc::clone(self.prompt_snapshots.get(&id)?))))
            .filter(|&(id, _)| self.message_turn(id).is_ok())
            .collect();
        let (turns, removed) = if whole {
            (Arc::clone(&self.turns), Vec::new())
        } else {
            let mut touched: HashSet<Uuid> = unsaved.touched().collect();
            let mut turns = Vec::with_capacity(touched.len());
            for turn in self.turns.iter().rev() {
                if touched.is_empty() {
                    break;
                }
                if touched.remove(&turn.id) {
                    turns.push(Arc::clone(turn));
                }
            }
            turns.reverse();
            (Arc::new(turns), unsaved.removed().to_vec())
        };
        let (state, draft) = (self.state.clone(), self.draft.clone());
        let inputs = self.inputs.iter().take(if whole { usize::MAX } else { unsaved.inputs }).cloned().collect();
        let input_count = self.inputs.len();
        Commit { meta, state, whole, turns, removed, unsaved, records, draft, inputs, input_count }
    }

    pub(crate) fn land_commit(&mut self, commit: &Commit) {
        self.unsaved.landed(&commit.unsaved);
    }

    pub(crate) fn restore_commit(&mut self, commit: Commit) {
        self.unsaved.restore(commit.unsaved);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::Message;
    use crate::chat::tests::committed;
    use crate::config::Config;
    use crate::support::bundle::contents;
    use crate::support::scratch;

    #[test]
    fn a_save_takes_only_the_touched_turns_and_leaves_the_chats_turn_list_its_own() {
        let store = scratch::store();
        let mut chat = Chat::new(None);
        let said = |chat: &mut Chat| {
            chat.register_turn(Turn::new(Message::human(chat, &Config::default(), "Hi.".to_owned())));
            chat.turns.last().unwrap().id
        };
        let ids: Vec<Uuid> = (0..4).map(|_| said(&mut chat)).collect();
        committed(&mut chat, &store);
        chat.set_hidden(&[ids[3]], true).unwrap();
        chat.set_hidden(&[ids[1]], true).unwrap();
        let new = said(&mut chat);
        chat.set_hidden(&[new], true).unwrap();
        let taken = chat.take_commit(&store);
        let written: Vec<Uuid> = taken.turns.iter().map(|turn| turn.id).collect();
        assert_eq!(written, [ids[1], ids[3], new], "each touched turn once, in the chat's order");
        let list = Arc::as_ptr(&chat.turns);
        chat.set_hidden(&[ids[0]], true).unwrap();
        assert_eq!(Arc::as_ptr(&chat.turns), list, "a change while the write is under way copies no turn list");
        store.commit(&taken).unwrap();
        chat.land_commit(&taken);
        committed(&mut chat, &store);
        assert_eq!(store.open().unwrap(), contents(&chat), "the file reopens as the chat stands");
    }
}
