//! Converting between a [`Chat`] and its bundle, and loading a chat with normalization against
//! the config.

use std::path::Path;

use super::domain::stamp;
use super::write::write_file;
use super::{Bundle, Chat, Meta, Result, Role, State, Turn, messages_to_string, state_to_string};
use crate::config::{Config, builtin};

/// Whether `items` holds one named `name`.
fn exists<T>(items: &[T], name: &str, item_name: impl Fn(&T) -> &str) -> bool {
    items.iter().any(|item| item_name(item) == name)
}

/// Whether `preset` names none of `items`; no selection is never missing.
fn missing<T>(preset: Option<&str>, items: &[T], item_name: impl Fn(&T) -> &str) -> bool {
    preset.is_some_and(|name| !exists(items, name, item_name))
}

/// Point every selection of `state` naming a config item that no longer exists elsewhere: a
/// connection preset to none; a sampler preset to none, clearing its overrides; a system prompt,
/// persona, or character to the shipped default, clearing its overrides; a context or instruct
/// template to the shipped default. Returns whether anything changed.
fn normalize_state(state: &mut State, config: &Config) -> bool {
    let mut changed = false;
    let connection = &mut state.connection;
    if missing(
        connection.preset.as_deref(),
        &config.connection_presets,
        |item| &item.name,
    ) {
        connection.preset = None;
        changed = true;
    }
    let samplers = &mut state.samplers;
    if missing(
        samplers.chat_completions.preset.as_deref(),
        &config.sampler_presets.chat_completions,
        |item| &item.name,
    ) {
        samplers.chat_completions.preset = None;
        samplers.chat_completions.overrides.clear();
        changed = true;
    }
    if missing(
        samplers.text_completions.preset.as_deref(),
        &config.sampler_presets.text_completions,
        |item| &item.name,
    ) {
        samplers.text_completions.preset = None;
        samplers.text_completions.overrides.clear();
        changed = true;
    }
    let prompt = &mut state.prompt;
    if missing(
        prompt.system_prompt.preset.as_deref(),
        &config.system_prompts,
        |item| &item.name,
    ) {
        prompt.system_prompt.preset = Some(builtin::DEFAULT_SYSTEM_PROMPT.to_owned());
        prompt.system_prompt.overrides.clear();
        changed = true;
    }
    if missing(
        prompt.context_template.preset.as_deref(),
        &config.context_templates,
        |item| &item.name,
    ) {
        prompt.context_template.preset = Some(builtin::DEFAULT_CONTEXT_TEMPLATE.to_owned());
        changed = true;
    }
    if missing(
        prompt.instruct_template.preset.as_deref(),
        &config.instruct_templates,
        |item| &item.name,
    ) {
        prompt.instruct_template.preset = Some(builtin::DEFAULT_INSTRUCT_TEMPLATE.to_owned());
        changed = true;
    }
    let participants = &mut state.participants;
    if !exists(&config.personas, &participants.persona.preset, |item| {
        &item.name
    }) {
        participants.persona.preset = builtin::DEFAULT_PERSONA.to_owned();
        participants.persona.overrides.clear();
        changed = true;
    }
    if !exists(&config.characters, &participants.character.preset, |item| {
        &item.name
    }) {
        participants.character.preset = builtin::DEFAULT_CHARACTER.to_owned();
        participants.character.overrides.clear();
        changed = true;
    }
    changed
}

/// The distinct participant names of the messages with `role` across every alternate of
/// `turns`, in first-appearance order.
fn participant_names(turns: &[Turn], role: Role) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for message in turns.iter().flat_map(|turn| &turn.alternates) {
        if message.role == role
            && let Some(name) = &message.participant
            && !names.contains(name)
        {
            names.push(name.clone());
        }
    }
    names
}

impl Chat {
    /// The chat a bundle holds: the id, name, and times of its `meta.json`, its state, and its
    /// turns. A system prompt, context template, or instruct template selection of none becomes
    /// the shipped default.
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
        }
    }

    /// The chat as a bundle, its `meta.json` summary derived from the chat.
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

    /// Stamp the participant of every user and assistant message without one. Returns whether
    /// any was stamped.
    fn normalize_message_participants(&mut self) -> bool {
        let mut changed = false;
        for turn in &mut self.turns {
            for message in &mut turn.alternates {
                changed |= stamp(&self.state, message);
            }
        }
        changed
    }

    /// Read the chat in `dir` and normalize it against `config`: selections of config items
    /// that no longer exist are reset, then messages without a participant are stamped.
    /// `state.json` is rewritten if the state changed, and `messages.jsonl` if any message was
    /// stamped.
    pub fn load(dir: &Path, config: &Config) -> Result<Chat> {
        let mut chat = Chat::from_bundle(Bundle::read(dir)?);
        if normalize_state(&mut chat.state, config) {
            write_file(&dir.join("state.json"), &state_to_string(&chat.state))?;
        }
        if chat.normalize_message_participants() {
            write_file(
                &dir.join("messages.jsonl"),
                &messages_to_string(&chat.turns),
            )?;
        }
        Ok(chat)
    }
}
