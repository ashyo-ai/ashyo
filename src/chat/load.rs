use std::cell::{Ref, RefCell};
use std::mem;
use std::sync::Arc;

use hashbrown::HashSet;
use uuid::Uuid;

use super::database::{Batch, Read, Reader};
use super::domain::{Revision, collapse_extra_whitespace};
use super::place::{Links, id_hash};
use super::settings::SLOTS;
use super::{Bundle, Chat, Message, Meta, Result, Role, State, Store, Turn, Unsaved};
use crate::config::{Config, Kind, builtin};

impl State {
    pub(crate) fn normalize(&mut self, config: &Config) -> bool {
        let kinds = SLOTS.into_iter().map(|(kind, _)| kind).chain([Kind::LoreBook]);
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
            self.connection.overrides.clear();
            self.connection.preset = None;
        }
        *self != before
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static READ_TURNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) static READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(crate) static LOADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub(super) fn read_turn() {
    #[cfg(test)]
    READ_TURNS.with(|count| count.set(count.get() + 1));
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
    personas: Vec<String>,
    characters: Vec<String>,
    pending: Vec<Uuid>,
}

impl Unloaded {
    pub fn partial(&self) -> bool {
        !self.path || self.failed
    }
}

fn joined(stored: &[String], loaded: &[String]) -> Vec<String> {
    let mut names = stored.to_vec();
    names.extend(loaded.iter().filter(|name| !stored.contains(name)).cloned());
    names
}

#[derive(Debug, Default)]
pub struct Tally(RefCell<Option<Tallied>>);

#[derive(Debug)]
struct Tallied {
    ids: HashSet<u64>,
    personas: Named,
    characters: Named,
}

#[derive(Debug)]
struct Named {
    role: Role,
    names: Vec<String>,
    firsts: Vec<Uuid>,
}

impl Tally {
    pub(super) fn of(turns: &[Arc<Turn>]) -> Tally {
        Tally(RefCell::new(Some(Tallied::new(turns))))
    }
}

impl Clone for Tally {
    fn clone(&self) -> Tally {
        Tally::default()
    }
}

impl PartialEq for Tally {
    fn eq(&self, _: &Tally) -> bool {
        true
    }
}

type First = (usize, String, Uuid);

fn firsts<'a>(turns: impl IntoIterator<Item = (usize, &'a Turn)>, role: Role) -> Vec<First> {
    let mut firsts: Vec<First> = Vec::new();
    for (at, turn) in turns {
        read_turn();
        for message in &turn.alternates {
            let name = message.participant();
            if message.role() == role && !firsts.iter().any(|(_, known, _)| known == name) {
                firsts.push((at, name.to_owned(), turn.id));
            }
        }
    }
    firsts
}

impl Named {
    fn new(turns: &[Arc<Turn>], role: Role) -> Named {
        let mut named = Named { role, names: Vec::new(), firsts: Vec::new() };
        named.extend(turns);
        named
    }

    fn extend(&mut self, turns: &[Arc<Turn>]) {
        self.add(firsts(turns.iter().map(|turn| &**turn).enumerate(), self.role));
    }

    fn add(&mut self, firsts: Vec<First>) {
        for (_, name, id) in firsts {
            if !self.names.contains(&name) {
                self.names.push(name);
                self.firsts.push(id);
            }
        }
    }

    fn placed(role: Role, mut firsts: Vec<First>) -> Named {
        firsts.sort_by_key(|&(at, ..)| at);
        let mut named = Named::new(&[], role);
        named.add(firsts);
        named
    }

    fn holds(&self, chat: &Chat, id: Uuid) -> bool {
        let Ok(at) = chat.turn_index(id) else {
            return false;
        };
        let mut said = chat.turns[at].alternates.iter().filter(|message| message.role() == self.role);
        said.all(|message| {
            let known = self.names.iter().position(|name| name == message.participant());
            known.and_then(|known| chat.turn_index(self.firsts[known]).ok()).is_some_and(|first| first < at)
        })
    }

