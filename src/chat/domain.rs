use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use uuid::Uuid;

use super::load::Unloaded;
use super::{Direction, Error, Hash, Message, Named, Naming, Result, Source, State, Timestamp, Turn, Unsaved};
use crate::config::Config;
use crate::context::{ContextMarker, Snapshot};
use crate::prompt::apply_context_formatting;
use crate::text::WHITESPACE;

#[derive(Debug, Clone)]
pub struct Chat {
    pub id: String,
    pub name: Option<String>,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub state: State,
    pub turns: Arc<Vec<Arc<Turn>>>,
    pub streaming: bool,
    pub prompt_snapshots: HashMap<Uuid, Arc<Snapshot>>,
    pub prompt_total: Option<i64>,
    pub context_marker: Option<ContextMarker>,
    pub opening: u64,
    pub named: Option<(Naming, Named)>,
    pub unsaved: Unsaved,
    pub unloaded: Option<Unloaded>,
    pub draft: String,
    pub inputs: Vec<String>,
    pub source: Source,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Spliced {
    pub from: usize,
    pub gone: usize,
    pub laid: usize,
}

pub fn collapse_extra_whitespace(text: &str) -> String {
    text.split(WHITESPACE).filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ")
}

pub(crate) fn chat_name(name: &str) -> Result<String> {
    let name = collapse_extra_whitespace(name);
    if name.is_empty() {
        return Err(Error::NameRequired);
    }
    Ok(name)
}

impl Chat {
    pub fn new(name: Option<String>) -> Chat {
        Chat::with_source(name, Source::default())
    }

    pub fn with_source(name: Option<String>, source: Source) -> Chat {
        Chat {
            id: source.id().to_string(),
            name,
            time_created: source.now(),
            time_modified: None,
            state: State::default(),
            turns: Arc::default(),
            streaming: false,
            prompt_snapshots: HashMap::new(),
            prompt_total: None,
            context_marker: None,
            opening: 0,
            named: None,
            unsaved: Unsaved::fresh(),
            unloaded: None,
            draft: String::new(),
            inputs: Vec::new(),
            source,
        }
    }

    #[must_use]
    pub fn without_turns(&self) -> Chat {
        let (id, name, state) = (self.id.clone(), self.name.clone(), self.state.clone());
        Chat { id, name, state, opening: self.opening, ..Chat::with_source(None, self.source.clone()) }
    }

    pub fn check_streamable(&self) -> Result<()> {
        if self.streaming {
            return Err(Error::StreamingInProgress);
        }
        self.check_loaded()
    }

    fn check_loaded(&self) -> Result<()> {
        if self.unloaded.is_some() { Err(Error::StillLoading) } else { Ok(()) }
    }

    pub fn above(&self) -> usize {
        self.unloaded.as_ref().map_or(0, |unloaded| unloaded.above)
    }

    pub(super) fn turns_mut(&mut self) -> &mut Vec<Arc<Turn>> {
        Arc::make_mut(&mut self.turns)
    }

    pub(super) fn turn_mut(&mut self, index: usize) -> &mut Turn {
        Arc::make_mut(&mut self.turns_mut()[index])
    }

    pub fn item_count(&self) -> usize {
        self.above() + self.turns.len()
    }

    fn turn_index(&self, id: Uuid) -> Result<usize> {
        self.turns.iter().rposition(|turn| turn.id == id).ok_or(Error::TurnNotFound)
    }

    fn indices(&self, ids: &[Uuid]) -> Result<Vec<usize>> {
        let ids: HashSet<Uuid> = ids.iter().copied().collect();
        let named = self.turns.iter().enumerate().filter(|(_, turn)| ids.contains(&turn.id));
        let found: Vec<usize> = named.map(|(at, _)| at).collect();
        if found.is_empty() || found.len() < ids.len() {
            return Err(Error::TurnNotFound);
        }
        Ok(found)
    }

