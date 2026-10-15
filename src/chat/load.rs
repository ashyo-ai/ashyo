use std::cell::{Ref, RefCell};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use serde_json::Value;

use super::database::{Batch, Reader};
use super::domain::{Placement, Revision, collapse_extra_whitespace};
use super::settings::KINDS;
use super::{Bundle, Chat, Message, Meta, Result, Role, State, Turn, Unsaved};
use crate::config::{API_KEY, Config, HeldKey, Kind, builtin};
use crate::text::is_blank;

impl State {
    pub(crate) fn normalize(&mut self, config: &Config) -> bool {
        KINDS.into_iter().fold(false, |changed, kind| self.delete_selection(kind, config) | changed)
    }

    pub(crate) fn delete_selection(&mut self, kind: Kind, config: &Config) -> bool {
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
    pub total: usize,
    seconds: f64,
    stored: u64,
    personas: Vec<String>,
    characters: Vec<String>,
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
    ids: HashSet<String>,
    personas: Named,
    characters: Named,
}

#[derive(Debug)]
struct Named {
    role: Role,
    names: Vec<String>,
    firsts: Vec<String>,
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

impl Named {
    fn new(turns: &[Turn], role: Role) -> Named {
        let mut named = Named { role, names: Vec::new(), firsts: Vec::new() };
        named.extend(turns);
        named
    }

    fn extend(&mut self, turns: &[Turn]) {
        for turn in turns {
            read_turn();
            for message in &turn.alternates {
                let name = message.participant();
                if message.role() == self.role && !self.names.iter().any(|known| known == name) {
                    self.names.push(name.to_owned());
                    self.firsts.push(turn.id.clone());
                }
            }
        }
    }

    fn holds(&self, chat: &Chat, id: &str) -> bool {
        let Ok(at) = chat.turn_index(id) else {
            return false;
        };
        let mut said = chat.turns[at].alternates.iter().filter(|message| message.role() == self.role);
        said.all(|message| {
            let known = self.names.iter().position(|name| name == message.participant());
            known.and_then(|known| chat.turn_index(&self.firsts[known]).ok()).is_some_and(|first| first < at)
        })
    }

    fn update(&mut self, chat: &Chat) {
        let unsaved = &chat.unsaved;
        let first = |id: &String| self.firsts.contains(id);
        let kept =
            !unsaved.removed().iter().any(first) && unsaved.touched().all(|id| !first(id) && self.holds(chat, id));
        if !kept {
            *self = Named::new(&chat.turns, self.role);
        }
    }
}

impl Tallied {
    fn new(turns: &[Turn]) -> Tallied {
        let mut tallied = Tallied {
            ids: HashSet::new(),
            personas: Named::new(&[], Role::User),
            characters: Named::new(&[], Role::Assistant),
        };
        tallied.extend(turns);
        tallied
    }

    fn extend(&mut self, turns: &[Turn]) {
        self.ids.extend(turns.iter().map(|turn| turn.id.clone()));
        self.personas.extend(turns);
        self.characters.extend(turns);
    }

    fn update(&mut self, chat: &Chat) {
        for id in chat.unsaved.removed() {
            self.ids.remove(id);
        }
        for id in chat.unsaved.touched() {
            if chat.standing(id).is_ok() {
                self.ids.insert(id.clone());
            }
        }
        self.personas.update(chat);
        self.characters.update(chat);
    }
}

pub(crate) struct Finished {
    turns: Vec<Turn>,
    placement: Placement,
    tally: Tally,
}

impl Finished {
    pub(crate) fn new(reader: &Reader, read: Arc<Vec<Turn>>, leaf: Option<&str>) -> Result<Finished> {
        reader.finish(&read)?;
        let mut turns: Vec<(i64, Turn)> = reader.seqs.iter().copied().zip(Arc::unwrap_or_clone(read)).collect();
        turns.sort_unstable_by_key(|&(seq, _)| seq);
        let turns: Vec<Turn> = turns.into_iter().map(|(_, turn)| turn).collect();
        let tally = Tally(RefCell::new(Some(Tallied::new(&turns))));
        Ok(Finished { placement: Placement::new(&turns, leaf), tally, turns })
    }
}

impl Chat {
    pub fn from_bundle(bundle: Bundle) -> Chat {
        let Bundle { meta, mut state, turns } = bundle;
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
        let tail = self.leaf().and_then(|id| self.standing(id).ok());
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
        Bundle { meta: self.meta(), state: self.state.clone(), turns: self.turns.to_vec() }
    }

