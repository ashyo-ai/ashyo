//! The chat domain object: a chat's identity, times, settings state, and turns, with the
//! operations on them. A turn or message is reached through its chat by id; every mutation
//! marks modified up the chain, from message to turn to chat.
//!
//! The turns form a tree: each hangs from its parent, or from the chat itself, and the chat's
//! leaf ends the path, the leaf and its ancestors root first, which is the transcript. Every
//! index-taking operation counts along the path; an operation naming a turn or message by id
//! finds it on any branch.
//!
//! The operations that remove turns or messages, move a turn, switch the leaf, label a turn, or
//! rename the chat leave the chat unsaved; the runtime's `unregister_turn`, `unregister_turns`,
//! `delete_message`, `move_turn`, `switch_leaf`, `label_turn`, and `rename_chat` run them and
//! save it afterwards.

use std::collections::HashMap;
use std::sync::Arc;

use uuid::Uuid;

use super::{
    Error, Message, ParticipantSelection, Participants, Prompt, Result, SamplerSelection, Samplers,
    Selection, State, TemplateSelection, Timestamp, Turn,
};
use crate::config::{Config, Protocol, builtin};
use crate::context::{ItemIndex, Snapshot};
use crate::prompt::apply_context_formatting;
use crate::text::{WHITESPACE, trim_whitespace};
use crate::transport::Request;

/// An open chat.
#[derive(Debug, Clone, PartialEq)]
pub struct Chat {
    pub id: String,
    pub name: Option<String>,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub time_saved: Option<Timestamp>,
    /// The config selections and their overrides.
    pub state: State,
    pub turns: Vec<Turn>,
    /// The index of the context store's item log, cached while the chat is open; absent until
    /// cached and after a sweep compacts the log.
    pub context_item_index: Option<ItemIndex>,
    /// Whether a generation is streaming into the chat.
    pub streaming: bool,
    /// The request of the generation streaming into the chat, which stopping it cancels.
    pub active_request: Option<Arc<Request>>,
    /// The prompt snapshot of each message generated while the chat was open, by message id,
    /// held in memory only until the message leaves the chat; never saved.
    pub prompt_snapshots: HashMap<String, Snapshot>,
    /// The total tokens of the last prompt a kept message was generated from, as its
    /// itemization totals it: held once the prompt is built, or read back from the newest
    /// context record when the chat loads; never saved.
    pub prompt_total: Option<i64>,
    /// The number the runtime gave the opening that registered the chat, distinct for every
    /// registration within the process; zero until registered, and never saved.
    pub opening: u64,
}

/// The most characters a turn's label holds.
const LABEL_LIMIT: usize = 80;

/// Refuse `label` unless it is trimmed, non-empty, at most [`LABEL_LIMIT`] characters, and one
/// line without control characters.
fn check_label(label: &str) -> Result<()> {
    if label.is_empty() {
        return Err(Error::LabelRequired);
    }
    let length = label.chars().count();
    if length > LABEL_LIMIT {
        return Err(Error::LabelTooLong { length });
    }
    if label.chars().any(char::is_control) {
        return Err(Error::LabelNotOneLine {
            label: label.to_owned(),
        });
    }
    Ok(())
}

/// Whether `label` is one a turn can hold: trimmed, and passing [`check_label`].
pub(super) fn valid_label(label: &str) -> bool {
    label.trim() == label && check_label(label).is_ok()
}