    pub fn find_turn(&self, id: Uuid) -> Result<&Arc<Turn>> {
        Ok(&self.turns[self.turn_index(id)?])
    }

    pub fn turn_position(&self, id: Uuid) -> Result<usize> {
        Ok(self.above() + self.turn_index(id)?)
    }

    pub fn turn_at(&self, position: usize) -> &Arc<Turn> {
        &self.turns[position - self.above()]
    }

    pub(crate) fn latest_reply(&self) -> Option<Uuid> {
        self.turns
            .iter()
            .rev()
            .map(|turn| turn.active())
            .find(|message| message.reply.is_some())
            .map(|message| message.id)
    }

    pub fn numbers(&self) -> HashMap<Uuid, usize> {
        self.turns.iter().enumerate().map(|(at, turn)| (turn.id, at + 1)).collect()
    }

    fn message_position(&self, id: Uuid) -> Result<(usize, usize)> {
        self.turns
            .iter()
            .enumerate()
            .rev()
            .find_map(|(turn, t)| t.message_index(id).map(|message| (turn, message)))
            .ok_or(Error::MessageNotFound)
    }

    pub fn find_message(&self, id: Uuid) -> Result<&Message> {
        let (turn, message) = self.message_position(id)?;
        Ok(&self.turns[turn].alternates[message])
    }

    fn message_at(&self, turn: Uuid, id: Uuid) -> Result<(usize, usize)> {
        let index = self.turn_index(turn)?;
        Ok((index, self.turns[index].message_index(id).ok_or(Error::MessageNotFound)?))
    }

    pub fn turn_message(&self, turn: Uuid, id: Uuid) -> Result<&Message> {
        let (index, message) = self.message_at(turn, id)?;
        Ok(&self.turns[index].alternates[message])
    }

    pub fn stamp_content_tokens(&mut self, stamps: &HashMap<(Uuid, Uuid), (u32, Hash)>) -> bool {
        let named: HashSet<Uuid> = stamps.keys().map(|&(turn, _)| turn).collect();
        let mut stamped = Vec::new();
        for (index, turn) in self.turns.iter().enumerate().filter(|(_, turn)| named.contains(&turn.id)) {
            for (message, said) in turn.alternates.iter().enumerate() {
                if let Some(&(tokens, hash)) = stamps.get(&(turn.id, said.id))
                    && said.content.matches(&hash)
                {
                    stamped.push((index, message, tokens, hash));
                }
            }
        }
        if stamped.is_empty() {
            return false;
        }
        for &(turn, message, tokens, hash) in &stamped {
            self.turn_mut(turn).alternates[message].stamp_content_tokens(tokens, hash);
        }
        for (turn, ..) in stamped {
            self.unsaved.change(self.turns[turn].id);
        }
        true
    }

    pub fn message_turn(&self, id: Uuid) -> Result<&Turn> {
        let (turn, _) = self.message_position(id)?;
        Ok(&self.turns[turn])
    }

    pub fn mark_modified(&mut self) {
        self.time_modified = Some(self.source.now());
        self.unsaved.change_state();
    }

    pub(super) fn remove_turn(&mut self, index: usize) {
        let turn = self.turns_mut().remove(index);
        self.forget(&turn);
    }

    fn forget(&mut self, turn: &Turn) {
        self.unsaved.remove(turn.id);
        for message in &turn.alternates {
            self.prompt_snapshots.remove(&message.id);
        }
    }

    pub fn delete_turns(&mut self, ids: &[Uuid]) -> Result<Spliced> {
        let deleted = self.indices(ids)?;
        let (from, end) = (deleted[0], deleted[deleted.len() - 1] + 1);
        let removed: Vec<Arc<Turn>> = deleted.iter().map(|&at| Arc::clone(&self.turns[at])).collect();
        let gone: HashSet<Uuid> = removed.iter().map(|turn| turn.id).collect();
        self.turns_mut().retain(|turn| !gone.contains(&turn.id));
        for turn in &removed {
            self.forget(turn);
        }
        self.mark_modified();
        Ok(Spliced { from, gone: end - from, laid: end - from - removed.len() })
    }

