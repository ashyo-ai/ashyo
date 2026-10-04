use std::fs;
use std::path::Path;

use serde_json::Value;

use super::journal::repair_journal;
use super::settings::KINDS;
use super::{
    Bundle, Chat, Meta, Result, Role, State, Turn, Unsaved, meta_to_string, parse_meta, parse_state, state_to_string,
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

fn participant_names(turns: &[Turn], role: Role) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for message in turns.iter().flat_map(|turn| &turn.alternates) {
        let name = message.participant();
        if message.role() == role && !names.iter().any(|known| known == name) {
            names.push(name.to_owned());
        }
    }
    names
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
            turns,
            unsaved: Unsaved::default(),
            ..Chat::new(None)
        }
    }

    pub fn meta(&self) -> Meta {
        Meta {
            id: self.id.clone(),
            name: self.name.clone(),
            time_created: self.time_created,
            time_modified: self.time_modified,
            time_saved: self.time_saved,
            duration: self.duration(),
            turn_count: self.item_count() as u64,
            last_message_excerpt: self.excerpt(),
            persona: self.state.participants.persona.preset.clone(),
            personas: participant_names(&self.turns, Role::User),
            character: self.state.participants.character.preset.clone(),
            characters: participant_names(&self.turns, Role::Assistant),
        }
    }

    pub fn to_bundle(&self) -> Bundle {
        Bundle { meta: self.meta(), state: self.state.clone(), turns: self.turns.clone() }
    }

    pub fn load(dir: &Path, config: &Config) -> Result<Chat> {
        let mut chat = Chat::from_bundle(Bundle::read(dir)?);
        repair_journal(dir)?;
        chat.normalize_state(dir, config)?;
        let store = Store::new(dir);
        sweep_chat_context_records(&store, &chat)?;
        chat.context_item_index = Some(index_context_item_log(&store)?);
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