    pub fn load(path: &Path, config: &Config) -> Result<Chat> {
        let (mut chat, reader) = Chat::open(path, config, usize::MAX, |_| false)?;
        if let Some(mut reader) = reader {
            while let Some(batch) = reader.next(usize::MAX)? {
                chat.merge(batch);
            }
            chat.finish_load(&reader)?;
        }
        Ok(chat)
    }

    pub(crate) fn open(
        path: &Path,
        config: &Config,
        rows: usize,
        amend: impl FnOnce(&mut State) -> bool,
    ) -> Result<(Chat, Option<Reader>)> {
        let (bundle, reader) = Reader::open(path, rows)?;
        let read: f64 = bundle.turns.iter().map(duration).sum();
        let unloaded = Unloaded {
            above: if reader.path_read() { 0 } else { (bundle.meta.turn_count as usize).saturating_sub(reader.read()) },
            path: reader.path_read(),
            read: reader.read(),
            total: reader.total,
            seconds: if reader.path_read() { 0.0 } else { bundle.meta.duration as f64 - read },
            stored: bundle.meta.duration,
            personas: bundle.meta.personas.clone(),
            characters: bundle.meta.characters.clone(),
        };
        let mut chat = Chat { unloaded: Some(unloaded), ..Chat::from_bundle(bundle) };
        let reader = match reader.read() < reader.total {
            true => Some(reader),
            false => {
                chat.finish_load(&reader)?;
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
        unloaded.read = batch.read;
        if batch.path {
            unloaded.seconds -= batch.turns.iter().map(duration).sum::<f64>();
            unloaded.above = unloaded.above.saturating_sub(batch.turns.len());
        }
        if batch.path_read {
            (unloaded.path, unloaded.above, unloaded.seconds) = (true, 0, 0.0);
        }
        if let Some(tallied) = self.tally.0.get_mut() {
            tallied.extend(&batch.turns);
        }
        let from = self.turns.len();
        self.turns_mut().extend(batch.turns);
        self.place_merged(from, batch.path);
    }

    pub(crate) fn finish_load(&mut self, reader: &Reader) -> Result<()> {
        let finished = Finished::new(reader, std::mem::take(&mut self.turns), self.state.leaf.as_deref())?;
        self.land_load(finished);
        Ok(())
    }

    pub(crate) fn land_load(&mut self, finished: Finished) -> Arc<Vec<Turn>> {
        self.revision = Revision::default();
        let stored = self.unloaded.take().map(|unloaded| unloaded.stored);
        (self.placement, self.tally) = (finished.placement, finished.tally);
        let read = std::mem::replace(&mut self.turns, Arc::new(finished.turns));
        if stored.is_some_and(|stored| stored != self.meta().duration) {
            self.unsaved.change_state();
        }
        read
    }
}

impl Chat {
    pub(crate) fn take_held_key(&mut self, config: &Config) -> Option<HeldKey> {
        let provider = self.provider(config)?;
        let key = match self.state.connection.overrides.get(API_KEY)? {
            Value::String(key) if !is_blank(key) => Some(key.clone()),
            Value::String(_) | Value::Null => None,
            _ => return None,
        };
        self.state.connection.overrides.shift_remove(API_KEY);
        self.mark_modified();
        let holder = (self.name.clone()).filter(|name| !is_blank(name)).unwrap_or_else(|| self.id.clone());
        key.map(|key| HeldKey { holder, provider, key })
    }

    pub(crate) fn normalize_state(&mut self, config: &Config) -> bool {
        let changed = self.state.normalize(config);
        if changed {
            self.unsaved.change_state_unless_fresh();
        }
        changed
    }
}