    pub fn move_turns(&mut self, ids: &[Uuid], index: usize) -> Result<Spliced> {
        let moved = self.indices(ids)?;
        let count = moved.len();
        if index + count > self.turns.len() {
            return Err(Error::InvalidTurnIndex);
        }
        let (from, end) = (moved[0].min(index), (moved[count - 1] + 1).max(index + count));
        let mut order: Vec<usize> = (from..end).filter(|at| moved.binary_search(at).is_err()).collect();
        order.splice(index - from..index - from, moved);
        if order.iter().copied().eq(from..end) {
            return Ok(Spliced::default());
        }
        let span: Vec<(usize, Arc<Turn>)> = order.into_iter().map(|was| (was, Arc::clone(&self.turns[was]))).collect();
        for (at, (_, turn)) in (from..).zip(span).filter(|(at, (was, _))| at != was) {
            self.unsaved.reorder(turn.id);
            self.turns_mut()[at] = turn;
            self.turn_mut(at).mark_moved();
        }
        self.mark_modified();
        Ok(Spliced { from, gone: end - from, laid: end - from })
    }

    pub fn register_turn(&mut self, turn: Turn) {
        self.unsaved.append(turn.id);
        self.turns_mut().push(Arc::new(turn));
        self.mark_modified();
    }

    fn change_turn(&mut self, id: Uuid, change: impl FnOnce(&mut Turn, Timestamp)) -> Result<()> {
        let index = self.turn_index(id)?;
        let now = self.source.now();
        change(self.turn_mut(index), now);
        self.unsaved.change(id);
        self.mark_modified();
        Ok(())
    }

    pub fn set_hidden(&mut self, ids: &[Uuid], hidden: bool) -> Result<Vec<usize>> {
        let mut changed = self.indices(ids)?;
        changed.retain(|&at| self.turns[at].hidden != hidden);
        if changed.is_empty() {
            return Ok(changed);
        }
        self.check_loaded()?;
        let now = self.source.now();
        for &at in &changed {
            self.unsaved.change(self.turns[at].id);
            let turn = self.turn_mut(at);
            turn.hidden = hidden;
            turn.mark_modified(now);
        }
        self.mark_modified();
        Ok(changed)
    }

    pub fn cycle_turn(&mut self, id: Uuid, direction: Direction) -> Result<()> {
        if self.find_turn(id)?.item_count() < 2 {
            return Ok(());
        }
        self.change_turn(id, |turn, now| turn.cycle(direction, now))
    }

    pub fn check_swipe_room(&self, turn_id: Uuid) -> Result<()> {
        if self.find_turn(turn_id)?.has_room() { Ok(()) } else { Err(Error::SwipesFull) }
    }

    pub fn append_message(&mut self, turn_id: Uuid, message: Message) -> Result<()> {
        self.check_swipe_room(turn_id)?;
        self.change_turn(turn_id, |turn, now| turn.append_item(message, now))
    }

    pub fn edit_message(&mut self, config: &Config, turn: Uuid, id: Uuid, content: &str) -> Result<()> {
        let content = apply_context_formatting(self.state.context_template(config)?, content, false);
        let (index, message) = self.message_at(turn, id)?;
        self.check_loaded()?;
        let source = self.source.clone();
        let edited = self.turn_mut(index);
        edited.alternates[message].edit(content, source.now());
        edited.mark_modified(source.now());
        self.unsaved.change(turn);
        self.mark_modified();
        Ok(())
    }