    fn update(&mut self, chat: &Chat) {
        let unsaved = &chat.unsaved;
        let first = |id: &Uuid| self.firsts.contains(id);
        let kept =
            !unsaved.removed().iter().any(first) && unsaved.touched().all(|id| !first(&id) && self.holds(chat, id));
        if !kept {
            *self = Named::new(&chat.turns, self.role);
        }
    }
}

impl Tallied {
    fn new(turns: &[Arc<Turn>]) -> Tallied {
        let mut tallied = Tallied {
            ids: HashSet::new(),
            personas: Named::new(&[], Role::User),
            characters: Named::new(&[], Role::Assistant),
        };
        tallied.extend(turns);
        tallied
    }

    fn extend(&mut self, turns: &[Arc<Turn>]) {
        self.ids.extend(turns.iter().map(|turn| id_hash(turn.id)));
        self.personas.extend(turns);
        self.characters.extend(turns);
    }

    fn update(&mut self, chat: &Chat) {
        for &id in chat.unsaved.removed() {
            self.ids.remove(&id_hash(id));
        }
        for id in chat.unsaved.touched() {
            if chat.standing(id).is_ok() {
                self.ids.insert(id_hash(id));
            }
        }
        self.personas.update(chat);
        self.characters.update(chat);
    }
}

const ROLES: [Role; 2] = [Role::User, Role::Assistant];

pub(crate) struct Finished {
    read: Read,
    links: Links,
    ids: HashSet<u64>,
    firsts: [Vec<First>; 2],
}

impl Finished {
    pub(crate) fn new(reader: Reader) -> Result<Finished> {
        let read = reader.finish()?;
        let shapes = read.links();
        let mut links = Links::indexed(&shapes);
        let ids = shapes.iter().map(|(id, ..)| id_hash(*id)).collect();
        let placed: Vec<usize> =
            (read.order.iter().enumerate()).filter(|(_, slot)| slot.is_none()).map(|(at, _)| at).collect();
        for &at in &placed {
            links.link(&shapes, at, &shapes[at]);
        }
        let branches: Vec<(usize, &Turn)> = placed.into_iter().zip(&read.branches).collect();
        let firsts = ROLES.map(|role| firsts(branches.iter().copied(), role));
        Ok(Finished { read, links, ids, firsts })
    }
}

impl Chat {
    pub fn from_bundle(bundle: Bundle) -> Chat {
        let Bundle { meta, mut state, turns, draft } = bundle;
        let prompt = &mut state.prompt;
        prompt.system_prompt.preset.get_or_insert_with(|| builtin::DEFAULT_SYSTEM_PROMPT.to_owned());
        prompt.context_template.preset.get_or_insert_with(|| builtin::DEFAULT_CONTEXT_TEMPLATE.to_owned());
        prompt.instruct_template.preset.get_or_insert_with(|| builtin::DEFAULT_INSTRUCT_TEMPLATE.to_owned());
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

    fn tallied(&self) -> Ref<'_, Tallied> {
        let tallied = self.tally.0.take().map(|mut tallied| {
            tallied.update(self);
            tallied
        });
        let tallied = tallied.filter(|tallied| tallied.ids.len() == self.turns.len());
        self.tally.0.replace(Some(tallied.unwrap_or_else(|| Tallied::new(&self.turns))));
        Ref::map(self.tally.0.borrow(), |tallied| tallied.as_ref().expect("the tally was just made"))
    }

    fn path_seconds(&self) -> f64 {
        let held = self.unsaved.held();
        self.path().into_iter().map(|turn| duration(held.filter(|held| held.id == turn.id).unwrap_or(turn))).sum()
    }

    fn standing_excerpt(&self) -> String {
        let tail = self.tail_turn().and_then(|turn| self.standing(turn.id).ok());
        tail.and_then(Turn::active).map(|message| collapse_extra_whitespace(message.content())).unwrap_or_default()
    }

