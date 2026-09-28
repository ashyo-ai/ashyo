//! The chat domain object: a chat's identity, times, settings state, and turns, with the
//! operations on them. A turn or message is reached through its chat by id; every mutation
//! marks modified up the chain, from message to turn to chat.
//!
//! The operations that remove turns or messages, move a turn, or rename the chat leave the chat
//! unsaved; the runtime's `unregister_turn`, `unregister_turns`, `delete_message`, `move_turn`,
//! and `rename_chat` run them and save it afterwards.

use std::collections::HashMap;
use std::sync::Arc;

use uuid::Uuid;

use super::container;
use super::{
    Error, Message, ParticipantSelection, Participants, Prompt, Result, SamplerSelection, Samplers,
    Selection, State, TemplateSelection, Timestamp, Turn,
};
use crate::config::{Config, Protocol, builtin};
use crate::context::{ItemIndex, Snapshot};
use crate::prompt::{apply_context_formatting, trim_whitespace};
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

/// `text` with every run of spaces, tabs, line feeds, carriage returns, and form feeds collapsed
/// to one space, and none at either end.
pub(crate) fn collapse_extra_whitespace(text: &str) -> String {
    text.split([' ', '\t', '\n', '\r', '\x0c'])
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

impl Chat {
    /// A chat with a fresh random (version 4) uuid, created now, without turns. It selects no
    /// connection or sampler preset and the shipped default of every other kind.
    pub fn new(name: Option<String>) -> Chat {
        Chat {
            id: Uuid::new_v4().to_string(),
            name,
            time_created: Timestamp::now(),
            time_modified: None,
            time_saved: None,
            state: State {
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
            },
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

    /// The number of turns.
    pub fn item_count(&self) -> usize {
        self.turns.len()
    }

    fn turn_index(&self, id: &str) -> Result<usize> {
        self.turns
            .iter()
            .position(|turn| turn.id == id)
            .ok_or(Error::TurnNotFound)
    }

    /// The turn with `id`.
    pub fn find_turn(&self, id: &str) -> Result<&Turn> {
        Ok(&self.turns[self.turn_index(id)?])
    }

    /// The indices of the turn holding the message with `id` and of the message in it.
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

    /// The last turn.
    pub fn tail_turn(&self) -> Option<&Turn> {
        self.turns.last()
    }

    /// Stamp `time_modified` with now.
    pub fn mark_modified(&mut self) {
        self.time_modified = Some(Timestamp::now());
    }

    /// Insert `turn` at `index`. Panics if `index` exceeds the turn count.
    pub fn insert_item(&mut self, index: usize, turn: Turn) {
        container::insert(&mut self.turns, &mut None, index, turn);
        self.mark_modified();
    }

    /// Remove and return the turn at `index`, forgetting its messages' prompt snapshots. Panics
    /// if `index` is out of range.
    pub fn delete_item(&mut self, index: usize) -> Turn {
        let turn = container::delete(&mut self.turns, &mut None, index);
        for message in &turn.alternates {
            self.prompt_snapshots.remove(message.id());
        }
        self.mark_modified();
        turn
    }

    /// Append `turn`.
    pub fn append_item(&mut self, turn: Turn) {
        container::append(&mut self.turns, &mut None, turn);
        self.mark_modified();
    }

    /// Move the turn at `from` to `to`. Moving a turn onto its own index changes nothing.
    /// Panics if either index is out of range.
    pub fn move_item(&mut self, from: usize, to: usize) {
        if container::relocate(&mut self.turns, &mut None, from, to) {
            self.mark_modified();
        }
    }

    /// Append `turn`.
    pub fn register_turn(&mut self, turn: Turn) {
        self.append_item(turn);
    }

    /// Remove and return the turn with `id`.
    pub fn unregister_turn(&mut self, id: &str) -> Result<Turn> {
        let index = self.turn_index(id)?;
        Ok(self.delete_item(index))
    }

    /// Remove each turn whose id is in `ids`, skipping ids of no turn. Returns the ids removed.
    pub fn unregister_turns(&mut self, ids: &[&str]) -> Vec<String> {
        let mut deleted = Vec::new();
        for &id in ids {
            if let Ok(index) = self.turn_index(id) {
                self.delete_item(index);
                deleted.push(id.to_owned());
            }
        }
        deleted
    }

    /// Move the turn with `id` to `index`.
    pub fn move_turn(&mut self, id: &str, index: usize) -> Result<()> {
        let from = self.turn_index(id)?;
        if index >= self.item_count() {
            return Err(Error::InvalidTurnIndex);
        }
        self.move_item(from, index);
        Ok(())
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
    /// alternate unregisters the turn.
    /// Returns whether the turn was unregistered.
    pub fn delete_message(&mut self, id: &str) -> Result<bool> {
        let (turn, message) = self.message_position(id)?;
        if self.turns[turn].item_count() == 1 {
            self.delete_item(turn);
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
        if turn + 1 != self.item_count() {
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