    pub fn fork(&self, through: Option<Uuid>) -> Result<Chat> {
        self.check_streamable()?;
        let end = through.map_or(Ok(self.turns.len()), |id| self.turn_index(id).map(|at| at + 1))?;
        let name = self.name.as_ref().map(|name| format!("{name} (fork)"));
        let (state, turns, inputs) = (self.state.clone(), Arc::new(self.turns[..end].to_vec()), self.inputs.clone());
        let mut fork = Chat { state, turns, inputs, ..Chat::with_source(name, self.source.clone()) };
        for message in fork.turns.iter().flat_map(|turn| &turn.alternates) {
            if let Some(snapshot) = self.prompt_snapshots.get(&message.id) {
                fork.prompt_snapshots.insert(message.id, Arc::clone(snapshot));
                fork.unsaved.record(message.id);
            }
        }
        Ok(fork)
    }

    pub fn rename(&mut self, name: &str) -> Result<()> {
        self.name = Some(chat_name(name)?);
        self.unsaved.change_state();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::hash;
    use crate::chat::tests::{committed, reopened, replied, snapshot};
    use crate::config::{GenerationType, Kind};
    use crate::support::scratch;

    fn said(chat: &Chat) -> Turn {
        Turn::new(Message::human(chat, &Config::default(), "Hi.".to_owned()))
    }

    #[test]
    fn a_change_while_a_clone_holds_the_turns_copies_only_the_turn_it_changes() {
        let mut chat = Chat::new(None);
        for _ in 0..4 {
            chat.register_turn(said(&chat));
        }
        let held = chat.clone();
        let id = chat.turns[2].id;
        chat.set_hidden(&[id], true).unwrap();
        let shared: Vec<bool> =
            chat.turns.iter().zip(held.turns.iter()).map(|(now, was)| Arc::ptr_eq(now, was)).collect();
        assert_eq!(shared, [true, true, false, true]);
        assert!(!held.turns[2].hidden && chat.turns[2].hidden, "the clone keeps the turn as it was");
    }

    #[test]
    fn a_chat_read_in_parts_counts_its_duration_and_saves_a_stored_one_that_is_off() {
        let mut chat = Chat::new(None);
        for _ in 0..4 {
            let mut message = Message::model(&chat, &Config::default());
            message.reply_mut().timing.generation_duration = 1.0;
            chat.register_turn(Turn::new(message));
        }
        let (memory, store) = scratch::stored();
        committed(&mut chat, &store);
        memory.connection(store.name()).execute("UPDATE chat SET duration = 14", []).unwrap();
        let (mut read, reader) = Chat::open(&store, &Config::default(), 2).unwrap();
        let mut reader = reader.expect("more to read");
        assert_eq!(read.meta().duration, 14, "the stored total stands for what is unread");
        while let Some(batch) = reader.next(2).unwrap() {
            read.merge(batch);
        }
        read.finish_load(reader).unwrap();
        assert_eq!((read.meta().duration, read.unsaved()), (4, true), "its own once in, saved at the next tick");
        committed(&mut read, &store);
        assert!(!reopened(&store, &Config::default()).unsaved(), "one that is right is not");
    }

    fn tavern() -> Chat {
        let mut chat = Chat::new(Some("Tavern".to_owned()));
        for _ in 0..3 {
            chat.register_turn(said(&chat));
        }
        chat.state.select(Kind::Persona, Some("Ada".to_owned()));
        chat.keep_input("Hello.", 10);
        chat.set_draft("Draft.");
        chat
    }

    #[test]
    fn a_fork_shares_the_turns_through_the_one_named_under_the_chats_name_marked_as_a_fork() {
        let chat = tavern();
        let fork = chat.fork(Some(chat.turns[1].id)).unwrap();
        let shared = fork.turns.iter().zip(chat.turns.iter()).filter(|(copy, turn)| Arc::ptr_eq(copy, turn)).count();
        assert_eq!((fork.turns.len(), shared, fork.name.as_deref()), (2, 2, Some("Tavern (fork)")));
        assert_ne!(fork.id, chat.id);
    }

    #[test]
    fn a_fork_takes_the_settings_and_the_input_history_and_leaves_the_draft() {
        let chat = tavern();
        let fork = chat.fork(None).unwrap();
        assert_eq!((&fork.state, &fork.inputs, fork.draft.as_str()), (&chat.state, &chat.inputs, ""));
    }

    #[test]
    fn a_fork_of_an_unnamed_chat_is_unnamed() {
        let chat = Chat { name: None, ..tavern() };
        assert_eq!(chat.fork(None).unwrap().name, None);
    }

    #[test]
    fn a_fork_holds_for_its_record_only_the_prompts_of_the_replies_it_copies() {
        let (_, config, mut chat, first) = replied(&["One."]);
        let through = chat.turns[1].id;
        let second = Message::model(&chat, &config);
        let id = second.id;
        chat.register_turn(Turn::new(second));
        chat.keep_snapshot(id, snapshot(&chat, &config, GenerationType::Send));
        let fork = chat.fork(Some(through)).unwrap();
        let held: Vec<Uuid> = fork.prompt_snapshots.keys().copied().collect();
        assert_eq!((held, fork.unsaved.holds_record(first)), (vec![first], true));
    }

    #[test]
    fn a_fork_is_refused_while_the_chat_streams_or_loads() {
        let streaming = Chat { streaming: true, ..tavern() };
        assert!(matches!(streaming.fork(None), Err(Error::StreamingInProgress)));
        let (mut chat, store) = (tavern(), scratch::store());
        committed(&mut chat, &store);
        let (loading, _reader) = Chat::open(&store, &Config::default(), 2).unwrap();
        assert!(matches!(loading.fork(None), Err(Error::StillLoading)));
    }

    struct Stamping {
        chat: Chat,
        stale: HashMap<(Uuid, Uuid), (u32, Hash)>,
        stamps: HashMap<(Uuid, Uuid), (u32, Hash)>,
    }

    fn stamping() -> Stamping {
        let mut chat = Chat::new(None);
        for _ in 0..4 {
            chat.register_turn(said(&chat));
        }
        chat.append_message(chat.turns[1].id, Message::human(&chat, &Config::default(), "Hey.".to_owned())).unwrap();
        chat.unsaved = Unsaved::default();
        let id = |turn: usize, message: usize| (chat.turns[turn].id, chat.turns[turn].alternates[message].id);
        let hi = hash("Hi.");
        let stale = HashMap::from([
            (id(2, 0), (5, hash("Bye."))),
            ((id(3, 0).0, Uuid::nil()), (6, hi)),
            ((Uuid::nil(), id(3, 0).1), (7, hi)),
        ]);
        let mut stamps = stale.clone();
        stamps.extend([(id(0, 0), (3, hi)), (id(1, 0), (4, hi))]);
        Stamping { chat, stale, stamps }
    }

    #[test]
    fn a_batch_that_counted_no_message_as_it_stands_stamps_and_moves_nothing() {
        let Stamping { mut chat, stale, .. } = stamping();
        let shared = chat.clone();
        assert!(!chat.stamp_content_tokens(&stale));
        assert!(Arc::ptr_eq(&chat.turns, &shared.turns), "nothing stamped or moved");
        assert_eq!(chat.unsaved, Unsaved::default());
    }

    #[test]
    fn a_batch_stamps_each_message_whose_content_it_counted() {
        let Stamping { mut chat, stamps, .. } = stamping();
        assert!(chat.stamp_content_tokens(&stamps));
        let counts: Vec<Vec<_>> = (chat.turns.iter())
            .map(|turn| turn.alternates.iter().map(|message| message.content_tokens).collect())
            .collect();
        assert_eq!(counts, [vec![Some(3)], vec![Some(4), None], vec![None], vec![None]]);
        assert_eq!(chat.turns[1].alternates[0].content_hash, Some(hash("Hi.")));
    }

    #[test]
    fn a_batch_marks_only_the_turns_it_stamped() {
        let Stamping { mut chat, stamps, .. } = stamping();
        chat.stamp_content_tokens(&stamps);
        let touched: std::collections::HashSet<Uuid> = chat.unsaved.touched().collect();
        assert_eq!(touched, [chat.turns[0].id, chat.turns[1].id].into());
    }
}
