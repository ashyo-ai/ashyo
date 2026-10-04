use std::cell::{Ref, RefCell};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use serde_json::Value;

use super::domain::collapse_extra_whitespace;
use super::journal::repair_journal;
use super::settings::KINDS;
use super::{
    Bundle, Chat, Message, Meta, Result, Role, State, Turn, Unsaved, meta_to_string, parse_meta, parse_state,
    state_to_string,
};
use crate::config::{API_KEY, Config, HeldKey, Kind, builtin};
use crate::context::{Store, index_context_item_log, sweep_chat_context_records};
use crate::files::{io_error, read_optional, write_atomic};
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

#[derive(Debug, Default)]
pub struct Tally(RefCell<Option<Tallied>>);

#[derive(Debug)]
struct Tallied {
    durations: HashMap<String, f64>,
    seconds: f64,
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
        for turn in turns {
            read_turn();
            for message in &turn.alternates {
                let name = message.participant();
                if message.role() == role && !named.names.iter().any(|known| known == name) {
                    named.names.push(name.to_owned());
                    named.firsts.push(turn.id.clone());
                }
            }
        }
        named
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
        let durations: HashMap<String, f64> =
            turns.iter().inspect(|_| read_turn()).map(|turn| (turn.id.clone(), duration(turn))).collect();
        Tallied {
            seconds: turns.iter().filter_map(|turn| durations.get(&turn.id)).sum(),
            durations,
            personas: Named::new(turns, Role::User),
            characters: Named::new(turns, Role::Assistant),
        }
    }

    fn update(&mut self, chat: &Chat) {
        for id in chat.unsaved.removed() {
            self.seconds -= self.durations.remove(id).unwrap_or(0.0);
        }
        for id in chat.unsaved.touched() {
            let Ok(turn) = chat.standing(id) else {
                continue;
            };
            let now = duration(turn);
            self.seconds += now - self.durations.insert(id.clone(), now).unwrap_or(0.0);
        }
        self.personas.update(chat);
        self.characters.update(chat);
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
        let tallied = tallied.filter(|tallied| tallied.durations.len() == self.turns.len());
        self.tally.0.replace(Some(tallied.unwrap_or_else(|| Tallied::new(&self.turns))));
        Ref::map(self.tally.0.borrow(), |tallied| tallied.as_ref().expect("the tally was just made"))
    }

    fn standing_excerpt(&self) -> String {
        let tail = self.leaf().and_then(|id| self.standing(id).ok());
        tail.and_then(Turn::active).map(|message| collapse_extra_whitespace(message.content())).unwrap_or_default()
    }

    pub fn duration(&self) -> u64 {
        self.tallied().seconds.round_ties_even() as u64
    }

    pub fn meta(&self) -> Meta {
        let tallied = self.tallied();
        Meta {
            id: self.id.clone(),
            name: self.name.clone(),
            time_created: self.time_created,
            time_modified: self.time_modified,
            time_saved: self.time_saved,
            duration: tallied.seconds.round_ties_even() as u64,
            turn_count: self.item_count() as u64,
            last_message_excerpt: self.standing_excerpt(),
            persona: self.state.participants.persona.preset.clone(),
            personas: tallied.personas.names.clone(),
            character: self.state.participants.character.preset.clone(),
            characters: tallied.characters.names.clone(),
        }
    }

    pub fn to_bundle(&self) -> Bundle {
        Bundle { meta: self.meta(), state: self.state.clone(), turns: self.turns.to_vec() }
    }

    pub fn load(dir: &Path, config: &Config) -> Result<Chat> {
        let mut chat = Chat::from_bundle(Bundle::read(dir)?);
        repair_journal(dir)?;
        chat.normalize_state(dir, config)?;
        let store = Store::new(dir);
        sweep_chat_context_records(&store, &chat)?;
        chat.context_item_index = Some(index_context_item_log(&store)?);
        drop(chat.tallied());
        #[cfg(test)]
        LOADS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(chat)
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
        self.state.connection.overrides.remove(API_KEY);
        self.mark_modified();
        let holder = (self.name.clone()).filter(|name| !is_blank(name)).unwrap_or_else(|| self.id.clone());
        key.map(|key| HeldKey { holder, provider, key })
    }

    pub(crate) fn normalize_state(&mut self, dir: &Path, config: &Config) -> Result<bool> {
        let changed = self.state.normalize(config);
        if changed {
            write_state(dir, &self.state)?;
        }
        Ok(changed)
    }
}

pub(crate) fn write_state(dir: &Path, state: &State) -> Result<()> {
    fs::create_dir_all(dir).map_err(io_error(dir))?;
    write_atomic(&dir.join("state.json"), &state_to_string(state))?;
    Ok(())
}

pub(crate) fn rewrite_state(dir: &Path, change: impl FnOnce(&mut State) -> bool) -> Result<bool> {
    let path = dir.join("state.json");
    let text = fs::read_to_string(&path).map_err(io_error(&path))?;
    let mut state = parse_state(&text)?;
    let changed = change(&mut state);
    if changed {
        write_atomic(&path, &state_to_string(&state))?;
        summarize_state(dir, &state)?;
    }
    Ok(changed)
}

pub(crate) fn summarize_state(dir: &Path, state: &State) -> Result<()> {
    let path = dir.join("meta.json");
    let Some(text) = read_optional(&path)? else {
        return Ok(());
    };
    let mut meta = parse_meta(&text)?;
    let participants = &state.participants;
    if meta.persona == participants.persona.preset && meta.character == participants.character.preset {
        return Ok(());
    }
    meta.persona.clone_from(&participants.persona.preset);
    meta.character.clone_from(&participants.character.preset);
    write_atomic(&path, &meta_to_string(&meta))?;
    Ok(())
}