/// `text` with every run of spaces, tabs, line feeds, carriage returns, and form feeds collapsed
/// to one space, and none at either end.
pub(crate) fn collapse_extra_whitespace(text: &str) -> String {
    text.split(WHITESPACE)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn selection() -> Selection {
    Selection {
        preset: None,
        overrides: Default::default(),
    }
}

fn sampler_selection() -> SamplerSelection {
    SamplerSelection {
        preset: None,
        overrides: Default::default(),
        hidden_groups: Vec::new(),
    }
}

fn template_selection(name: &str) -> TemplateSelection {
    TemplateSelection {
        preset: Some(name.to_owned()),
    }
}

fn participant_selection(name: &str) -> ParticipantSelection {
    ParticipantSelection {
        preset: name.to_owned(),
        overrides: Default::default(),
    }
}

impl Default for State {
    /// The settings a new chat starts from without chat defaults: no connection or sampler
    /// preset, the shipped default of every other kind, no overrides, and no leaf.
    fn default() -> State {
        State {
            connection: selection(),
            samplers: Samplers {
                chat_completions: sampler_selection(),
                text_completions: sampler_selection(),
            },
            prompt: Prompt {
                system_prompt: Selection {
                    preset: Some(builtin::DEFAULT_SYSTEM_PROMPT.to_owned()),
                    ..selection()
                },
                context_template: template_selection(builtin::DEFAULT_CONTEXT_TEMPLATE),
                instruct_template: template_selection(builtin::DEFAULT_INSTRUCT_TEMPLATE),
            },
            participants: Participants {
                persona: participant_selection(builtin::DEFAULT_PERSONA),
                character: participant_selection(builtin::DEFAULT_CHARACTER),
            },
            leaf: None,
        }
    }
}

impl Chat {
    /// A chat with a fresh random (version 4) uuid, created now, without turns, its state the
    /// [`State::default`]: no connection or sampler preset and the shipped default of every
    /// other kind.
    pub fn new(name: Option<String>) -> Chat {
        Chat {
            id: Uuid::new_v4().to_string(),
            name,
            time_created: Timestamp::now(),
            time_modified: None,
            time_saved: None,
            state: State::default(),
            turns: Vec::new(),
            context_item_index: None,
            streaming: false,
            active_request: None,
            prompt_snapshots: HashMap::new(),
            prompt_total: None,
            opening: 0,
        }
    }

    /// Refuse while a generation is streaming into the chat.
    pub fn check_streamable(&self) -> Result<()> {
        if self.streaming {
            return Err(Error::StreamingInProgress);
        }
        Ok(())
    }

    /// Refuse to continue `message` of `turn` unless the connection's protocol continues a
    /// message, as text completions does, `turn` is the tail turn, and `message` is a model
    /// message with content besides whitespace.
    pub fn check_continuable(&self, config: &Config, turn: &Turn, message: &Message) -> Result<()> {
        if !self
            .protocol(config)
            .is_some_and(Protocol::continues_message)
        {
            return Err(Error::ContinueNeedsTextCompletions);
        }
        if self.tail_turn().is_none_or(|tail| tail.id != turn.id) {
            return Err(Error::ContinueNotNewest);
        }
        if !matches!(message, Message::Model(_)) {
            return Err(Error::ContinueNotModel);
        }
        if trim_whitespace(message.content()).is_empty() {
            return Err(Error::NothingToContinue);
        }
        Ok(())
    }

    /// The id of the turn the conversation is on; none while the path is empty.
    pub fn leaf(&self) -> Option<&str> {
        self.state.leaf.as_deref()
    }

    /// The indices into `turns` of the path, the leaf and its ancestors, root first.
    fn path_indices(&self) -> Vec<usize> {
        let at: HashMap<&str, usize> = (self.turns.iter().enumerate())
            .map(|(index, turn)| (turn.id.as_str(), index))
            .collect();
        let mut path = Vec::new();
        let mut step = self.leaf();
        while let Some(&index) = step.and_then(|id| at.get(id)) {
            path.push(index);
            step = self.turns[index].parent.as_deref();
        }
        path.reverse();
        path
    }

    /// The path: the leaf and its ancestors, root first. It is the transcript.
    pub fn path(&self) -> Vec<&Turn> {
        (self.path_indices().into_iter())
            .map(|index| &self.turns[index])
            .collect()
    }

    /// The number of turns on the path.
    pub fn item_count(&self) -> usize {
        self.path_indices().len()
    }

    fn turn_index(&self, id: &str) -> Result<usize> {
        self.turns
            .iter()
            .position(|turn| turn.id == id)
            .ok_or(Error::TurnNotFound)
    }

    /// The turn with `id`, on any branch.
    pub fn find_turn(&self, id: &str) -> Result<&Turn> {
        Ok(&self.turns[self.turn_index(id)?])
    }

    /// The index a turn hanging from `parent` takes on its branch: the number of turns from the
    /// root down to `parent`, zero for a turn hanging from the chat. On the path it is the turn's
    /// index there.
    pub fn index_under(&self, parent: Option<&str>) -> usize {
        let mut index = 0;
        let mut step = parent;
        while let Some(id) = step {
            let Ok(turn) = self.find_turn(id) else {
                break;
            };
            index += 1;
            step = turn.parent.as_deref();
        }
        index
    }

    /// The index of the turn with `id` on its branch; on the path, its index there.
    pub fn turn_position(&self, id: &str) -> Result<usize> {
        Ok(self.index_under(self.find_turn(id)?.parent.as_deref()))
    }

    /// The indices of the message with `id`: of the turn holding it, on any branch, and of the
    /// message in it.
    fn message_position(&self, id: &str) -> Result<(usize, usize)> {
        self.turns
            .iter()
            .enumerate()
            .find_map(|(turn, t)| t.message_index(id).map(|message| (turn, message)))
            .ok_or(Error::MessageNotFound)
    }

    /// The message with `id`, in whichever turn holds it.
    pub fn find_message(&self, id: &str) -> Result<&Message> {
        let (turn, message) = self.message_position(id)?;
        Ok(&self.turns[turn].alternates[message])
    }

    /// The message with `id`, mutably, in whichever turn holds it, marking nothing modified.
    pub fn find_message_mut(&mut self, id: &str) -> Result<&mut Message> {
        let (turn, message) = self.message_position(id)?;
        Ok(&mut self.turns[turn].alternates[message])
    }

    /// The turn, on any branch, holding the message with `id`.
    pub fn message_turn(&self, id: &str) -> Result<&Turn> {
        let (turn, _) = self.message_position(id)?;
        Ok(&self.turns[turn])
    }

    /// The last turn of the path: the leaf's.
    pub fn tail_turn(&self) -> Option<&Turn> {
        self.leaf().and_then(|id| self.find_turn(id).ok())
    }

    /// Stamp `time_modified` with now.
    pub fn mark_modified(&mut self) {
        self.time_modified = Some(Timestamp::now());
    }

    /// Insert `turn` at `index` of the path: it hangs from the turn before it there, and the
    /// turn at `index` hangs from it, or it becomes the leaf at the path's end. Panics if `index`
    /// exceeds the path's length.
    pub fn insert_item(&mut self, index: usize, mut turn: Turn) {
        let path = self.path_indices();
        assert!(index <= path.len(), "insertion index out of range");
        turn.parent = index
            .checked_sub(1)
            .map(|above| self.turns[path[above]].id.clone());
        match path.get(index) {
            Some(&below) => {
                self.turns[below].parent = Some(turn.id.clone());
                self.turns.insert(below, turn);
            }
            None => {
                self.state.leaf = Some(turn.id.clone());
                self.turns.push(turn);
            }
        }
        self.mark_modified();
    }

    /// Take the turn with `id`, which must be on the path, out of the path: the turn after it
    /// there hangs from its parent instead, or its parent becomes the leaf when it was the leaf.
    /// It leaves the chat, its messages' prompt snapshots forgotten, unless another branch still
    /// hangs from it, which keeps it as it was. Returns the turn.
    fn take_out_of_path(&mut self, id: &str) -> Result<Turn> {
        let path = self.path_indices();
        let position = (path.iter())
            .position(|&index| self.turns[index].id == id)
            .ok_or(Error::TurnNotFound)?;
        let index = path[position];
        let parent = self.turns[index].parent.clone();
        match path.get(position + 1) {
            Some(&next) => self.turns[next].parent = parent,
            None => self.state.leaf = parent,
        }
        let turn = if self.hangs_from(id) {
            self.turns[index].clone()
        } else {
            self.remove_turn(index)
        };
        self.mark_modified();
        Ok(turn)
    }

    /// Whether any turn hangs from the turn with `id`.
    fn hangs_from(&self, id: &str) -> bool {
        (self.turns.iter()).any(|turn| turn.parent.as_deref() == Some(id))
    }

    /// Remove and return the turn at `index` of `turns`, forgetting its messages' prompt
    /// snapshots.
    fn remove_turn(&mut self, index: usize) -> Turn {
        let turn = self.turns.remove(index);
        for message in &turn.alternates {
            self.prompt_snapshots.remove(message.id());
        }
        turn
    }

    /// Remove and return the turn at `index` of the path, as [`Chat::unregister_turn`] does.
    /// Panics if `index` is out of range.
    pub fn delete_item(&mut self, index: usize) -> Turn {
        let id = self.turns[self.path_indices()[index]].id.clone();
        self.take_out_of_path(&id).expect("the turn is on the path")
    }

    /// Hang `turn` from the leaf and make it the leaf.
    pub fn append_item(&mut self, mut turn: Turn) {
        turn.parent = self.state.leaf.replace(turn.id.clone());
        self.turns.push(turn);
        self.mark_modified();
    }

    /// Exchange the turn at `index` of the path with the one after it, as a list swaps two
    /// neighbors: the lower takes the upper's parent, the upper hangs from the lower, and the
    /// lower's child on the path hangs from the upper, or the upper becomes the leaf. When no
    /// other branch hangs from either, the two exchange parents and places in `turns`, so the
    /// file of a chat that never branched keeps the path's order. Otherwise the path gets its own
    /// copies of the two, exchanged, and the originals stay where they were for the other
    /// branches, each leaving the chat once nothing hangs from it.
    fn swap_down(&mut self, index: usize) {
        let path = self.path_indices();
        let (upper, lower) = (path[index], path[index + 1]);
        let below = path.get(index + 2).copied();
        let upper_id = self.turns[upper].id.clone();
        let lower_id = self.turns[lower].id.clone();
        let below_id = below.map(|below| self.turns[below].id.clone());
        let branched = self.turns.iter().any(|turn| match turn.parent.as_deref() {
            Some(parent) if parent == upper_id => turn.id != lower_id,
            Some(parent) if parent == lower_id => Some(&turn.id) != below_id.as_ref(),
            _ => false,
        });
        if !branched {
            self.turns[lower].parent = self.turns[upper].parent.take();
            self.turns[upper].parent = Some(lower_id);
            match below {
                Some(below) => self.turns[below].parent = Some(upper_id),
                None => self.state.leaf = Some(upper_id),
            }
            self.turns.swap(upper, lower);
            return;
        }
        let mut lower_copy = self.turns[lower].copied();
        let mut upper_copy = self.turns[upper].copied();
        lower_copy.parent = self.turns[upper].parent.clone();
        upper_copy.parent = Some(lower_copy.id.clone());
        match below {
            Some(below) => self.turns[below].parent = Some(upper_copy.id.clone()),
            None => self.state.leaf = Some(upper_copy.id.clone()),
        }
        self.turns.extend([lower_copy, upper_copy]);
        for id in [lower_id, upper_id] {
            if !self.hangs_from(&id) {
                let index = self.turn_index(&id).expect("the original is in the chat");
                self.remove_turn(index);
            }
        }
    }

    /// Move the turn at `from` of the path to `to`, exchanging it with each neighbor between
    /// them in turn, so the path reads as the list would after the move. Moving a turn onto its
    /// own index changes nothing. Panics if either index is out of range.
    pub fn move_item(&mut self, from: usize, to: usize) {
        let length = self.item_count();
        assert!(from < length && to < length, "move index out of range");
        if from == to {
            return;
        }
        if from < to {
            for index in from..to {
                self.swap_down(index);
            }
        } else {
            for index in (to..from).rev() {
                self.swap_down(index);
            }
        }
        self.mark_modified();
    }

    /// Hang `turn` from the leaf and make it the leaf.
    pub fn register_turn(&mut self, turn: Turn) {
        self.append_item(turn);
    }

    /// Keep the reply `turn`, generated for the conversation as it stood when its parent was the
    /// leaf: it hangs from its parent, becoming the leaf only if its parent still is. A reply
    /// whose parent has left the chat hangs from the leaf instead.
    pub fn register_reply(&mut self, turn: Turn) {
        let parent = turn.parent.as_deref();
        if parent == self.leaf() || parent.is_some_and(|id| self.find_turn(id).is_err()) {
            self.register_turn(turn);
        } else {
            self.turns.push(turn);
            self.mark_modified();
        }
    }

    /// Take the turn with `id` out of the path and return it: the turn after it on the path
    /// hangs from its parent instead, the leaf moving to its parent when it was the leaf, and it
    /// stays in the chat only while another branch hangs from it. A turn off the path is not
    /// found.
    pub fn unregister_turn(&mut self, id: &str) -> Result<Turn> {
        self.take_out_of_path(id)
    }

    /// Take each turn whose id is in `ids` out of the path, as [`Chat::unregister_turn`] does,
    /// skipping ids of no turn on the path. Returns the ids taken out.
    pub fn unregister_turns(&mut self, ids: &[&str]) -> Vec<String> {
        let mut deleted = Vec::new();
        for &id in ids {
            if self.take_out_of_path(id).is_ok() {
                deleted.push(id.to_owned());
            }
        }
        deleted
    }

    /// Move the turn with `id` to `index` of the path, as [`Chat::move_item`] does. The turn
    /// must be on the path.
    pub fn move_turn(&mut self, id: &str, index: usize) -> Result<()> {
        let from = (self.path().iter())
            .position(|turn| turn.id == id)
            .ok_or(Error::TurnNotFound)?;
        if index >= self.item_count() {
            return Err(Error::InvalidTurnIndex);
        }
        self.move_item(from, index);
        Ok(())
    }

    /// Put the conversation on the turn with `id`, on any branch, or with none on the chat
    /// itself, emptying the path; the next turn registered hangs from it. Changes nothing else.
    pub fn switch_leaf(&mut self, id: Option<&str>) -> Result<()> {
        if let Some(id) = id {
            self.find_turn(id)?;
        }
        self.state.leaf = id.map(str::to_owned);
        Ok(())
    }

    /// Label the turn with `id` with `label` trimmed, replacing any label it has; the label must
    /// be non-empty, at most 80 characters, and one line without control characters.
    pub fn label_turn(&mut self, id: &str, label: &str) -> Result<()> {
        let label = label.trim();
        check_label(label)?;
        let label = label.to_owned();
        self.change_turn(id, |turn| {
            turn.label = Some(label);
            turn.mark_modified();
        })
    }

    /// A new chat holding the path down to the turn with `turn_id`, each turn as it stands, its
    /// label and every alternate included, and this chat's name and settings, the turn its leaf.
    /// Refused while a generation streams into this chat.
    pub fn fork(&self, turn_id: &str) -> Result<Chat> {
        self.check_streamable()?;
        let mut turns = Vec::new();
        let mut step = Some(turn_id);
        while let Some(id) = step {
            let turn = self.find_turn(id)?;
            turns.push(turn.clone());
            step = turn.parent.as_deref();
        }
        turns.reverse();
        let mut chat = Chat::new(self.name.clone());
        chat.state = State {
            leaf: Some(turn_id.to_owned()),
            ..self.state.clone()
        };
        chat.turns = turns;
        Ok(chat)
    }

    /// Apply `change` to the turn with `id`, then mark the chat modified.
    fn change_turn(&mut self, id: &str, change: impl FnOnce(&mut Turn)) -> Result<()> {
        let index = self.turn_index(id)?;
        change(&mut self.turns[index]);
        self.mark_modified();
        Ok(())
    }

    pub fn enable_turn(&mut self, id: &str) -> Result<()> {
        self.change_turn(id, Turn::enable)
    }

    pub fn disable_turn(&mut self, id: &str) -> Result<()> {
        self.change_turn(id, Turn::disable)
    }

    /// Disable the turn with `id` if enabled, else enable it.
    pub fn toggle_turn(&mut self, id: &str) -> Result<()> {
        self.change_turn(id, Turn::toggle)
    }

    /// Make the previous alternate of the turn with `id` active, wrapping from the first to the
    /// last.
    pub fn cycle_turn_left(&mut self, id: &str) -> Result<()> {
        let index = self.turn_index(id)?;
        if self.turns[index].cycle_left() {
            self.mark_modified();
        }
        Ok(())
    }

    /// Make the next alternate of the turn with `id` active, wrapping from the last to the
    /// first.
    pub fn cycle_turn_right(&mut self, id: &str) -> Result<()> {
        let index = self.turn_index(id)?;
        if self.turns[index].cycle_right() {
            self.mark_modified();
        }
        Ok(())
    }

    /// Append `message` to the turn with `turn_id` as its active alternate.
    pub fn append_message(&mut self, turn_id: &str, message: Message) -> Result<()> {
        self.change_turn(turn_id, |turn| turn.append_item(message))
    }

    /// Apply `change` to the message with `id`, then mark its turn and the chat modified. A
    /// message `change` replaces with another takes its prompt snapshot with it.
    /// `change` is a message operation, such as [`Message::edit`] or
    /// [`ModelMessage::edit_reasoning`](super::ModelMessage::edit_reasoning), which marks the
    /// message itself.
    pub fn change_message<R>(
        &mut self,
        id: &str,
        change: impl FnOnce(&mut Message) -> R,
    ) -> Result<R> {
        let (turn, message) = self.message_position(id)?;
        let turn = &mut self.turns[turn];
        let result = change(&mut turn.alternates[message]);
        let replaced = turn.alternates[message].id() != id;
        turn.mark_modified();
        if replaced {
            self.prompt_snapshots.remove(id);
        }
        self.mark_modified();
        Ok(result)
    }

    /// Replace the content of the message with `id` with `content` formatted as the chat's
    /// context template sets, then mark it, its turn, and the chat modified.
    pub fn edit_message(&mut self, config: &Config, id: &str, content: &str) -> Result<()> {
        let content = apply_context_formatting(self.context_template(config)?, content, false);
        self.change_message(id, |message| message.edit(content))
    }

    /// Replace the reasoning of the model message with `id` with `reasoning`, then mark it, its
    /// turn, and the chat modified. A human message has no reasoning: it refuses, changing
    /// nothing.
    pub fn edit_reasoning(&mut self, id: &str, reasoning: String) -> Result<()> {
        if !matches!(self.find_message(id)?, Message::Model(_)) {
            return Err(Error::ReasoningNotModel);
        }
        self.change_message(id, |message| {
            if let Message::Model(message) = message {
                message.edit_reasoning(reasoning);
            }
        })
    }

    /// Delete the message with `id`, forgetting its prompt snapshot. Deleting a turn's only
    /// alternate unregisters the turn instead, as [`Chat::unregister_turn`] does, which a turn
    /// off the path refuses.
    /// Returns whether the turn was unregistered.
    pub fn delete_message(&mut self, id: &str) -> Result<bool> {
        let (turn, message) = self.message_position(id)?;
        if self.turns[turn].item_count() == 1 {
            let id = self.turns[turn].id.clone();
            self.take_out_of_path(&id)?;
            Ok(true)
        } else {
            self.turns[turn].delete_item(message);
            self.prompt_snapshots.remove(id);
            self.mark_modified();
            Ok(false)
        }
    }

    /// Cycle the turn holding the message with `id` with `cycle`, only if it is the tail turn.
    /// Returns its newly active message, or `None` when it is not the tail turn.
    fn swipe_message(
        &mut self,
        id: &str,
        cycle: fn(&mut Turn) -> bool,
    ) -> Result<Option<&Message>> {
        let (turn, _) = self.message_position(id)?;
        if self.leaf() != Some(self.turns[turn].id.as_str()) {
            return Ok(None);
        }
        if cycle(&mut self.turns[turn]) {
            self.mark_modified();
        }
        Ok(self.turns[turn].active())
    }

    /// Make the previous alternate of the message's turn active, only if that is the tail turn.
    /// Returns the newly active message, or `None` when the turn is not the tail turn.
    pub fn swipe_message_left(&mut self, id: &str) -> Result<Option<&Message>> {
        self.swipe_message(id, Turn::cycle_left)
    }

    /// Make the next alternate of the message's turn active, only if that is the tail turn.
    /// Returns the newly active message, or `None` when the turn is not the tail turn.
    pub fn swipe_message_right(&mut self, id: &str) -> Result<Option<&Message>> {
        self.swipe_message(id, Turn::cycle_right)
    }

    /// Name the chat `name` with its whitespace collapsed, which must leave it non-empty.
    pub fn rename(&mut self, name: &str) -> Result<()> {
        let name = collapse_extra_whitespace(name);
        if name.is_empty() {
            return Err(Error::NameRequired);
        }
        self.name = Some(name);
        self.mark_modified();
        Ok(())
    }

    /// The whitespace-collapsed content of the tail turn's active message, or empty.
    pub fn excerpt(&self) -> String {
        self.tail_turn()
            .and_then(Turn::active)
            .map(|message| collapse_extra_whitespace(message.content()))
            .unwrap_or_default()
    }

    /// Whole seconds spent generating the active messages, rounded half to even.
    pub fn duration(&self) -> u64 {
        let seconds: f64 = self
            .turns
            .iter()
            .filter_map(Turn::active)
            .map(Message::duration)
            .sum();
        seconds.round_ties_even() as u64
    }
}
