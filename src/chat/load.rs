use std::mem;
use std::sync::Arc;

use uuid::Uuid;

use super::database::{Batch, Read, Reader};
use super::domain::{Revision, collapse_extra_whitespace};
use super::place::Links;
use super::settings::SLOTS;
use super::{Bundle, Chat, Message, Meta, Result, State, Store, Turn, Unsaved};
use crate::config::{Config, Kind};

impl State {
    pub(crate) fn normalize(&mut self, config: &Config) -> bool {
        let kinds = SLOTS.into_iter().map(|slot| slot.kind).chain([Kind::LoreBook]);
        kinds.fold(false, |changed, kind| self.delete_selection(kind, config) | changed)
    }

    pub(crate) fn delete_selection(&mut self, kind: Kind, config: &Config) -> bool {
        if kind == Kind::LoreBook {
            let count = self.lore.books.len();
            self.lore.books.retain(|name| config.lore_book(name).is_some());
            return self.lore.books.len() != count;
        }
        let before = self.clone();
        if self.selection(kind).is_some_and(|name| !config.item_exists(kind, name)) {
            self.select(kind, kind.default_name().map(str::to_owned));
            if kind != Kind::Connection {
                self.clear_overrides(kind);
            }
        }
        if kind == Kind::Connection && self.refresh_connection(config).is_err() {
            self.clear_overrides(kind);
            self.select(kind, None);
        }
        *self != before
    }
}

