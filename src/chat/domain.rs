use std::cell::Ref;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use uuid::Uuid;

use super::load::{Tally, Unloaded};
use super::place::{Branch, Grown, Joins, Key, Links, Placed, Placement, Remembered};
use super::walk::{self, Join, Walker};
use super::{
    Error, Message, ParticipantSelection, Participants, Prompt, Result, SamplerSelection, Samplers, Selection, Spot,
    State, Stretch, TemplateSelection, Timestamp, TreeViewKind, Turn, Unsaved,
};
use crate::config::{Config, Protocol, builtin};
use crate::context::Snapshot;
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
    pub snapshot_origins: HashMap<String, String>,
    pub prompt_total: Option<i64>,
    pub opening: u64,
    pub unsaved: Unsaved,
    pub placement: Placement,
    pub tally: Tally,
    pub revision: Revision,
    pub unloaded: Option<Unloaded>,
    pub joins: Joins,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Branched {
    pub from: usize,
    pub copies: Vec<(String, String)>,
}

enum Item {
    Copy(Box<Turn>),
    Share(usize, usize),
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
            snapshot_origins: HashMap::new(),
            prompt_total: None,
            opening: 0,
            unsaved: Unsaved::fresh(),
            placement: Placement::default(),
            tally: Tally::default(),
            revision: Revision::default(),
            unloaded: None,
            joins: Joins::default(),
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

    fn indexed(&self) {
        let mut cell = self.placement.0.borrow_mut();
        if cell.as_ref().is_none_or(|placed| placed.count() != self.turns.len()) {
            *cell = Some(Arc::new(Placed::new(&self.turns)));
        }
    }

