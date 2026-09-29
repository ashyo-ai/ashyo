use std::collections::HashMap;
use std::fs;
use std::path::Path;

use super::write::write_file;
use super::{Bundle, Chat, Error, Meta, Result, Role, State, Turn, parse_state, state_to_string};
use crate::config::{Config, builtin};
use crate::context::{Store, index_context_item_log, sweep_chat_context_records};

fn exists<T>(items: &[T], name: &str, item_name: impl Fn(&T) -> &str) -> bool {
    items.iter().any(|item| item_name(item) == name)
}

/// No selection is never missing.
fn missing<T>(preset: Option<&str>, items: &[T], item_name: impl Fn(&T) -> &str) -> bool {
    preset.is_some_and(|name| !exists(items, name, item_name))
}

impl State {
    /// Repoint dangling selections to none or the shipped default, then refresh the connection.
    pub(crate) fn normalize(&mut self, config: &Config) -> bool {
        let before = self.clone();
        let connection = &mut self.connection;
        if missing(
            connection.preset.as_deref(),
            &config.connection_presets,
            |item| &item.name,
        ) {
            connection.preset = None;
        }
        if self.refresh_connection(config).is_err() {
            self.connection.overrides.clear();
            self.connection.preset = None;
        }
        let samplers = &mut self.samplers;
        if missing(
            samplers.chat_completions.preset.as_deref(),
            &config.sampler_presets.chat_completions,
            |item| &item.name,
        ) {
            samplers.chat_completions.preset = None;
            samplers.chat_completions.overrides.clear();
        }
        if missing(
            samplers.text_completions.preset.as_deref(),
            &config.sampler_presets.text_completions,
            |item| &item.name,
        ) {
            samplers.text_completions.preset = None;
            samplers.text_completions.overrides.clear();
        }
        let prompt = &mut self.prompt;
        if missing(
            prompt.system_prompt.preset.as_deref(),
            &config.system_prompts,
            |item| &item.name,
        ) {
            prompt.system_prompt.preset = Some(builtin::DEFAULT_SYSTEM_PROMPT.to_owned());
            prompt.system_prompt.overrides.clear();
        }
        if missing(
            prompt.context_template.preset.as_deref(),
            &config.context_templates,
            |item| &item.name,
        ) {
            prompt.context_template.preset = Some(builtin::DEFAULT_CONTEXT_TEMPLATE.to_owned());
        }
        if missing(
            prompt.instruct_template.preset.as_deref(),
            &config.instruct_templates,
            |item| &item.name,
        ) {
            prompt.instruct_template.preset = Some(builtin::DEFAULT_INSTRUCT_TEMPLATE.to_owned());
        }
        let participants = &mut self.participants;
        if !exists(&config.personas, &participants.persona.preset, |item| {
            &item.name
        }) {
            participants.persona.preset = builtin::DEFAULT_PERSONA.to_owned();
            participants.persona.overrides.clear();
        }
        if !exists(&config.characters, &participants.character.preset, |item| {
            &item.name
        }) {
            participants.character.preset = builtin::DEFAULT_CHARACTER.to_owned();
            participants.character.overrides.clear();
        }
        *self != before
    }
}

/// Distinct, across every alternate, in first-appearance order.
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
    /// A none system prompt, context, or instruct template selection becomes the shipped default.
    pub fn from_bundle(bundle: Bundle) -> Chat {
        let Bundle {
            meta,
            mut state,
            turns,
        } = bundle;
        let prompt = &mut state.prompt;
        prompt
            .system_prompt
            .preset
            .get_or_insert_with(|| builtin::DEFAULT_SYSTEM_PROMPT.to_owned());
        prompt
            .context_template
            .preset
            .get_or_insert_with(|| builtin::DEFAULT_CONTEXT_TEMPLATE.to_owned());
        prompt
            .instruct_template
            .preset
            .get_or_insert_with(|| builtin::DEFAULT_INSTRUCT_TEMPLATE.to_owned());
        Chat {
            id: meta.id,
            name: meta.name,
            time_created: meta.time_created,
            time_modified: meta.time_modified,
            time_saved: meta.time_saved,
            state,
            turns,
            context_item_index: None,
            streaming: false,
            active_request: None,
            prompt_snapshots: HashMap::new(),
            prompt_total: None,
            opening: 0,
        }
    }

    /// The `meta.json` summary is derived from the chat.
    pub fn to_bundle(&self) -> Bundle {
        Bundle {
            meta: Meta {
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
            },
            state: self.state.clone(),
            turns: self.turns.clone(),
        }
    }

    /// Rewrites `state.json` if normalizing changed it; prunes dropped messages' context records.
    pub fn load(dir: &Path, config: &Config) -> Result<Chat> {
        let mut chat = Chat::from_bundle(Bundle::read(dir)?);
        chat.normalize_state(dir, config)?;
        let store = Store::new(dir);
        sweep_chat_context_records(&store, &chat)?;
        chat.context_item_index = Some(index_context_item_log(&store)?);
        Ok(chat)
    }
}

impl Chat {
    /// Writes `state.json` only if normalizing changed anything, creating `dir` if missing.
    pub(crate) fn normalize_state(&mut self, dir: &Path, config: &Config) -> Result<bool> {
        let changed = self.state.normalize(config);
        if changed {
            fs::create_dir_all(dir).map_err(|source| Error::Io {
                path: dir.to_owned(),
                source,
            })?;
            write_file(&dir.join("state.json"), &state_to_string(&self.state))?;
        }
        Ok(changed)
    }
}

pub(crate) fn rewrite_state(dir: &Path, change: impl FnOnce(&mut State) -> bool) -> Result<()> {
    let path = dir.join("state.json");
    let text = fs::read_to_string(&path).map_err(|source| Error::Io {
        path: path.clone(),
        source,
    })?;
    let mut state = parse_state(&text)?;
    if change(&mut state) {
        write_file(&path, &state_to_string(&state))?;
    }
    Ok(())
}