    pub fn meta(&self) -> Meta {
        let tallied = self.tallied();
        let seconds = self.path_seconds();
        let (seconds, personas, characters) = match &self.unloaded {
            None => (seconds, tallied.personas.names.clone(), tallied.characters.names.clone()),
            Some(unloaded) => (
                seconds + unloaded.seconds.max(0.0),
                joined(&unloaded.personas, &tallied.personas.names),
                joined(&unloaded.characters, &tallied.characters.names),
            ),
        };
        Meta {
            id: self.id.clone(),
            name: self.name.clone(),
            time_created: self.time_created,
            time_modified: self.time_modified,
            time_saved: self.time_saved,
            duration: seconds.round_ties_even() as u64,
            turn_count: self.item_count() as u64,
            last_message_excerpt: self.standing_excerpt(),
            persona: self.state.participants.persona.preset.clone(),
            personas,
            character: self.state.participants.character.preset.clone(),
            characters,
        }
    }

    pub fn to_bundle(&self) -> Bundle {
        Bundle { meta: self.meta(), state: self.state.clone(), turns: self.turns.to_vec(), draft: self.draft.clone() }
    }

    pub fn load(store: &Store, config: &Config) -> Result<Chat> {
        let (mut chat, reader) = Chat::open(store, config, usize::MAX, |_| false)?;
        if let Some(mut reader) = reader {
            while let Some(batch) = reader.next(usize::MAX)? {
                chat.merge(batch);
            }
            while reader.branches(usize::MAX)? {}
            chat.finish_load(reader)?;
        }
        Ok(chat)
    }

    pub(crate) fn open(
        store: &Store,
        config: &Config,
        rows: usize,
        amend: impl FnOnce(&mut State) -> bool,
    ) -> Result<(Chat, Option<Reader>)> {
        #[cfg(test)]
        READS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (bundle, mut reader) = store.reader(rows)?;
        let read: f64 = bundle.turns.iter().map(|turn| duration(turn)).sum();
        let positions = reader.positions();
        let unloaded = Unloaded {
            above: if reader.path_read() { 0 } else { (bundle.meta.turn_count as usize).saturating_sub(positions) },
            path: reader.path_read(),
            read: positions,
            failed: false,
            nodes: reader.read(),
            seconds: if reader.path_read() { 0.0 } else { bundle.meta.duration as f64 - read },
            stored: bundle.meta.duration,
            personas: bundle.meta.personas.clone(),
            characters: bundle.meta.characters.clone(),
            pending: Vec::new(),
        };
        let joins = reader.take_joins().unwrap_or_default();
        let mut chat = Chat { unloaded: Some(unloaded), joins, ..Chat::from_bundle(bundle) };
        let reader = match reader.read() < reader.total {
            true => Some(reader),
            false => {
                chat.finish_load(reader)?;
                None
            }
        };
        if amend(&mut chat.state) {
            chat.unsaved.change_state();
        }
        chat.normalize_state(config);
        drop(chat.tallied());
        #[cfg(test)]
        LOADS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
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
        if let Some(tallied) = self.tally.0.get_mut() {
            tallied.extend(&self.turns[from..]);
        }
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
        let on_path = (finished.read.order.iter().enumerate()).filter(|(_, slot)| slot.is_some()).map(|(at, _)| at);
        let mut own: Vec<(usize, &Turn)> = on_path.chain(count..turns.len()).map(|at| (at, &*turns[at])).collect();
        own.retain(|(_, turn)| !removed.contains(&turn.id));
        let [personas, characters] = [0, 1].map(|role| {
            let mut placed = mem::take(&mut finished.firsts[role]);
            placed.extend(firsts(own.iter().copied(), ROLES[role]));
            Named::placed(ROLES[role], placed)
        });
        let mut ids = mem::take(&mut finished.ids);
        ids.extend(turns[count..].iter().map(|turn| id_hash(turn.id)));
        for &id in &removed {
            ids.remove(&id_hash(id));
        }
        self.tally = Tally(RefCell::new(Some(Tallied { ids, personas, characters })));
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