fn duration(turn: &Turn) -> f64 {
    turn.active().map_or(0.0, Message::duration)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Unloaded {
    pub above: usize,
    pub path: bool,
    pub read: usize,
    pub failed: bool,
    nodes: usize,
    seconds: f64,
    stored: u64,
    pending: Vec<Uuid>,
}

impl Unloaded {
    pub fn partial(&self) -> bool {
        !self.path || self.failed
    }
}

pub(crate) struct Finished {
    read: Read,
    links: Links,
}

impl Finished {
    pub(crate) fn new(reader: Reader) -> Result<Finished> {
        let read = reader.finish()?;
        let shapes = read.links();
        let mut links = Links::indexed(&shapes);
        let placed = (read.order.iter().enumerate()).filter(|(_, slot)| slot.is_none()).map(|(at, _)| at);
        for at in placed {
            links.link(&shapes, at, &shapes[at]);
        }
        Ok(Finished { read, links })
    }
}

impl Chat {
    pub fn from_bundle(bundle: Bundle) -> Chat {
        let Bundle { meta, mut state, turns, draft } = bundle;
        for kind in [Kind::SystemPrompt, Kind::ContextTemplate, Kind::InstructTemplate] {
            if state.selection(kind).is_none() {
                state.select(kind, kind.default_name().map(str::to_owned));
            }
        }
        Chat {
            id: meta.id,
            name: meta.name,
            time_created: meta.time_created,
            time_modified: meta.time_modified,
            time_saved: meta.time_saved,
            state,
            turns: Arc::new(turns),
            unsaved: Unsaved::default(),
            draft,
            ..Chat::new(None)
        }
    }

    fn path_seconds(&self) -> f64 {
        self.path().into_iter().map(|turn| duration(turn)).sum()
    }

    fn excerpt(&self) -> String {
        let tail = self.tail_turn().and_then(|turn| turn.active());
        tail.map(|message| collapse_extra_whitespace(&message.content)).unwrap_or_default()
    }

    pub fn meta(&self) -> Meta {
        let unread = self.unloaded.as_ref().map_or(0.0, |unloaded| unloaded.seconds.max(0.0));
        let seconds = self.path_seconds() + unread;
        Meta {
            id: self.id.clone(),
            name: self.name.clone(),
            time_created: self.time_created,
            time_modified: self.time_modified,
            time_saved: self.time_saved,
            duration: seconds.round_ties_even() as u64,
            turn_count: self.item_count() as u64,
            last_message_excerpt: self.excerpt(),
            persona: self.state.selection(Kind::Persona).unwrap_or_default().to_owned(),
            character: self.state.selection(Kind::Character).unwrap_or_default().to_owned(),
        }
    }

    pub(crate) fn open(
        store: &Store,
        config: &Config,
        rows: usize,
        amend: impl FnOnce(&mut State) -> bool,
    ) -> Result<(Chat, Option<Reader>)> {
        let (bundle, mut reader) = store.reader(rows)?;
        let read: f64 = bundle.turns.iter().map(|turn| duration(turn)).sum();
        let positions = reader.positions();
        #[expect(clippy::cast_precision_loss)]
        let unread = bundle.meta.duration as f64 - read;
        let unloaded = Unloaded {
            above: if reader.path_read() { 0 } else { (bundle.meta.turn_count as usize).saturating_sub(positions) },
            path: reader.path_read(),
            read: positions,
            failed: false,
            nodes: reader.read(),
            seconds: if reader.path_read() { 0.0 } else { unread },
            stored: bundle.meta.duration,
            pending: Vec::new(),
        };
        let joins = reader.take_joins().unwrap_or_default();
        let mut chat = Chat { unloaded: Some(unloaded), joins, ..Chat::from_bundle(bundle) };
        let reader = if reader.read() < reader.total {
            Some(reader)
        } else {
            chat.finish_load(reader)?;
            None
        };
        if amend(&mut chat.state) {
            chat.unsaved.change_state();
        }
        chat.normalize_state(config);
        Ok((chat, reader))
    }

    pub(crate) fn merge(&mut self, batch: Batch) {
        let Some(unloaded) = &mut self.unloaded else {
            return;
        };
        let positions = batch.turns.iter().filter(|turn| turn.shares.is_none()).count();
        unloaded.read += positions;
        unloaded.nodes += batch.turns.len();
        unloaded.seconds -= batch.turns.iter().map(|turn| duration(turn)).sum::<f64>();
        unloaded.above = unloaded.above.saturating_sub(positions);
        if let Some(joins) = batch.joins {
            self.joins = joins;
            (unloaded.path, unloaded.above, unloaded.seconds) = (true, 0, 0.0);
        }
        let from = self.turns.len();
        self.turns_mut().extend(batch.turns);
        self.place_merged(from);
    }

    pub(crate) fn finish_load(&mut self, reader: Reader) -> Result<()> {
        let finished = Finished::new(reader)?;
        self.land_load(finished);
        Ok(())
    }

    pub(crate) fn land_load(&mut self, mut finished: Finished) -> Finished {
        let Some(unloaded) = self.unloaded.as_ref() else {
            return finished;
        };
        let (walked, count) = (unloaded.nodes, finished.read.order.len());
        let branched = |id: Uuid| finished.read.branches.iter().any(|turn| turn.hangs_from(id));
        let hangs = |id: Uuid| branched(id) || self.hangs_from(id);
        let removed: Vec<Uuid> = unloaded.pending.iter().copied().filter(|&id| !hangs(id)).collect();
        let at = |index: usize| if index < walked { finished.read.at[index] } else { count + index - walked };
        let total = count + self.turns.len() - walked;
        let mut links = mem::take(&mut finished.links);
        let branch = {
            let placed = self.placed();
            placed.links.land(at, total, &mut links);
            placed.branch().remap(at, total)
        };
        let stored = self.unloaded.take().map(|unloaded| unloaded.stored);
        self.revision = Revision::default();
        let mut held = Arc::unwrap_or_clone(mem::take(&mut self.turns));
        let made = held.split_off(walked);
        let mut held: Vec<Option<Arc<Turn>>> = held.into_iter().map(Some).collect();
        let mut branches = mem::take(&mut finished.read.branches).into_iter();
        let mut turns = Vec::with_capacity(count + made.len());
        for slot in &finished.read.order {
            let turn = match slot {
                Some(index) => held[*index].take(),
                None => branches.next().map(Arc::new),
            };
            turns.push(turn.expect("the order names every turn read once"));
        }
        turns.extend(made);
        links.index_from(&turns, count, false);
        self.turns = Arc::new(turns);
        self.land_placement(links, branch);
        for &id in &removed {
            if let Ok(index) = self.turn_index(id) {
                self.remove_turn(index);
            }
        }
        if stored.is_some_and(|stored| stored != self.meta().duration) {
            self.unsaved.change_state();
        }
        finished
    }

    pub(crate) fn close_load(&mut self) {
        if let Some(unloaded) = self.unloaded.as_mut().filter(|unloaded| !unloaded.failed) {
            for id in mem::take(&mut unloaded.pending) {
                self.unsaved.remove_if_bare(id);
            }
        }
    }

    pub(super) fn drop_greeting(&mut self, id: Uuid) -> Result<()> {
        if self.hangs_from(id) {
            return Ok(());
        }
        let index = self.turn_index(id)?;
        if let Some(unloaded) = self.unloaded.as_mut().filter(|unloaded| index < unloaded.nodes) {
            unloaded.pending.push(id);
        } else {
            self.remove_turn(index);
        }
        Ok(())
    }
}

impl Chat {
    pub(crate) fn normalize_state(&mut self, config: &Config) -> bool {
        let changed = self.state.normalize(config);
        if changed {
            self.unsaved.change_state_unless_fresh();
        }
        changed
    }
}
