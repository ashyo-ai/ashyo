use std::cell::{Ref, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use uuid::Uuid;

use super::load::{Tally, Unloaded};
use super::{
    Error, Message, ParticipantSelection, Participants, Prompt, Result, SamplerSelection, Samplers, Selection, State,
    TemplateSelection, Timestamp, TreeViewKind, Turn, Unsaved,
};
use crate::config::{Config, Protocol, builtin};
use crate::context::{Snapshot, hash_context_content};
use crate::prompt::apply_context_formatting;
use crate::text::{WHITESPACE, trim_whitespace, width};
use crate::transport::Request;

#[derive(Debug, Clone, PartialEq)]
pub struct Chat {
    pub id: String,
    pub name: Option<String>,
    pub time_created: Timestamp,
    pub time_modified: Option<Timestamp>,
    pub time_saved: Option<Timestamp>,
    pub state: State,
    pub turns: Arc<Vec<Turn>>,
    pub streaming: bool,
    pub active_request: Option<Arc<Request>>,
    pub prompt_snapshots: HashMap<String, Arc<Snapshot>>,
    pub prompt_total: Option<i64>,
    pub opening: u64,
    pub unsaved: Unsaved,
    pub placement: Placement,
    pub tally: Tally,
    pub revision: Revision,
    pub unloaded: Option<Unloaded>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Branched {
    pub from: usize,
    pub copies: Vec<(String, String)>,
}

#[derive(Debug, Default)]
pub struct Placement(RefCell<Option<Arc<Placed>>>);

#[derive(Debug)]
struct Placed {
    count: usize,
    above: usize,
    leaf: Option<String>,
    at: HashMap<String, usize>,
    depths: Vec<usize>,
    path: Vec<usize>,
}

pub(super) trait Linked {
    fn id(&self) -> &str;
    fn parent_id(&self) -> Option<&str>;
}

impl Linked for Turn {
    fn id(&self) -> &str {
        &self.id
    }

    fn parent_id(&self) -> Option<&str> {
        self.parent.as_deref()
    }
}

impl Linked for (&str, Option<&str>) {
    fn id(&self) -> &str {
        self.0
    }

    fn parent_id(&self) -> Option<&str> {
        self.1
    }
}

impl Placement {
    pub(super) fn new<T: Linked>(turns: &[T]) -> Placement {
        Placement(RefCell::new(Some(Arc::new(Placed::new(turns, None, 0)))))
    }
}

impl Clone for Placement {
    fn clone(&self) -> Placement {
        Placement(RefCell::new(self.0.borrow().clone()))
    }
}

impl PartialEq for Placement {
    fn eq(&self, _: &Placement) -> bool {
        true
    }
}

static REVISIONS: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy)]
pub struct Revision(u64);

impl Default for Revision {
    fn default() -> Revision {
        Revision(REVISIONS.fetch_add(1, Ordering::Relaxed))
    }
}

impl PartialEq for Revision {
    fn eq(&self, _: &Revision) -> bool {
        true
    }
}

impl Placed {
    fn new<T: Linked>(turns: &[T], leaf: Option<&str>, above: usize) -> Placed {
        let at: HashMap<String, usize> =
            (turns.iter().enumerate()).map(|(index, turn)| (turn.id().to_owned(), index)).collect();
        let parent = |index: usize| turns[index].parent_id().and_then(|id| at.get(id)).copied();
        let mut depths = vec![0; turns.len()];
        let mut chain = Vec::new();
        for start in 0..turns.len() {
            let mut step = Some(start);
            while let Some(index) = step.filter(|&index| depths[index] == 0) {
                (depths[index], step) = (usize::MAX, parent(index));
                chain.push(index);
            }
            let unread = |index: &usize| turns[*index].parent_id().is_some().then_some(above);
            let placed = step.map(|index| depths[index]).filter(|&depth| depth < usize::MAX);
            let base = placed.unwrap_or_else(|| chain.last().and_then(unread).unwrap_or(0));
            for (above, index) in chain.drain(..).rev().enumerate() {
                depths[index] = base + above + 1;
            }
        }
        let mut path = Vec::new();
        let mut step = leaf.and_then(|id| at.get(id)).copied();
        while let Some(index) = step {
            path.push(index);
            step = parent(index);
        }
        path.reverse();
        #[cfg(test)]
        PLACEMENTS.with(|count| count.set(count.get() + 1));
        Placed { count: turns.len(), above, leaf: leaf.map(str::to_owned), at, depths, path }
    }