    fn links(&self) -> Ref<'_, Links> {
        self.indexed();
        Ref::map(self.placement.0.borrow(), |placed| &placed.as_ref().expect("the placement was just made").links)
    }

    pub(crate) fn at(&self) -> Ref<'_, HashMap<String, usize>> {
        Ref::map(self.links(), |links| &links.at)
    }

    pub(super) fn placed(&self) -> Ref<'_, Placed> {
        self.indexed();
        {
            let mut cell = self.placement.0.borrow_mut();
            let placed = cell.as_mut().expect("the placement was just made");
            let (leaf, above) = (self.leaf(), self.above());
            if placed.branch.as_ref().is_none_or(|branch| branch.above != above) || placed.leaf.as_deref() != leaf {
                #[cfg(test)]
                super::place::PLACEMENTS.with(|count| count.set(count.get() + 1));
                Arc::make_mut(placed).walked(&self.turns, leaf, above);
            }
        }
        Ref::map(self.placement.0.borrow(), |placed| &**placed.as_ref().expect("the placement was just made"))
    }

    pub(super) fn place_merged(&mut self, from: usize) {
        let above = self.above();
        let fresh = |placed: &&mut Placed| placed.count() == from;
        match self.placement.0.get_mut().as_mut().and_then(Arc::get_mut).filter(fresh) {
            Some(placed) => placed.merged(&self.turns, from, above),
            None => self.displace(),
        }
    }

    pub(super) fn displace(&self) {
        self.placement.0.take();
    }

    fn reshape(&mut self) {
        match self.placement.0.get_mut().as_mut().and_then(Arc::get_mut) {
            Some(placed) => placed.branch = None,
            None => self.displace(),
        }
    }

    pub(super) fn land_placement(&mut self, mut links: Links, branch: Branch) {
        links.settle(&self.turns);
        let placed = Placed::landed(links, self.state.leaf.clone(), branch);
        self.placement = Placement(std::cell::RefCell::new(Some(Arc::new(placed))));
    }

    fn relink(&mut self, index: usize) {
        let turns = &self.turns;
        match self.placement.0.get_mut().as_mut().and_then(Arc::get_mut).filter(|placed| placed.count() == turns.len())
        {
            Some(placed) => placed.links.relink(index, &turns[index]),
            None => self.displace(),
        }
    }

    fn place_split(&mut self, position: usize, splits: &[(usize, usize)]) {
        let branch = (self.placement.0.get_mut().as_mut().and_then(Arc::get_mut))
            .and_then(|placed| placed.branch.as_mut().and_then(Arc::get_mut))
            .filter(|branch| branch.carries(position));
        match branch {
            Some(branch) => branch.split(position, splits),
            None => self.reshape(),
        }
    }

    fn place_branched(&mut self, from: usize, grown: &[Grown]) {
        if let Some(placed) = self.placement.0.get_mut().as_mut().and_then(Arc::get_mut)
            && let Some(branch) = placed.branch.as_mut().and_then(Arc::get_mut).filter(|branch| branch.carries(from))
        {
            branch.branched(from, grown);
            placed.leaf.clone_from(&self.state.leaf);
        } else {
            self.reshape();
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision.0
    }

    pub(super) fn turns_mut(&mut self) -> &mut Vec<Turn> {
        self.revision = Revision::default();
        Arc::make_mut(&mut self.turns)
    }

    pub fn path(&self) -> Vec<&Turn> {
        (self.placed().branch().path.iter()).map(|&index| &self.turns[index]).collect()
    }

    pub fn item_count(&self) -> usize {
        self.placed().branch().path.len() + self.above()
    }

    fn placed_index(&self, id: &str) -> Option<usize> {
        self.at().get(id).copied().filter(|&index| self.turns[index].id == id)
    }

    pub(super) fn turn_index(&self, id: &str) -> Result<usize> {
        if let Some(index) = self.placed_index(id) {
            return Ok(index);
        }
        self.displace();
        self.placed_index(id).ok_or(Error::TurnNotFound)
    }

    pub(crate) fn placed_turn(&self, id: &str) -> Option<(&Turn, usize)> {
        let index = self.placed_index(id)?;
        let position = self.placed().branch().position(&self.turns, index)?;
        Some((&self.turns[index], position))
    }

    pub fn find_turn(&self, id: &str) -> Result<&Turn> {
        Ok(&self.turns[self.turn_index(id)?])
    }

    pub fn position(&self, id: &str) -> Option<usize> {
        let index = self.turn_index(id).ok()?;
        self.placed().branch().position(&self.turns, index)
    }

    fn turn_at(&self, position: usize) -> Result<usize> {
        self.placed().branch().turn_at(position).ok_or(Error::TurnNotFound)
    }

    pub fn path_turn(&self, position: usize) -> Option<&Turn> {
        self.turn_at(position).ok().map(|index| &self.turns[index])
    }

    pub fn index_under(&self, parent: Option<&str>) -> usize {
        let Some(index) = parent.and_then(|id| self.turn_index(id).ok()) else {
            return 0;
        };
        let met = self.placed().branch().met(index);
        if met.met() && met.level == 0 && met.end != super::place::NONE {
            return met.end + 1;
        }
        self.chain(parent).len()
    }

    pub fn turn_position(&self, id: &str) -> Result<usize> {
        let index = self.turn_index(id)?;
        if let Some(position) = self.placed().branch().position(&self.turns, index) {
            return Ok(position);
        }
        Ok(self.chain(Some(id)).len().saturating_sub(1))
    }

    pub(crate) fn snapshot_origin<'a>(&'a self, message_id: &'a str) -> &'a str {
        self.snapshot_origins.get(message_id).map_or(message_id, String::as_str)
    }

    pub fn numbers(&self, message_id: &str) -> HashMap<String, usize> {
        let Ok(turn) = self.message_turn(message_id) else {
            return HashMap::new();
        };
        let held = (self.chain(Some(&turn.id)).into_iter()).filter(|&index| self.turns[index].active().is_some());
        let mut numbers = HashMap::new();
        for (at, index) in held.enumerate() {
            let mut turn = &self.turns[index];
            numbers.insert(turn.id.clone(), at + 1);
            while let Some(replaced) = &turn.copy_of
                && !numbers.contains_key(replaced)
            {
                numbers.insert(replaced.clone(), at + 1);
                let Ok(next) = self.find_turn(replaced) else {
                    break;
                };
                turn = next;
            }
        }
        numbers
    }

    pub(crate) fn chain(&self, end: Option<&str>) -> Vec<usize> {
        let links = self.links();
        let node = |key: &Key<'_>| match *key {
            Key::At(index) => Some((index, links.parent(&self.turns, index), links.stretch(&self.turns, index))),
            Key::Id(_) => None,
        };
        walk::walk(Walker::chain(end.map(|id| links.key(id))), self.turns.len(), node)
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

    fn message_at(&self, turn: &str, id: &str) -> Result<(usize, usize)> {
        let index = self.turn_index(turn)?;
        let mut source = &self.turns[index];
        for _ in 0..self.turns.len() {
            if let Some(message) = source.message_index(id) {
                return Ok((index, message));
            }
            let Some(copied) = source.copy_of.as_deref() else {
                break;
            };
            source = self.find_turn(copied).map_err(|_| Error::MessageNotFound)?;
        }
        Err(Error::MessageNotFound)
    }

    pub fn turn_message(&self, turn: &str, id: &str) -> Result<&Message> {
        let (index, message) = self.message_at(turn, id)?;
        Ok(&self.turns[index].alternates[message])
    }

    pub fn find_message_mut(&mut self, turn: &str, id: &str) -> Result<(&str, &mut Message)> {
        let (_, message) = self.message_at(turn, id)?;
        let index = self.own_turn(turn)?;
        self.unsaved.change(&self.turns[index].id);
        let owned = &mut self.turns_mut()[index];
        Ok((&owned.id, &mut owned.alternates[message]))
    }

    pub(crate) fn put_message(&mut self, turn: &str, message: Message) -> Result<()> {
        let (index, at) = self.message_at(turn, message.id())?;
        self.turns_mut()[index].alternates[at] = message;
        Ok(())
    }

    pub fn stamp_message(&mut self, id: &str, tokens: u64, hash: String) -> bool {
        let Ok((turn, message)) = self.message_position(id) else {
            return false;
        };
        if !self.turns[turn].alternates[message].text().matches(&hash) {
            return false;
        }
        self.unsaved.change(&self.turns[turn].id);
        self.turns_mut()[turn].alternates[message].stamp_content_tokens(tokens, hash);
        true
    }

    pub fn stamp_content_tokens(&mut self, stamps: &HashMap<(String, String), (u64, String)>) {
        let stamped: Vec<(usize, usize, u64, &String)> = (stamps.iter())
            .filter_map(|((turn, id), (tokens, hash))| {
                let index = self.placed_index(turn)?;
                let message = self.turns[index].message_index(id)?;
                let text = self.turns[index].alternates[message].text();
                text.matches(hash).then_some((index, message, *tokens, hash))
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
        let index = *self.placed().branch().path.last()?;
        Some(&self.turns[index])
    }

    pub fn mark_modified(&mut self) {
        self.time_modified = Some(Timestamp::now());
    }

    pub(super) fn hangs_from(&self, id: &str) -> bool {
        self.turns.iter().any(|turn| turn.hangs_from(id))
    }

    pub(super) fn remove_turn(&mut self, index: usize) -> Turn {
        self.displace();
        let turn = self.turns_mut().remove(index);
        self.unsaved.remove(&turn.id);
        for message in &turn.alternates {
            self.prompt_snapshots.remove(message.id());
            self.snapshot_origins.remove(message.id());
        }
        turn
    }

    pub fn append_item(&mut self, mut turn: Turn) {
        turn.parent = self.state.leaf.replace(turn.id.clone());
        self.push_turn(turn);
        self.mark_modified();
    }

    fn push_turn(&mut self, turn: Turn) -> usize {
        let leads = self.leaf() == Some(turn.id.as_str());
        let before = if leads { turn.parent.as_deref() } else { self.state.leaf.as_deref() };
        let (count, above) = (self.turns.len(), self.above());
        let fresh = |placed: &&mut Placed| {
            placed.count() == count
                && (placed.branch.as_ref())
                    .is_none_or(|branch| placed.leaf.as_deref() == before && branch.above == above)
        };
        let added = match self.placement.0.get_mut().as_mut().and_then(Arc::get_mut).filter(fresh) {
            Some(placed) => placed.add(&turn, leads),
            None => false,
        };
        if !added {
            self.displace();
        }
        self.unsaved.append(&turn.id);
        self.turns_mut().push(turn);
        count
    }

    fn copy_turn(&mut self, turn: Turn) -> Turn {
        let sources: Vec<String> = turn.alternates.iter().map(|message| message.id().to_owned()).collect();
        let copy = turn.copied();
        for (source, made) in sources.iter().zip(&copy.alternates) {
            if let Some(snapshot) = self.prompt_snapshots.get(source) {
                self.prompt_snapshots.insert(made.id().to_owned(), Arc::clone(snapshot));
                let origin = self.snapshot_origin(source).to_owned();
                self.snapshot_origins.insert(made.id().to_owned(), origin);
            }
            self.unsaved.copy(made.id(), source);
        }
        copy
    }

    fn name(&mut self, position: usize) -> Result<usize> {
        let (index, plan, next) = {
            let placed = self.placed();
            let branch = placed.branch();
            let index = branch.turn_at(position).ok_or(Error::TurnNotFound)?;
            let met = branch.met(index);
            if met.top == index {
                return Ok(index);
            }
            if branch.met(met.top).end == position {
                return Ok(met.top);
            }
            let mut plan = Vec::new();
            let mut frame = met.frame;
            loop {
                let found = branch.met(frame);
                if !found.met() {
                    return Err(Error::TurnNotFound);
                }
                plan.push((frame, found.end));
                if frame == met.top {
                    break;
                }
                frame = found.frame;
            }
            let next = branch.turn_at(position + 1).map(|next| self.turns[next].id.clone());
            (index, plan, next)
        };
        let mut naming = index;
        let mut splits = Vec::new();
        for (frame, end) in plan {
            if end == position {
                naming = frame;
                continue;
            }
            let first = next.clone().ok_or(Error::TurnNotFound)?;
            let link = &self.turns[frame];
            let stretch = link.shares.clone().ok_or(Error::TurnNotFound)?;
            let upper = Turn::link(stretch.first, self.turns[naming].id.clone(), link.parent.clone());
            let id = link.id.clone();
            let turns = self.turns_mut();
            turns[frame].shares = Some(Stretch { first, last: stretch.last });
            turns[frame].parent = Some(upper.id.clone());
            self.unsaved.change(&id);
            naming = self.push_turn(upper);
            self.relink(frame);
            splits.push((frame, naming));
        }
        self.place_split(position, &splits);
        Ok(naming)
    }

    fn isolate(&mut self, position: usize) -> Result<usize> {
        if let Some(above) = position.checked_sub(1) {
            self.name(above)?;
        }
        self.name(position)
    }

    fn reaches_through(&self, link: usize, turn: usize, node: Option<usize>) -> Option<bool> {
        let links = self.links();
        let (first, last) = links.stretch(&self.turns, link)?;
        let mut walker = Walker::stretch(Key::At(link), first, last);
        for _ in 0..=self.turns.len() {
            let Some(&next) = walker.next() else {
                return Some(false);
            };
            let Key::At(step) = next else {
                return None;
            };
            if step == turn {
                return Some(node.is_some_and(|node| walker.holds(&Key::At(node))));
            }
            walker.visit(next, links.parent(&self.turns, step), links.stretch(&self.turns, step));
        }
        Some(false)
    }

    fn starting_from(&self, source: usize) -> Vec<usize> {
        let held = &self.turns[source].id;
        let named = |turn: &Turn| {
            turn.shares.as_ref().is_some_and(|stretch| stretch.first == *held)
                || self.joins.0.get(&turn.id).is_some_and(|join| join.below.as_ref() == Some(held))
        };
        (self.turns.iter().enumerate()).filter(|(_, turn)| named(turn)).map(|(at, _)| at).collect()
    }

    fn starting_through(&self, source: usize, node: usize) -> Vec<usize> {
        (self.starting_from(source).into_iter())
            .filter(|&at| at != node && self.reaches_through(at, source, Some(node)) == Some(true))
            .collect()
    }

    fn start_at(&mut self, starting: Vec<usize>, source: &str, copy: &str) {
        for at in starting {
            let link = self.turns[at].id.clone();
            if self.turns[at].shares.as_ref().is_some_and(|stretch| stretch.first == source) {
                if let Some(stretch) = &mut self.turns_mut()[at].shares {
                    stretch.first = copy.to_owned();
                }
                self.relink(at);
                self.unsaved.change(&link);
            }
            if let Some(join) = self.joins.0.get_mut(&link).filter(|join| join.below.as_deref() == Some(source)) {
                join.below = Some(copy.to_owned());
            }
        }
    }

    fn convert(&mut self, node: usize, source: usize) {
        let (id, held) = (self.turns[node].id.clone(), self.turns[source].id.clone());
        let starting = self.starting_through(source, node);
        let copy = self.copy_turn(self.turns[source].clone());
        let turns = self.turns_mut();
        let parent = turns[node].parent.take();
        turns[node] = Turn { id: id.clone(), parent, shares: None, copy_of: Some(held.clone()), ..copy };
        self.relink(node);
        self.start_at(starting, &held, &id);
        self.unsaved.change(&id);
        self.reshape();
    }

    fn shield(&mut self, link: usize, join: &Join, position: usize, source: usize) -> Result<()> {
        let stretch = self.turns[link].shares.clone().ok_or(Error::TurnNotFound)?;
        let (id, parent) = (self.turns[link].id.clone(), self.turns[link].parent.clone());
        let upper = match position > join.first {
            true => {
                let named = self.name(position - 1)?;
                Some(Turn::link(stretch.first, self.turns[named].id.clone(), parent.clone()))
            }
            false => None,
        };
        let lower = match position < join.end {
            true => Some(self.turns[self.turn_at(position + 1)?].id.clone()),
            false => join.below.clone(),
        };
        let above = upper.as_ref().map(|upper| upper.id.clone()).or(parent);
        if let Some(upper) = upper {
            let end = position - 1;
            self.joins.0.insert(upper.id.clone(), Join { first: join.first, end, below: None });
            self.push_turn(upper);
        }
        match lower {
            Some(first) => {
                let held = self.turns[source].id.clone();
                let starting = self.starting_through(source, link);
                let mut copy = self.copy_turn(self.turns[source].clone());
                (copy.parent, copy.copy_of) = (above, Some(held.clone()));
                let copy_id = copy.id.clone();
                self.push_turn(copy);
                let turns = self.turns_mut();
                turns[link].shares = Some(Stretch { first, last: stretch.last });
                turns[link].parent = Some(copy_id.clone());
                self.relink(link);
                self.start_at(starting, &held, &copy_id);
                self.unsaved.change(&id);
                match position < join.end {
                    true => self.joins.0.insert(id, Join { first: position + 1, ..join.clone() }),
                    false => self.joins.0.remove(&id),
                };
                self.reshape();
            }
            None => {
                self.turns_mut()[link].parent = above;
                self.relink(link);
                self.joins.0.remove(&id);
                self.convert(link, source);
            }
        }
        Ok(())
    }

    fn refuse_loading(&self, position: usize) -> Result<()> {
        let Some(unloaded) = &self.unloaded else {
            return Ok(());
        };
        if !unloaded.path {
            return Err(Error::StillLoading);
        }
        let index = self.turn_at(position)?;
        match self.starting_from(index).into_iter().any(|link| self.reaches_through(link, index, None).is_none()) {
            true => Err(Error::StillLoading),
            false => Ok(()),
        }
    }

    pub(crate) fn check_owning(&self, turn: &str) -> Result<()> {
        self.position(turn).map_or(Ok(()), |position| self.refuse_loading(position))
    }

    fn own_at(&mut self, position: usize) -> Result<String> {
        self.refuse_loading(position)?;
        let (index, top, shields) = {
            let placed = self.placed();
            let index = placed.branch().turn_at(position).ok_or(Error::TurnNotFound)?;
            let top = placed.branch().met(index).top;
            let borrows = |(_, join): &(&String, &Join)| (join.first..=join.end).contains(&position);
            let shields: Vec<(String, Join)> =
                self.joins.0.iter().filter(borrows).map(|(id, join)| (id.clone(), join.clone())).collect();
            (index, top, shields)
        };
        for (id, join) in shields {
            let link = self.turn_index(&id)?;
            self.shield(link, &join, position, index)?;
        }
        if top == index {
            return Ok(self.turns[index].id.clone());
        }
        let node = self.isolate(position)?;
        self.convert(node, index);
        Ok(self.turns[node].id.clone())
    }

    pub fn spot(&self, turn: &str) -> Result<Spot> {
        let index = self.turn_index(turn)?;
        let placed = self.placed();
        let met = placed.branch().met(index);
        let via = (met.met() && met.top != index).then(|| self.turns[met.top].id.clone());
        Ok(Spot { turn: turn.to_owned(), via })
    }

    pub fn own(&mut self, spot: &Spot) -> Result<String> {
        let index = self.turn_index(&spot.turn)?;
        if self.turns[index].shares.is_some() {
            return Err(Error::TurnNotFound);
        }
        let reached = |chat: &Chat| {
            let placed = chat.placed();
            let met = placed.branch().met(index);
            let top = (met.met()).then(|| (met.top != index).then(|| chat.turns[met.top].id.clone()));
            (top == Some(spot.via.clone())).then_some(met.start)
        };
        if let Some(position) = reached(self) {
            return self.own_at(position);
        }
        if self.unloaded.is_some() {
            return Err(Error::StillLoading);
        }
        let end = spot.via.clone().unwrap_or_else(|| spot.turn.clone());
        self.on_branch(&end, |chat| {
            let position = reached(chat).ok_or(Error::TurnNotFound)?;
            chat.own_at(position)
        })
    }

    pub(crate) fn follow(&self, turn: &str) -> String {
        if self.position(turn).is_some() {
            return turn.to_owned();
        }
        let replaced = |copy: &Turn| {
            let mut source = copy.copy_of.as_deref();
            for _ in 0..self.turns.len() {
                match source {
                    Some(id) if id == turn => return true,
                    Some(id) => source = self.find_turn(id).ok().and_then(|next| next.copy_of.as_deref()),
                    None => return false,
                }
            }
            false
        };
        let path = self.path();
        path.into_iter().rev().find(|copy| replaced(copy)).map_or_else(|| turn.to_owned(), |copy| copy.id.clone())
    }

    fn own_turn(&mut self, id: &str) -> Result<usize> {
        let spot = self.spot(&self.follow(id))?;
        let owned = self.own(&spot)?;
        self.turn_index(&owned)
    }

    fn on_branch<R>(&mut self, end: &str, act: impl FnOnce(&mut Chat) -> Result<R>) -> Result<R> {
        self.find_turn(end)?;
        let leaf = self.state.leaf.replace(end.to_owned());
        self.rejoin();
        let acted = act(self);
        self.state.leaf = leaf;
        self.rejoin();
        acted
    }

    pub(super) fn rejoin(&mut self) {
        let joins = {
            let placed = self.placed();
            let mut remembered = Remembered::new(&self.turns, &placed.links, placed.branch());
            let limit = self.turns.len();
            (self.turns.iter())
                .filter_map(|turn| {
                    let stretch = turn.shares.as_ref()?;
                    let join = walk::join(&stretch.first, &stretch.last, &mut remembered, limit).ok().flatten()?;
                    Some((turn.id.clone(), join))
                })
                .collect()
        };
        self.joins = Joins(joins);
    }

    fn rejoin_below(&mut self, from: usize, below: Option<String>) {
        self.joins.0.retain(|_, join| join.first < from);
        for join in self.joins.0.values_mut().filter(|join| join.end >= from) {
            join.end = from - 1;
            join.below.clone_from(&below);
        }
    }

    fn branch_off(&mut self, from: usize, items: Vec<Item>) -> Result<Branched> {
        let below = self.turn_at(from).ok().map(|index| self.turns[index].id.clone());
        let attach = from.checked_sub(1).map(|above| self.name(above)).transpose()?;
        let mut ends = Vec::new();
        for item in &items {
            if let Item::Share(_, last) = item {
                ends.push(self.name(*last)?);
            }
        }
        let mut leaf = attach.map(|index| self.turns[index].id.clone());
        let mut ends = ends.into_iter();
        let mut copies = Vec::new();
        let mut grown = Vec::with_capacity(items.len());
        for item in items {
            match item {
                Item::Copy(turn) => {
                    let original = turn.id.clone();
                    let mut copy = self.copy_turn(*turn);
                    copy.parent = leaf.replace(copy.id.clone());
                    copies.push((original, copy.id.clone()));
                    grown.push(Grown::Copy(self.push_turn(copy)));
                }
                Item::Share(first, last) => {
                    let ids = (first..=last).map(|at| Ok(self.turns[self.turn_at(at)?].id.clone()));
                    let ids = ids.collect::<Result<Vec<String>>>()?;
                    let end = ends.next().expect("each share named its end");
                    let link = Turn::link(ids[0].clone(), self.turns[end].id.clone(), leaf.take());
                    leaf = Some(link.id.clone());
                    copies.extend(ids.into_iter().map(|id| (id.clone(), id)));
                    grown.push(Grown::Share(self.push_turn(link), first, last));
                }
            }
        }
        self.state.leaf = leaf;
        self.place_branched(from, &grown);
        self.rejoin_below(from, below);
        self.mark_modified();
        Ok(Branched { from, copies })
    }

    fn positions(&self, ids: &[&str]) -> Vec<usize> {
        let ids: HashSet<&str> = ids.iter().copied().collect();
        let mut positions: Vec<usize> = ids.into_iter().filter_map(|id| self.position(id)).collect();
        positions.sort_unstable();
        positions
    }

    pub fn delete_turns(&mut self, ids: &[&str]) -> Result<Branched> {
        let deleted = self.positions(ids);
        let &from = deleted.first().ok_or(Error::TurnNotFound)?;
        let mut items = Vec::new();
        let mut run: Option<(usize, usize)> = None;
        for at in from..self.item_count() {
            match deleted.binary_search(&at) {
                Ok(_) => items.extend(run.take().map(|(first, last)| Item::Share(first, last))),
                Err(_) => run = Some(run.map_or((at, at), |(first, _)| (first, at))),
            }
        }
        items.extend(run.map(|(first, last)| Item::Share(first, last)));
        self.branch_off(from, items)
    }

    pub fn delete_message(&mut self, turn: &str, id: &str) -> Result<Branched> {
        let (index, message) = self.message_at(turn, id)?;
        let from = self.position(turn).ok_or(Error::TurnNotFound)?;
        if self.turns[index].item_count() == 1 {
            return self.delete_turns(&[turn]);
        }
        let mut copy = self.turns[index].clone();
        copy.delete_item(message);
        let mut items = vec![Item::Copy(Box::new(copy))];
        let end = self.item_count();
        if from + 1 < end {
            items.push(Item::Share(from + 1, end - 1));
        }
        self.branch_off(from, items)
    }

    pub fn move_turns(&mut self, ids: &[&str], index: usize) -> Result<Branched> {
        let run = self.positions(ids);
        let (Some(&first), Some(&last)) = (run.first(), run.last()) else {
            return Err(Error::TurnNotFound);
        };
        if run.len() < ids.len() {
            return Err(Error::TurnNotFound);
        }
        let (count, len) = (run.len(), self.item_count());
        if last + 1 - first != count || index + count > len {
            return Err(Error::InvalidTurnIndex);
        }
        if index == first {
            return Ok(Branched { from: len, copies: Vec::new() });
        }
        let (from, end) = (first.min(index), first.max(index) + count);
        let mut order: Vec<usize> = (from..end).collect();
        let moved: Vec<usize> = order.drain(first - from..first - from + count).collect();
        order.splice(index - from..index - from, moved);
        let mut items = Vec::with_capacity(order.len() + 1);
        for at in order {
            let mut turn = self.turns[self.turn_at(at)?].clone();
            turn.mark_moved();
            items.push(Item::Copy(Box::new(turn)));
        }
        if end < len {
            items.push(Item::Share(end, len - 1));
        }
        self.branch_off(from, items)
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
            self.rejoin();
        }
        Ok(())
    }

    pub(super) fn drop_leaf(&mut self) {
        self.state.leaf = None;
        self.joins = Joins::default();
    }

    pub fn switch_to(&mut self, spot: Option<&Spot>) -> Result<()> {
        let Some(spot) = spot else {
            return self.switch_leaf(None);
        };
        let Some(via) = &spot.via else {
            return self.switch_leaf(Some(&spot.turn));
        };
        let index = self.turn_index(&spot.turn)?;
        self.find_turn(via)?;
        let leaf = self.state.leaf.replace(via.clone());
        let named = self.name_through(index, via);
        self.state.leaf = leaf;
        self.switch_leaf(Some(&named?))
    }

    fn name_through(&mut self, index: usize, via: &str) -> Result<String> {
        let met = self.placed().branch().met(index);
        if !met.met() || self.turns[met.top].id != via {
            return Err(Error::TurnNotFound);
        }
        let named = self.name(met.start)?;
        Ok(self.turns[named].id.clone())
    }

    pub fn set_tree_view(&mut self, kind: TreeViewKind) {
        if self.state.tree_view != kind {
            self.state.tree_view = kind;
            self.unsaved.change_state();
        }
    }

    pub fn label_turn(&mut self, spot: &Spot, label: &str) -> Result<Spot> {
        let label = label.trim();
        check_label(label)?;
        if self.find_turn(&spot.turn)?.label.as_deref() == Some(label) {
            return Ok(spot.clone());
        }
        self.relabel(spot, Some(label.to_owned()))
    }

    pub fn clear_label(&mut self, spot: &Spot) -> Result<Spot> {
        if self.find_turn(&spot.turn)?.label.is_none() {
            return Ok(spot.clone());
        }
        self.relabel(spot, None)
    }

    fn relabel(&mut self, spot: &Spot, label: Option<String>) -> Result<Spot> {
        let owned = self.change_at(spot, |turn| {
            turn.label = label;
            turn.mark_modified();
        })?;
        Ok(Spot::owned(&owned))
    }

    pub fn fork(&self, spot: &Spot) -> Result<Chat> {
        self.check_loaded()?;
        let end = spot.via.as_deref().unwrap_or(&spot.turn);
        self.find_turn(end)?;
        let mut chain = self.chain(Some(end));
        let at = chain.iter().position(|&index| self.turns[index].id == spot.turn).ok_or(Error::TurnNotFound)?;
        chain.truncate(at + 1);
        let mut parent = None;
        let turns: Vec<Turn> = (chain.into_iter())
            .map(|index| {
                let turn = Turn { parent: parent.take(), ..self.turns[index].clone() };
                parent = Some(turn.id.clone());
                turn
            })
            .collect();
        let placed = Placed::straight(&turns);
        let tally = Tally::of(&turns);
        Ok(Chat {
            state: State { leaf: Some(spot.turn.clone()), ..self.state.clone() },
            turns: Arc::new(turns),
            placement: Placement(std::cell::RefCell::new(Some(Arc::new(placed)))),
            tally,
            ..Chat::new(self.name.clone())
        })
    }

    fn change_at(&mut self, spot: &Spot, change: impl FnOnce(&mut Turn)) -> Result<String> {
        let owned = self.own(spot)?;
        let index = self.turn_index(&owned)?;
        change(&mut self.turns_mut()[index]);
        self.unsaved.change(&owned);
        self.mark_modified();
        Ok(owned)
    }

    fn change_turn(&mut self, id: &str, change: impl FnOnce(&mut Turn)) -> Result<()> {
        let spot = self.spot(&self.follow(id))?;
        self.change_at(&spot, change).map(drop)
    }

    pub fn toggle_turn(&mut self, id: &str) -> Result<()> {
        self.change_turn(id, Turn::toggle)
    }

    pub fn cycle_turn_left(&mut self, id: &str) -> Result<()> {
        let id = self.follow(id);
        if self.find_turn(&id)?.item_count() < 2 {
            return Ok(());
        }
        self.change_turn(&id, Turn::cycle_left)
    }

    pub fn cycle_turn_right(&mut self, id: &str) -> Result<()> {
        let id = self.follow(id);
        if self.find_turn(&id)?.item_count() < 2 {
            return Ok(());
        }
        self.change_turn(&id, Turn::cycle_right)
    }

    pub fn append_message(&mut self, turn_id: &str, message: Message) -> Result<()> {
        self.change_turn(turn_id, |turn| turn.append_item(message))
    }

    pub fn change_message<R>(&mut self, turn: &str, id: &str, change: impl FnOnce(&mut Message) -> R) -> Result<R> {
        let (_, message) = self.message_at(turn, id)?;
        let index = self.own_turn(turn)?;
        let turn = &mut self.turns_mut()[index];
        let before = turn.alternates[message].id().to_owned();
        let result = change(&mut turn.alternates[message]);
        let replaced = turn.alternates[message].id() != before;
        turn.mark_modified();
        let id = turn.id.clone();
        self.unsaved.change(&id);
        if replaced {
            self.prompt_snapshots.remove(&before);
            self.snapshot_origins.remove(&before);
        }
        self.mark_modified();
        Ok(result)
    }

    pub fn edit_message(&mut self, config: &Config, turn: &str, id: &str, content: &str) -> Result<()> {
        let content = apply_context_formatting(self.context_template(config)?, content, false);
        self.change_message(turn, id, |message| message.edit(content))
    }

    pub fn edit_reasoning(&mut self, turn: &str, id: &str, reasoning: String) -> Result<()> {
        if !matches!(self.turn_message(turn, id)?, Message::Model(_)) {
            return Err(Error::ReasoningNotModel);
        }
        self.change_message(turn, id, |message| {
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
    use super::super::place::PLACEMENTS;
    use super::*;
    use crate::chat::HumanMessage;
    use crate::context::hash_context_content;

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
        answers(chat);
        assert_eq!(PLACEMENTS.with(std::cell::Cell::get) - before, builds, "{what}");
        let rebuilt = chat.clone();
        rebuilt.displace();
        assert_eq!(chat.placed().shape(), rebuilt.placed().shape(), "{what}: placed as a rebuild places it");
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
        let before = PLACEMENTS.with(std::cell::Cell::get);
        chat.switch_leaf(Some(&first)).unwrap();
        chat.register_turn(said(&chat, None));
        assert_eq!(PLACEMENTS.with(std::cell::Cell::get) - before, 1, "a switch walks the new branch once");
        check(&chat, 0, "a switched placement extended");
    }

    fn sharing_one_tail() -> Chat {
        let mut chat = Chat::new(None);
        for _ in 0..12 {
            let mut turn = said(&chat, None);
            turn.append_item(Message::Human(HumanMessage::new(&chat, &Config::default(), "Hey.".to_owned())));
            chat.register_turn(turn);
        }
        let ids: Vec<String> = chat.turns.iter().map(|turn| turn.id.clone()).collect();
        let leaf = chat.leaf().unwrap().to_owned();
        for at in [1, 3, 5] {
            chat.switch_leaf(Some(&leaf)).unwrap();
            chat.delete_turns(&[&ids[at]]).unwrap();
        }
        chat.delete_turns(&[&ids[8]]).unwrap();
        chat
    }

    #[test]
    fn links_climbing_through_the_same_turns_join_as_each_would_alone() {
        let mut chat = sharing_one_tail();
        let ends: Vec<String> = chat.turns.iter().map(|turn| turn.id.clone()).collect();
        for end in ends {
            chat.switch_leaf(Some(&end)).unwrap();
            let alone: std::collections::BTreeMap<String, Join> = {
                let placed = chat.placed();
                (chat.turns.iter())
                    .filter_map(|turn| {
                        let stretch = turn.shares.as_ref()?;
                        let mut remembered = Remembered::new(&chat.turns, &placed.links, placed.branch());
                        let join = walk::join(&stretch.first, &stretch.last, &mut remembered, chat.turns.len());
                        Some((turn.id.clone(), join.ok().flatten()?))
                    })
                    .collect()
            };
            assert_eq!(chat.joins.0, alone, "switched to {end}");
        }
    }

    #[test]
    fn a_delete_a_move_or_a_swipe_delete_inside_nested_stretches_carries_the_walked_placement_to_its_result() {
        let shared = sharing_one_tail();
        let path: Vec<String> = shared.path().iter().map(|turn| turn.id.clone()).collect();
        let fork = |what: &str, act: &dyn Fn(&mut Chat) -> Result<Branched>| {
            let mut chat = shared.clone();
            chat.displace();
            chat.path();
            let before = PLACEMENTS.with(std::cell::Cell::get);
            let branched = act(&mut chat).unwrap();
            crate::view::BranchView::new(&chat, branched).unwrap();
            chat.meta();
            assert_eq!(PLACEMENTS.with(std::cell::Cell::get) - before, 0, "{what}: walked nothing for its result");
            check(&chat, 0, what);
        };
        for (at, id) in path.iter().enumerate() {
            fork(&format!("delete {at}"), &|chat| chat.delete_turns(&[id]));
            let to = if at + 1 < path.len() { at + 1 } else { 0 };
            fork(&format!("move {at} to {to}"), &|chat| chat.move_turns(&[id], to));
            let swipe = shared.find_turn(id).unwrap().alternates[0].id().to_owned();
            fork(&format!("delete a swipe of {at}"), &|chat| chat.delete_message(id, &swipe));
        }
    }

    #[test]
    fn a_path_first_load_joins_links_climbing_through_the_same_turns_as_memory_does() {
        let mut chat = sharing_one_tail();
        let path = saved(&mut chat, "shared-climbs");
        let ends: Vec<String> = chat.turns.iter().map(|turn| turn.id.clone()).collect();
        for end in ends {
            chat.switch_leaf(Some(&end)).unwrap();
            chat.save(&path).unwrap();
            let (mut read, reader) = Chat::open(&path, &Config::default(), 2, |_| false).unwrap();
            if let Some(mut reader) = reader {
                while let Some(batch) = reader.next(2).unwrap() {
                    read.merge(batch);
                }
            }
            assert_eq!(read.joins, chat.joins, "read up to {end}");
        }
    }

    #[test]
    fn a_fork_carries_its_placement_and_tally_as_a_rebuild_makes_them() {
        let mut chat = Chat::new(None);
        for _ in 0..6 {
            chat.register_turn(said(&chat, None));
        }
        let ids: Vec<String> = chat.turns.iter().map(|turn| turn.id.clone()).collect();
        chat.delete_turns(&[&ids[1]]).unwrap();
        let spot = chat.spot(&ids[4]).unwrap();
        assert!(spot.via.is_some(), "forked from a turn read through a link");
        let fork = chat.fork(&spot).unwrap();
        check(&fork, 0, "the fork's placement, walking nothing");
        let tallied = crate::chat::READ_TURNS.with(std::cell::Cell::get);
        let meta = fork.meta();
        assert_eq!(crate::chat::READ_TURNS.with(std::cell::Cell::get), tallied, "the fork's tally, reading nothing");
        assert_eq!((meta.personas, meta.characters), (fork.clone().meta().personas, fork.clone().meta().characters));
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
        let ids: Vec<String> = chat.turns.iter().map(|turn| turn.id.clone()).collect();
        chat.delete_turns(&[&ids[1]]).unwrap();
        chat.switch_leaf(Some(&ids[7])).unwrap();
        chat.delete_turns(&[&ids[4]]).unwrap();
        assert_eq!(chat.joins.0.len(), 1, "the first delete's link borrows what the second left owned");
        let path = saved(&mut chat, "parts");
        let whole = Chat::from_bundle(crate::chat::Bundle::open(&path).unwrap());
        let (mut read, reader) = Chat::open(&path, &Config::default(), 2, |_| false).unwrap();
        let mut reader = reader.expect("more to read");
        let positions = |chat: &Chat| chat.path().iter().map(|turn| chat.turn_position(&turn.id).unwrap()).collect();
        assert_eq!(
            (positions(&read), read.item_count()),
            (vec![4, 5], 6),
            "the last two turns through a link, numbered"
        );
        assert_eq!((reader.read(), read.meta().turn_count), (3, 6), "two turns and their link, no further");
        assert!(matches!(read.check_streamable(), Err(Error::StillLoading)), "changes wait for the path");
        while let Some(batch) = reader.next(2).unwrap() {
            let path_read = batch.joins.is_some();
            read.merge(batch);
            check(&read, 0, "a merged batch extends the placement as a rebuild would place it");
            assert!(!path_read || read.joins == chat.joins, "every link joined as memory joins it once the path is in");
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
    fn a_link_joined_below_through_a_shielded_link_still_reads_its_branch_after_it_is_shielded_too() {
        let mut chat = Chat::new(None);
        for _ in 0..8 {
            chat.register_turn(said(&chat, None));
        }
        let ids: Vec<String> = chat.turns.iter().map(|turn| turn.id.clone()).collect();
        chat.delete_turns(&[&ids[3]]).unwrap();
        chat.delete_turns(&[&ids[1], &ids[6]]).unwrap();
        let leaf = chat.leaf().unwrap().to_owned();
        let before = chat.chain(Some(&leaf)).len();
        chat.switch_leaf(Some(&ids[5])).unwrap();
        chat.toggle_turn(&ids[4]).unwrap();
        chat.toggle_turn(&ids[2]).unwrap();
        let path = saved(&mut chat, "shielded-twice");
        let reopened = Chat::load(&path, &Config::default()).unwrap();
        assert_eq!(reopened.chain(Some(&leaf)).len(), before, "the file reopens with the branch whole");
    }

    type Borrowed = (Chat, crate::chat::Reader, String, (String, String), std::path::PathBuf);

    fn borrowed_through_unloaded_turns(name: &str) -> Borrowed {
        let mut chat = Chat::new(None);
        for _ in 0..6 {
            chat.register_turn(said(&chat, None));
        }
        let ids: Vec<String> = chat.turns.iter().map(|turn| turn.id.clone()).collect();
        chat.delete_turns(&[&ids[0]]).unwrap();
        chat.register_turn(said(&chat, None));
        chat.delete_turns(&[&ids[1]]).unwrap();
        let link = chat.leaf().unwrap().to_owned();
        chat.switch_leaf(Some(&ids[5])).unwrap();
        let path = saved(&mut chat, name);
        let (mut read, reader) = Chat::open(&path, &Config::default(), 2, |_| false).unwrap();
        let mut reader = reader.expect("more to read");
        while let Some(batch) = reader.next(2).unwrap() {
            read.merge(batch);
        }
        let message = read.find_turn(&ids[2]).unwrap().alternates[0].id().to_owned();
        (read, reader, link, (ids[2].clone(), message), path)
    }

    #[test]
    fn a_change_is_refused_while_the_path_or_the_turns_a_repoint_needs_are_still_loading() {
        let (mut read, _reader, _, (turn, message), path) = borrowed_through_unloaded_turns("repoint-refused");
        let (rows, revision) = (read.turns.len(), read.revision());
        let edited = read.edit_message(&Config::default(), &turn, &message, "Edited.");
        assert!(matches!(edited, Err(Error::StillLoading)), "{edited:?}");
        assert!(matches!(read.check_owning(&turn), Err(Error::StillLoading)), "a continue refused up front too");
        assert_eq!((read.turns.len(), read.revision()), (rows, revision), "refused before anything changed");
        let (mut early, _reader) = Chat::open(&path, &Config::default(), 2, |_| false).unwrap();
        let leaf = early.path().last().map(|turn| (turn.id.clone(), turn.alternates[0].id().to_owned())).unwrap();
        let edited = early.edit_message(&Config::default(), &leaf.0, &leaf.1, "Edited.");
        assert!(matches!(edited, Err(Error::StillLoading)), "before the path and its links are in: {edited:?}");
    }

    #[test]
    fn a_change_that_repoints_a_link_once_its_turns_load_keeps_the_file_readable() {
        let (mut read, mut reader, link, (turn, message), path) = borrowed_through_unloaded_turns("repoint-loaded");
        while reader.branches(1).unwrap() {}
        read.finish_load(reader).unwrap();
        read.edit_message(&Config::default(), &turn, &message, "Edited.").unwrap();
        let first = read.find_turn(&link).unwrap().shares.clone().unwrap().first;
        let replaced = read.find_turn(&first).unwrap().copy_of.clone();
        assert_eq!(replaced, read.message_turn(&message).ok().map(|turn| turn.id.clone()), "starts at the copy");
        read.save(&path).unwrap();
        let reopened = Chat::load(&path, &Config::default()).unwrap();
        let said = |chat: &Chat| -> Vec<String> {
            (chat.chain(Some(&link)).into_iter())
                .map(|index| chat.turns[index].alternates[0].content().to_owned())
                .collect()
        };
        assert_eq!(said(&reopened), ["Hi."; 5], "the link's branch reopens as it was");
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
            let kept = hung || ending == "failed";
            let taken = read.take_commit(&path);
            assert_eq!(
                crate::chat::commit(&path, &taken).unwrap(),
                !kept,
                "{what}: a scan called for when the greeting's rows go"
            );
            read.land_commit(&taken);
            let reopened = Chat::load(&path, &config).unwrap();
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
            let path_read = batch.joins.is_some();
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
        let id = |turn: usize, message: usize| {
            (chat.turns[turn].id.clone(), chat.turns[turn].alternates[message].id().to_owned())
        };
        let hi = hash_context_content("Hi.");
        let stale = HashMap::from([
            (id(2, 0), (5, hash_context_content("Bye."))),
            ((id(3, 0).0, "unknown".to_owned()), (6, hi.clone())),
            (("draft".to_owned(), id(3, 0).1), (7, hi.clone())),
        ]);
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