    fn merge(&mut self, turns: &[Turn], above: usize) -> bool {
        if self.above != above + turns.len() {
            return false;
        }
        let from = self.count;
        for (offset, turn) in turns.iter().enumerate() {
            self.at.insert(turn.id.clone(), from + offset);
        }
        self.depths.extend((1..=turns.len()).map(|depth| above + depth));
        self.path.splice(0..0, from..from + turns.len());
        (self.count, self.above) = (from + turns.len(), above);
        true
    }

    fn extend(&mut self, turn: &Turn, leads: bool) {
        let parent = turn.parent.as_deref().and_then(|id| self.at.get(id));
        self.depths.push(parent.map_or(0, |&index| self.depths[index]) + 1);
        self.at.insert(turn.id.clone(), self.count);
        if leads {
            self.path.push(self.count);
            self.leaf = Some(turn.id.clone());
        }
        self.count += 1;
    }
}

#[cfg(test)]
thread_local! {
    static PLACEMENTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub const LABEL_LIMIT: usize = 48;

fn one_line(label: &str) -> bool {
    !label.is_empty() && !label.chars().any(char::is_control)
}

fn check_label(label: &str) -> Result<()> {
    if label.is_empty() {
        return Err(Error::LabelRequired);
    }
    let columns = width(label);
    if columns > LABEL_LIMIT {
        return Err(Error::LabelTooLong { width: columns });
    }
    if !one_line(label) {
        return Err(Error::LabelNotOneLine { label: label.to_owned() });
    }
    Ok(())
}

pub fn collapse_extra_whitespace(text: &str) -> String {
    text.split(WHITESPACE).filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ")
}

fn selection() -> Selection {
    Selection { preset: None, overrides: Default::default() }
}

fn sampler_selection() -> SamplerSelection {
    SamplerSelection { preset: None, overrides: Default::default() }
}

fn template_selection(name: &str) -> TemplateSelection {
    TemplateSelection { preset: Some(name.to_owned()) }
}

fn participant_selection(name: &str) -> ParticipantSelection {
    ParticipantSelection { preset: name.to_owned(), overrides: Default::default() }
}

impl Default for State {
    fn default() -> State {
        State {
            connection: selection(),
            samplers: Samplers { chat_completions: sampler_selection(), text_completions: sampler_selection() },
            prompt: Prompt {
                system_prompt: Selection { preset: Some(builtin::DEFAULT_SYSTEM_PROMPT.to_owned()), ..selection() },
                context_template: template_selection(builtin::DEFAULT_CONTEXT_TEMPLATE),
                instruct_template: template_selection(builtin::DEFAULT_INSTRUCT_TEMPLATE),
            },
            participants: Participants {
                persona: participant_selection(builtin::DEFAULT_PERSONA),
                character: participant_selection(builtin::DEFAULT_CHARACTER),
            },
            leaf: None,
            tree_view: TreeViewKind::All,
        }
    }
}

impl Chat {
    pub fn new(name: Option<String>) -> Chat {
        Chat {
            id: Uuid::new_v4().to_string(),
            name,
            time_created: Timestamp::now(),
            time_modified: None,
            time_saved: None,
            state: State::default(),
            turns: Arc::default(),
            streaming: false,
            active_request: None,
            prompt_snapshots: HashMap::new(),
            prompt_total: None,
            opening: 0,
            unsaved: Unsaved::fresh(),
            placement: Placement::default(),
            tally: Tally::default(),
            revision: Revision::default(),
            unloaded: None,
        }
    }

    pub fn without_turns(&self) -> Chat {
        let (id, name, state) = (self.id.clone(), self.name.clone(), self.state.clone());
        Chat { id, name, state, opening: self.opening, ..Chat::new(None) }
    }

    pub fn check_streamable(&self) -> Result<()> {
        if self.streaming {
            return Err(Error::StreamingInProgress);
        }
        if self.unloaded.as_ref().is_some_and(Unloaded::partial) {
            return Err(Error::StillLoading);
        }
        Ok(())
    }

    pub fn check_loaded(&self) -> Result<()> {
        self.check_streamable()?;
        match self.unloaded {
            Some(_) => Err(Error::StillLoading),
            None => Ok(()),
        }
    }

    pub fn path_read(&self) -> bool {
        self.unloaded.as_ref().is_none_or(|unloaded| unloaded.path)
    }

    pub fn above(&self) -> usize {
        self.unloaded.as_ref().map_or(0, |unloaded| unloaded.above)
    }

    pub fn check_continuable(&self, config: &Config, turn: &Turn, message: &Message) -> Result<()> {
        if !self.protocol(config).is_some_and(Protocol::continues_message) {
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

    pub fn leaf(&self) -> Option<&str> {
        self.state.leaf.as_deref()
    }

    fn placed(&self) -> Ref<'_, Placed> {
        let fresh = |placed: &Placed| {
            placed.count == self.turns.len() && placed.above == self.above() && placed.leaf.as_deref() == self.leaf()
        };
        if !self.placement.0.borrow().as_deref().is_some_and(fresh) {
            self.placement.0.replace(Some(Arc::new(Placed::new(&self.turns, self.leaf(), self.above()))));
        }
        Ref::map(self.placement.0.borrow(), |placed| &**placed.as_ref().expect("the placement was just made"))
    }

    pub(super) fn place_merged(&mut self, from: usize) {
        let (above, count) = (self.above(), self.turns.len());
        let leaf = self.state.leaf.as_deref();
        let fresh = |placed: &&mut Placed| placed.count == from && placed.leaf.as_deref() == leaf;
        let placed = self.placement.0.get_mut().as_mut().and_then(Arc::get_mut).filter(fresh);
        if !placed.is_some_and(|placed| placed.merge(&self.turns[from..count], above)) {
            self.displace();
        }
    }

    pub(super) fn displace(&self) {
        self.placement.0.take();
    }

    pub(super) fn land_placement(&mut self, placement: Placement, from: usize, path: Vec<usize>) {
        let placed = placement.0.into_inner().and_then(Arc::into_inner).map(|mut placed| {
            for turn in &self.turns[from..] {
                placed.extend(turn, false);
            }
            (placed.path, placed.leaf) = (path, self.state.leaf.clone());
            Arc::new(placed)
        });
        self.placement = Placement(RefCell::new(placed));
    }

    pub fn revision(&self) -> u64 {
        self.revision.0
    }

    pub(super) fn turns_mut(&mut self) -> &mut Vec<Turn> {
        self.revision = Revision::default();
        Arc::make_mut(&mut self.turns)
    }

    pub(super) fn path_indices(&self) -> Vec<usize> {
        self.placed().path.clone()
    }

    pub fn path(&self) -> Vec<&Turn> {
        (self.placed().path.iter()).map(|&index| &self.turns[index]).collect()
    }

    pub fn item_count(&self) -> usize {
        self.placed().path.len() + self.above()
    }

    pub(super) fn turn_index(&self, id: &str) -> Result<usize> {
        let placed = |chat: &Chat| chat.placed().at.get(id).copied().filter(|&index| chat.turns[index].id == id);
        if let Some(index) = placed(self) {
            return Ok(index);
        }
        self.displace();
        placed(self).ok_or(Error::TurnNotFound)
    }

    pub fn find_turn(&self, id: &str) -> Result<&Turn> {
        Ok(&self.turns[self.turn_index(id)?])
    }

    pub fn index_under(&self, parent: Option<&str>) -> usize {
        let Some(index) = parent.and_then(|id| self.turn_index(id).ok()) else {
            return 0;
        };
        self.placed().depths[index]
    }

    pub fn turn_position(&self, id: &str) -> Result<usize> {
        let index = self.turn_index(id)?;
        Ok(self.placed().depths[index] - 1)
    }

    pub(crate) fn loaded_turn(&self, id: &str) -> Option<&Turn> {
        let index = self.placed().at.get(id).copied()?;
        Some(&self.turns[index]).filter(|turn| turn.id == id)
    }

    fn message_position(&self, id: &str) -> Result<(usize, usize)> {
        self.turns
            .iter()
            .enumerate()
            .rev()
            .find_map(|(turn, t)| t.message_index(id).map(|message| (turn, message)))
            .ok_or(Error::MessageNotFound)
    }

    pub fn find_message(&self, id: &str) -> Result<&Message> {
        let (turn, message) = self.message_position(id)?;
        Ok(&self.turns[turn].alternates[message])
    }

    pub fn find_message_mut(&mut self, id: &str) -> Result<&mut Message> {
        let (turn, message) = self.message_position(id)?;
        self.unsaved.change(&self.turns[turn].id);
        Ok(&mut self.turns_mut()[turn].alternates[message])
    }

    pub fn stamp_message(&mut self, id: &str, tokens: u64, hash: String) -> bool {
        let Ok((turn, message)) = self.message_position(id) else {
            return false;
        };
        if hash_context_content(self.turns[turn].alternates[message].content()) != hash {
            return false;
        }
        self.unsaved.change(&self.turns[turn].id);
        self.turns_mut()[turn].alternates[message].stamp_content_tokens(tokens, hash);
        true
    }

    pub fn stamp_content_tokens(&mut self, stamps: &HashMap<String, (u64, String)>) {
        let stamped: Vec<(usize, usize, u64, &String)> = (self.turns.iter().enumerate())
            .flat_map(|(turn, t)| {
                (t.alternates.iter().enumerate()).filter_map(move |(message, m)| {
                    let (tokens, hash) = stamps.get(m.id())?;
                    (hash_context_content(m.content()) == *hash).then_some((turn, message, *tokens, hash))
                })
            })
            .collect();
        if stamped.is_empty() {
            return;
        }
        let turns = self.turns_mut();
        for &(turn, message, tokens, hash) in &stamped {
            turns[turn].alternates[message].stamp_content_tokens(tokens, hash.clone());
        }
        for (turn, ..) in stamped {
            self.unsaved.change(&self.turns[turn].id);
        }
    }

    pub fn message_turn(&self, id: &str) -> Result<&Turn> {
        let (turn, _) = self.message_position(id)?;
        Ok(&self.turns[turn])
    }

    pub fn tail_turn(&self) -> Option<&Turn> {
        self.leaf().and_then(|id| self.find_turn(id).ok())
    }

    pub fn mark_modified(&mut self) {
        self.time_modified = Some(Timestamp::now());
    }

    pub(super) fn hangs_from(&self, id: &str) -> bool {
        (self.turns.iter()).any(|turn| turn.parent.as_deref() == Some(id))
    }

    pub(super) fn remove_turn(&mut self, index: usize) -> Turn {
        self.displace();
        let turn = self.turns_mut().remove(index);
        self.unsaved.remove(&turn.id);
        for message in &turn.alternates {
            self.prompt_snapshots.remove(message.id());
        }
        turn
    }

    pub fn append_item(&mut self, mut turn: Turn) {
        turn.parent = self.state.leaf.replace(turn.id.clone());
        self.push_turn(turn);
        self.mark_modified();
    }

    fn push_turn(&mut self, turn: Turn) {
        let leads = self.leaf() == Some(turn.id.as_str());
        let before = if leads { turn.parent.as_deref() } else { self.state.leaf.as_deref() };
        let fresh = |placed: &&mut Placed| {
            placed.count == self.turns.len() && placed.leaf.as_deref() == before && !placed.at.contains_key(&turn.id)
        };
        match self.placement.0.get_mut().as_mut().and_then(Arc::get_mut).filter(fresh) {
            Some(placed) => placed.extend(&turn, leads),
            None => self.displace(),
        }
        self.unsaved.append(&turn.id);
        self.turns_mut().push(turn);
    }

    fn copy_turn(&mut self, turn: Turn) -> Turn {
        let sources: Vec<String> = turn.alternates.iter().map(|message| message.id().to_owned()).collect();
        let copy = turn.copied();
        for (source, made) in sources.iter().zip(&copy.alternates) {
            if let Some(snapshot) = self.prompt_snapshots.get(source) {
                self.prompt_snapshots.insert(made.id().to_owned(), Arc::clone(snapshot));
            }
            self.unsaved.copy(made.id(), source);
        }
        copy
    }

    fn path_positions(&self, path: &[usize], ids: &[&str]) -> Vec<usize> {
        let ids: HashSet<&str> = ids.iter().copied().collect();
        (path.iter().enumerate())
            .filter(|&(_, &index)| ids.contains(self.turns[index].id.as_str()))
            .map(|(at, _)| at)
            .collect()
    }

    fn branch_off(&mut self, path: &[usize], from: usize, tail: Vec<Turn>) -> Branched {
        let leaf = from.checked_sub(1).map(|above| self.turns[path[above]].id.clone());
        let current = self.state.leaf.as_deref();
        let fresh = |placed: &&mut Placed| placed.count == self.turns.len() && placed.leaf.as_deref() == current;
        match self.placement.0.get_mut().as_mut().and_then(Arc::get_mut).filter(fresh) {
            Some(placed) => {
                placed.path.truncate(from);
                placed.leaf.clone_from(&leaf);
            }
            None => self.displace(),
        }
        self.state.leaf = leaf;
        let mut copies = Vec::with_capacity(tail.len());
        for turn in tail {
            let original = turn.id.clone();
            let mut copy = self.copy_turn(turn);
            copies.push((original, copy.id.clone()));
            copy.parent = self.state.leaf.replace(copy.id.clone());
            self.push_turn(copy);
        }
        self.mark_modified();
        Branched { from, copies }
    }

    pub fn delete_turns(&mut self, ids: &[&str]) -> Result<Branched> {
        let path = self.path_indices();
        let deleted = self.path_positions(&path, ids);
        let &from = deleted.first().ok_or(Error::TurnNotFound)?;
        let kept = (from..path.len()).filter(|at| deleted.binary_search(at).is_err());
        let tail = kept.map(|at| self.turns[path[at]].clone()).collect();
        Ok(self.branch_off(&path, from, tail))
    }

    pub fn delete_message(&mut self, id: &str) -> Result<Branched> {
        let (index, message) = self.message_position(id)?;
        let path = self.path_indices();
        let from = path.iter().position(|&at| at == index).ok_or(Error::TurnNotFound)?;
        if self.turns[index].item_count() == 1 {
            let turn = self.turns[index].id.clone();
            return self.delete_turns(&[&turn]);
        }
        let mut tail: Vec<Turn> = path[from..].iter().map(|&at| self.turns[at].clone()).collect();
        tail[0].delete_item(message);
        Ok(self.branch_off(&path, from, tail))
    }

    pub fn move_turns(&mut self, ids: &[&str], index: usize) -> Result<Branched> {
        let path = self.path_indices();
        let run = self.path_positions(&path, ids);
        let (Some(&first), Some(&last)) = (run.first(), run.last()) else {
            return Err(Error::TurnNotFound);
        };
        if run.len() < ids.len() {
            return Err(Error::TurnNotFound);
        }
        let count = run.len();
        if last + 1 - first != count || index + count > path.len() {
            return Err(Error::InvalidTurnIndex);
        }
        if index == first {
            return Ok(Branched { from: path.len(), copies: Vec::new() });
        }
        let (from, end) = (first.min(index), first.max(index) + count);
        let mut order: Vec<usize> = (from..path.len()).collect();
        let moved: Vec<usize> = order.drain(first - from..first - from + count).collect();
        order.splice(index - from..index - from, moved);
        let tail = (order.iter().enumerate())
            .map(|(offset, &at)| {
                let mut turn = self.turns[path[at]].clone();
                if from + offset < end {
                    turn.mark_moved();
                }
                turn
            })
            .collect();
        Ok(self.branch_off(&path, from, tail))
    }

    pub fn register_turn(&mut self, turn: Turn) {
        self.append_item(turn);
    }

    pub fn register_reply(&mut self, turn: Turn) {
        let parent = turn.parent.as_deref();
        if parent == self.leaf() || parent.is_some_and(|id| self.find_turn(id).is_err()) {
            self.register_turn(turn);
        } else {
            self.push_turn(turn);
            self.mark_modified();
        }
    }

    pub fn switch_leaf(&mut self, id: Option<&str>) -> Result<()> {
        if let Some(id) = id {
            self.find_turn(id)?;
        }
        if self.leaf() != id {
            self.state.leaf = id.map(str::to_owned);
            self.unsaved.change_state();
        }
        Ok(())
    }

    pub fn set_tree_view(&mut self, kind: TreeViewKind) {
        if self.state.tree_view != kind {
            self.state.tree_view = kind;
            self.unsaved.change_state();
        }
    }

    pub fn label_turn(&mut self, id: &str, label: &str) -> Result<()> {
        let label = label.trim();
        check_label(label)?;
        if self.find_turn(id)?.label.as_deref() == Some(label) {
            return Ok(());
        }
        let label = label.to_owned();
        self.change_turn(id, |turn| {
            turn.label = Some(label);
            turn.mark_modified();
        })
    }

    pub fn clear_label(&mut self, id: &str) -> Result<()> {
        if self.find_turn(id)?.label.is_none() {
            return Ok(());
        }
        self.change_turn(id, |turn| {
            turn.label = None;
            turn.mark_modified();
        })
    }

    pub fn fork(&self, turn_id: &str) -> Result<Chat> {
        self.check_loaded()?;
        let mut turns = Vec::new();
        let mut step = Some(turn_id);
        while let Some(id) = step {
            let turn = self.find_turn(id)?;
            turns.push(turn.clone());
            step = turn.parent.as_deref();
        }
        turns.reverse();
        Ok(Chat {
            state: State { leaf: Some(turn_id.to_owned()), ..self.state.clone() },
            turns: Arc::new(turns),
            ..Chat::new(self.name.clone())
        })
    }

    fn change_turn(&mut self, id: &str, change: impl FnOnce(&mut Turn)) -> Result<()> {
        let index = self.turn_index(id)?;
        change(&mut self.turns_mut()[index]);
        self.unsaved.change(id);
        self.mark_modified();
        Ok(())
    }

    pub fn toggle_turn(&mut self, id: &str) -> Result<()> {
        self.change_turn(id, Turn::toggle)
    }

    pub fn cycle_turn_left(&mut self, id: &str) -> Result<()> {
        let index = self.turn_index(id)?;
        if self.turns_mut()[index].cycle_left() {
            self.unsaved.change(id);
            self.mark_modified();
        }
        Ok(())
    }

    pub fn cycle_turn_right(&mut self, id: &str) -> Result<()> {
        let index = self.turn_index(id)?;
        if self.turns_mut()[index].cycle_right() {
            self.unsaved.change(id);
            self.mark_modified();
        }
        Ok(())
    }

    pub fn append_message(&mut self, turn_id: &str, message: Message) -> Result<()> {
        self.change_turn(turn_id, |turn| turn.append_item(message))
    }

    pub fn change_message<R>(&mut self, id: &str, change: impl FnOnce(&mut Message) -> R) -> Result<R> {
        let (turn, message) = self.message_position(id)?;
        self.revision = Revision::default();
        let turn = &mut Arc::make_mut(&mut self.turns)[turn];
        let result = change(&mut turn.alternates[message]);
        let replaced = turn.alternates[message].id() != id;
        turn.mark_modified();
        self.unsaved.change(&turn.id);
        if replaced {
            self.prompt_snapshots.remove(id);
        }
        self.mark_modified();
        Ok(result)
    }

    pub fn edit_message(&mut self, config: &Config, id: &str, content: &str) -> Result<()> {
        let content = apply_context_formatting(self.context_template(config)?, content, false);
        self.change_message(id, |message| message.edit(content))
    }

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

    pub fn rename(&mut self, name: &str) -> Result<()> {
        let name = collapse_extra_whitespace(name);
        if name.is_empty() {
            return Err(Error::NameRequired);
        }
        self.name = Some(name);
        self.mark_modified();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::HumanMessage;

    fn said(chat: &Chat, parent: Option<&str>) -> Turn {
        let turn = Turn::new(Message::Human(HumanMessage::new(chat, &Config::default(), "Hi.".to_owned())));
        Turn { parent: parent.map(str::to_owned), ..turn }
    }

    type Answers<'a> = (Vec<&'a str>, usize, Vec<(Option<usize>, Option<&'a str>, usize, Option<usize>)>);

    fn answers(chat: &Chat) -> Answers<'_> {
        let path = chat.path().into_iter().map(|turn| turn.id.as_str()).collect();
        let each = (chat.turns.iter().map(|turn| turn.id.as_str()))
            .map(|id| {
                let found = chat.find_turn(id).ok().map(|turn| turn.id.as_str());
                (chat.turn_index(id).ok(), found, chat.index_under(Some(id)), chat.turn_position(id).ok())
            })
            .collect();
        (path, chat.item_count(), each)
    }

    fn check(chat: &Chat, builds: usize, what: &str) {
        let before = PLACEMENTS.with(std::cell::Cell::get);
        let answered = answers(chat);
        assert_eq!(PLACEMENTS.with(std::cell::Cell::get) - before, builds, "{what}");
        let rebuilt = chat.clone();
        rebuilt.displace();
        assert_eq!(answers(&rebuilt), answered, "{what}");
    }

    #[test]
    fn an_append_extends_a_fresh_unshared_placement_as_a_rebuild_would_place_it() {
        let mut chat = Chat::new(None);
        for _ in 0..3 {
            chat.register_turn(said(&chat, None));
        }
        let first = chat.turns[0].id.clone();
        chat.path();
        chat.register_turn(said(&chat, None));
        check(&chat, 0, "a user turn");
        chat.register_reply(said(&chat, chat.leaf()));
        check(&chat, 0, "a reply at the leaf");
        chat.register_reply(said(&chat, Some(&first)));
        check(&chat, 0, "a reply off the leaf");
        let clone = chat.clone();
        let kept = answers(&clone);
        chat.register_turn(said(&chat, None));
        assert_eq!(answers(&clone), kept, "a clone keeps its placement");
        check(&chat, 1, "a shared placement");
        drop(clone);
        chat.switch_leaf(Some(&first)).unwrap();
        chat.register_turn(said(&chat, None));
        check(&chat, 1, "a stale placement");
    }

    fn saved(chat: &mut Chat, name: &str) -> std::path::PathBuf {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/chat").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("chat.db");
        chat.save(&path).unwrap();
        path
    }

    #[test]
    fn a_chat_read_path_first_lands_its_turns_as_a_reopen_reads_them() {
        let by = |name: &str, parent: Option<&str>| {
            let message = HumanMessage::with_participant(crate::chat::Role::User, name.to_owned(), "Hi.".to_owned());
            Turn { parent: parent.map(str::to_owned), ..Turn::new(Message::Human(message)) }
        };
        let mut chat = Chat::new(None);
        for _ in 0..6 {
            chat.register_turn(said(&chat, None));
        }
        let fork = chat.turns[2].id.clone();
        chat.register_reply(by("Bea", Some(&fork)));
        chat.register_turn(by("Cid", None));
        let path = saved(&mut chat, "parts");
        let whole = Chat::from_bundle(crate::chat::Bundle::open(&path).unwrap());
        let (mut read, reader) = Chat::open(&path, &Config::default(), 2, |_| false).unwrap();
        let mut reader = reader.expect("more to read");
        let positions = |chat: &Chat| chat.path().iter().map(|turn| chat.turn_position(&turn.id).unwrap()).collect();
        assert_eq!((positions(&read), read.item_count()), (vec![5, 6], 7), "the last two turns, numbered");
        assert_eq!((reader.read(), read.meta().turn_count), (2, 7), "read no further than asked");
        assert!(matches!(read.check_streamable(), Err(Error::StillLoading)), "changes wait for the path");
        while let Some(batch) = reader.next(2).unwrap() {
            read.merge(batch);
            check(&read, 0, "a merged batch extends the placement as a rebuild would place it");
        }
        read.register_turn(said(&read, None));
        while reader.branches(1).unwrap() {}
        read.finish_load(reader).unwrap();
        check(&read, 0, "landed with its turns placed");
        assert_eq!(read.turns[..whole.turns.len()], whole.turns[..], "the file's turns in its order, then the new one");
        let tallied = crate::chat::READ_TURNS.with(std::cell::Cell::get);
        let personas = read.meta().personas;
        assert_eq!(crate::chat::READ_TURNS.with(std::cell::Cell::get), tallied, "landed with its tally");
        read.save(&path).unwrap();
        let reopened = Chat::load(&path, &Config::default()).unwrap();
        assert_eq!((&reopened.turns, reopened.meta().personas), (&read.turns, personas), "as a reopen reads it");
    }

    #[test]
    fn a_lone_greeting_replaced_while_the_branches_load_goes_at_their_end_or_close_unless_a_branch_hangs_from_it() {
        let mut config = Config::default();
        for name in ["Hoot", "Nyx"] {
            let values = serde_json::json!({"description": "Bird.", "greetings": [format!("{name} says hi.")]});
            config.create_item(crate::config::Kind::Character, None, name, values.as_object().unwrap()).unwrap();
        }
        for (hung, ending) in
            [false, true].into_iter().flat_map(|hung| ["landed", "closed", "failed"].map(|e| (hung, e)))
        {
            let what = format!("{ending}, hung {hung}");
            let mut chat = Chat::new(None);
            let hello =
                HumanMessage::with_participant(crate::chat::Role::Assistant, "Ann".to_owned(), "Hi.".to_owned());
            chat.register_turn(Turn::new(Message::Human(hello)));
            let greeting = chat.turns[0].id.clone();
            chat.switch_leaf(hung.then_some(greeting.as_str())).unwrap();
            chat.register_turn(said(&chat, None));
            chat.switch_leaf(Some(&greeting)).unwrap();
            let path = saved(&mut chat, &format!("greeting-{ending}-{hung}"));
            let (mut read, reader) = Chat::open(&path, &config, 1, |_| false).unwrap();
            let mut reader = reader.expect("a branch to read");
            for name in ["Hoot", "Nyx"] {
                read.update_settings(&mut config, &crate::settings_patch!(character: Some(name.to_owned()))).unwrap();
            }
            let shown: Vec<&str> = read.path().iter().map(|turn| turn.alternates[0].content()).collect();
            assert_eq!((shown, read.turns.len()), (vec!["Nyx says hi."], 2), "{what}: replaced at once");
            match ending {
                "landed" => {
                    while reader.branches(1).unwrap() {}
                    read.finish_load(reader).unwrap();
                    check(&read, 0, "landed with its turns placed");
                    assert_eq!(read.find_turn(&greeting).is_ok(), hung, "{what}: kept only as a branch");
                }
                _ => {
                    if let Some(unloaded) = read.unloaded.as_mut() {
                        unloaded.failed = ending == "failed";
                    }
                    read.close_load();
                }
            }
            read.save(&path).unwrap();
            let reopened = Chat::load(&path, &config).unwrap();
            let kept = hung || ending == "failed";
            assert_eq!(reopened.find_turn(&greeting).is_ok(), kept, "{what}: as a reopen reads it");
            let (stored, meta) = (crate::chat::listing(&path).unwrap(), reopened.meta());
            assert_eq!((stored.personas, stored.characters), (meta.personas, meta.characters), "{what}: its names");
            if ending == "landed" {
                assert_eq!(reopened.turns, read.turns, "{what}: the landed turns as a reopen reads them");
            }
        }
    }

    #[test]
    fn a_chat_read_in_parts_counts_its_paths_duration_and_saves_a_stored_one_that_is_off() {
        let timed = |chat: &Chat, parent: Option<&str>, seconds: f64| {
            let mut message = crate::chat::ModelMessage::new(chat, &Config::default());
            message.content_duration = seconds;
            Turn { parent: parent.map(str::to_owned), ..Turn::new(Message::Model(message)) }
        };
        let mut chat = Chat::new(None);
        for _ in 0..4 {
            chat.register_turn(timed(&chat, None, 1.0));
        }
        let fork = chat.turns[1].id.clone();
        chat.register_reply(timed(&chat, Some(&fork), 10.0));
        let path = saved(&mut chat, "duration");
        rusqlite::Connection::open(&path).unwrap().execute("UPDATE chat SET duration = 14", []).unwrap();
        let (mut read, reader) = Chat::open(&path, &Config::default(), 2, |_| false).unwrap();
        let mut reader = reader.expect("more to read");
        assert_eq!(read.meta().duration, 14, "the stored total stands for what is unread");
        while let Some(batch) = reader.next(2).unwrap() {
            let path_read = batch.path_read;
            read.merge(batch);
            assert!(!path_read || read.meta().duration == 4, "the path's own once it is in");
        }
        assert!(!read.unsaved());
        while reader.branches(2).unwrap() {}
        read.finish_load(reader).unwrap();
        assert!(read.unsaved(), "a stored Duration that is off is saved at the next tick");
        read.save(&path).unwrap();
        assert!(!Chat::load(&path, &Config::default()).unwrap().unsaved(), "one that is right is not");
    }

    #[test]
    fn a_batch_stamps_each_message_whose_content_it_counted_and_marks_only_their_turns() {
        let mut chat = Chat::new(None);
        for _ in 0..4 {
            chat.register_turn(said(&chat, None));
        }
        chat.append_message(
            &chat.turns[1].id.clone(),
            Message::Human(HumanMessage::new(&chat, &Config::default(), "Hey.".to_owned())),
        )
        .unwrap();
        chat.unsaved = Unsaved::default();
        let id = |turn: usize, message: usize| chat.turns[turn].alternates[message].id().to_owned();
        let hi = hash_context_content("Hi.");
        let stale =
            HashMap::from([(id(2, 0), (5, hash_context_content("Bye."))), ("unknown".to_owned(), (6, hi.clone()))]);
        let mut stamps = stale.clone();
        stamps.extend([(id(0, 0), (3, hi.clone())), (id(1, 0), (4, hi.clone()))]);
        let (shared, revision) = (chat.clone(), chat.revision());
        chat.stamp_content_tokens(&stale);
        assert!(
            Arc::ptr_eq(&chat.turns, &shared.turns) && chat.revision() == revision,
            "nothing stamped, nothing moved"
        );
        assert_eq!(chat.unsaved, Unsaved::default());
        chat.stamp_content_tokens(&stamps);
        let counts: Vec<Vec<_>> = (chat.turns.iter())
            .map(|turn| turn.alternates.iter().map(|message| message.content_tokens().0).collect())
            .collect();
        assert_eq!(counts, [vec![Some(3)], vec![Some(4), None], vec![None], vec![None]]);
        assert_eq!(chat.turns[1].alternates[0].content_tokens().1, Some(hi.as_str()));
        let touched: std::collections::HashSet<&String> = chat.unsaved.touched().collect();
        assert_eq!(touched, [&chat.turns[0].id, &chat.turns[1].id].into());
    }

    #[test]
    fn a_single_stamp_changes_its_turn_only_when_its_hash_matches() {
        let mut chat = Chat::new(None);
        chat.register_turn(said(&chat, None));
        chat.unsaved = Unsaved::default();
        let (id, revision) = (chat.turns[0].alternates[0].id().to_owned(), chat.revision());
        assert!(!chat.stamp_message(&id, 3, hash_context_content("Stale.")));
        assert!(!chat.stamp_message("unknown", 3, hash_context_content("Hi.")));
        assert!(chat.unsaved == Unsaved::default() && chat.revision() == revision, "nothing stamped, nothing moved");
        assert!(chat.stamp_message(&id, 3, hash_context_content("Hi.")));
        assert_eq!(chat.turns[0].alternates[0].content_tokens().0, Some(3));
        assert_eq!(chat.unsaved.touched().collect::<Vec<_>>(), [&chat.turns[0].id]);
    }
}
