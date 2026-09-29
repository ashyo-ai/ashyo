
use log::debug;
use serde_json::{Map, Value};

use super::{Chat, Error, HumanMessage, Message, Overrides, Result, Role, State, Turn};
use crate::config::node::Item;
use crate::config::value::Scalar;
use crate::config::{
    self, Character, Config, ContextTemplate, EndpointIntent, InstructTemplate, Kind, Persona,
    Protocol, Provider, ProviderEndpoint, ProviderKey, StopSequence,
};
use crate::prompt::{apply_context_formatting, expand_participant_names};
use crate::view;

/// A field of a chat's selected item.
#[derive(Debug, Clone, PartialEq)]
pub struct Setting {
    /// What the chat reads: its override, else the item's value.
    pub value: Value,
    /// The item's value.
    pub base: Value,
}

/// A change to a chat's settings. Each part left at its default changes nothing; the parts apply
/// in field order, the sampler parts to the protocol the connection has once its parts applied.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SettingsPatch {
    /// Replace the banned tokens applied under every text-completions sampler preset.
    pub global_banned_tokens: Option<Vec<String>>,
    /// Select a connection preset, or none, clearing the connection overrides.
    pub connection_preset: Option<Option<String>>,
    /// Clear the connection overrides and override the provider, or with none also deselect the
    /// connection preset.
    pub connection_provider: Option<Option<ProviderKey>>,
    /// Override the protocol; a provider that does not speak it gets its first protocol.
    pub connection_protocol: Option<Protocol>,
    /// Connection fields whose overrides to remove.
    pub connection_resets: Vec<String>,
    /// Connection fields to override.
    pub connection_overrides: Overrides,
    /// Select a sampler preset, or none, keeping the sampler overrides.
    pub sampler_preset: Option<Option<String>>,
    /// Clear the sampler overrides, when the sampler preset is left alone or changes.
    pub discard_sampler_overrides: bool,
    /// Sampler fields whose overrides to remove.
    pub sampler_resets: Vec<String>,
    /// Override every sampler with its schema default wherever the preset differs from it.
    pub use_sampler_defaults: bool,
    /// Sampler fields to override.
    pub sampler_overrides: Overrides,
    /// Replace the names of the sampler groups hidden for this chat; ignored without a protocol.
    pub sampler_hidden_groups: Option<Vec<String>>,
    /// Select a system prompt, or none for the shipped default, keeping its override.
    pub system_prompt_preset: Option<Option<String>>,
    /// Remove the system prompt's content override.
    pub discard_system_prompt_override: bool,
    /// Override the system prompt's content, or with none remove its override.
    pub system_prompt: Option<Option<String>>,
    /// Select a context template, or none for the shipped default.
    pub context_template: Option<Option<String>>,
    /// Select an instruct template, or none for the shipped default.
    pub instruct_template: Option<Option<String>>,
    /// Select a persona, clearing its overrides if it differs from the selected one.
    pub persona: Option<String>,
    /// Select a character, clearing its overrides if it differs from the selected one, and seed a
    /// chat without turns with its greetings.
    pub character: Option<String>,
    /// Persona fields whose overrides to remove.
    pub persona_resets: Vec<String>,
    /// Character fields whose overrides to remove.
    pub character_resets: Vec<String>,
    /// Persona fields to override.
    pub persona_overrides: Overrides,
    /// Character fields to override.
    pub character_overrides: Overrides,
}

/// A [`SettingsPatch`] changing only the parts given as `part: value`, every other part left at
/// its default, changing nothing.
#[macro_export]
macro_rules! settings_patch {
    ($($part:ident: $value:expr),+ $(,)?) => {
        $crate::chat::SettingsPatch {
            $($part: $value,)+
            ..$crate::chat::SettingsPatch::default()
        }
    };
}

/// What a log entry shows in place of an API key.
const REDACTED: &str = "[redacted]";

impl SettingsPatch {
    /// A copy for a log entry: an API key among the connection overrides shown as redacted.
    pub(crate) fn redacted(&self) -> SettingsPatch {
        let mut patch = self.clone();
        if let Some(key) = patch.connection_overrides.get_mut("api_key") {
            *key = Value::from(REDACTED);
        }
        patch
    }
}

/// Every kind, in the order a state holds their selections.
pub(super) const KINDS: [Kind; 8] = [
    Kind::Connection,
    Kind::ChatCompletions,
    Kind::TextCompletions,
    Kind::SystemPrompt,
    Kind::ContextTemplate,
    Kind::InstructTemplate,
    Kind::Persona,
    Kind::Character,
];

/// The path of the selection of `kind` within a state.
fn selection_path(kind: Kind) -> &'static str {
    match kind {
        Kind::Connection => "connection",
        Kind::ChatCompletions => "samplers.chat_completions",
        Kind::TextCompletions => "samplers.text_completions",
        Kind::SystemPrompt => "prompt.system_prompt",
        Kind::ContextTemplate => "prompt.context_template",
        Kind::InstructTemplate => "prompt.instruct_template",
        Kind::Persona => "participants.persona",
        Kind::Character => "participants.character",
    }
}

/// The `state.json` path of the selection of `kind`.
fn state_path(kind: Kind) -> String {
    format!("state.{}", selection_path(kind))
}

fn overrides_path(kind: Kind) -> String {
    format!("{}.overrides", state_path(kind))
}

fn unknown_key(kind: Kind, key: &str) -> Error {
    Error::UnknownKey {
        path: format!("{}.{key}", overrides_path(kind)),
    }
}

/// The item of `items` named `selection`, or else the one named `default`.
fn current<'a, T: Item>(
    items: &'a [T],
    kind: Kind,
    selection: Option<&str>,
    default: &str,
) -> Result<&'a T> {
    let find = |name: &str| items.iter().find(|item| item.name() == name);
    selection
        .and_then(find)
        .or_else(|| find(default))
        .ok_or_else(|| {
            crate::config::Error::UnknownItem {
                kind,
                name: default.to_owned(),
            }
            .into()
        })
}

/// Whether `text` is empty once spaces, tabs, line feeds, carriage returns, and form feeds are
/// trimmed from both ends.
fn is_blank(text: &str) -> bool {
    text.trim_matches([' ', '\t', '\n', '\r', '\x0c'])
        .is_empty()
}

/// Add `value` to `strings` if it is not blank and not already there.
fn collect_stop(strings: &mut Vec<String>, value: &str) {
    if !is_blank(value) && !strings.iter().any(|known| known == value) {
        strings.push(value.to_owned());
    }
}

/// Collect a stop value: a string, or each string of a list; anything else adds nothing.
fn collect_stop_value(strings: &mut Vec<String>, value: &Value) {
    match value {
        Value::String(text) => collect_stop(strings, text),
        Value::Array(items) => {
            for item in items.iter().filter_map(Value::as_str) {
                collect_stop(strings, item);
            }
        }
        _ => {}
    }
}

impl State {
    /// The name of the item of `kind` selected, if any.
    pub fn selection(&self, kind: Kind) -> Option<&str> {
        match kind {
            Kind::Connection => self.connection.preset.as_deref(),
            Kind::ChatCompletions => self.samplers.chat_completions.preset.as_deref(),
            Kind::TextCompletions => self.samplers.text_completions.preset.as_deref(),
            Kind::SystemPrompt => self.prompt.system_prompt.preset.as_deref(),
            Kind::ContextTemplate => self.prompt.context_template.preset.as_deref(),
            Kind::InstructTemplate => self.prompt.instruct_template.preset.as_deref(),
            Kind::Persona => Some(&self.participants.persona.preset),
            Kind::Character => Some(&self.participants.character.preset),
        }
    }

    /// Select the item of `kind` named `name`; none selects a persona's or character's shipped
    /// default, as a persona or character is always selected.
    pub(super) fn select(&mut self, kind: Kind, name: Option<String>) {
        let participant = |name: Option<String>| {
            name.unwrap_or_else(|| kind.default_name().unwrap_or_default().to_owned())
        };
        match kind {
            Kind::Connection => self.connection.preset = name,
            Kind::ChatCompletions => self.samplers.chat_completions.preset = name,
            Kind::TextCompletions => self.samplers.text_completions.preset = name,
            Kind::SystemPrompt => self.prompt.system_prompt.preset = name,
            Kind::ContextTemplate => self.prompt.context_template.preset = name,
            Kind::InstructTemplate => self.prompt.instruct_template.preset = name,
            Kind::Persona => self.participants.persona.preset = participant(name),
            Kind::Character => self.participants.character.preset = participant(name),
        }
    }

    /// The overrides of `kind`'s selection; none for a template, whose selection keeps none.
    pub fn overrides(&self, kind: Kind) -> Option<&Overrides> {
        match kind {
            Kind::Connection => Some(&self.connection.overrides),
            Kind::ChatCompletions => Some(&self.samplers.chat_completions.overrides),
            Kind::TextCompletions => Some(&self.samplers.text_completions.overrides),
            Kind::SystemPrompt => Some(&self.prompt.system_prompt.overrides),
            Kind::ContextTemplate | Kind::InstructTemplate => None,
            Kind::Persona => Some(&self.participants.persona.overrides),
            Kind::Character => Some(&self.participants.character.overrides),
        }
    }

    fn overrides_mut(&mut self, kind: Kind) -> Result<&mut Overrides> {
        match kind {
            Kind::Connection => Ok(&mut self.connection.overrides),
            Kind::ChatCompletions => Ok(&mut self.samplers.chat_completions.overrides),
            Kind::TextCompletions => Ok(&mut self.samplers.text_completions.overrides),
            Kind::SystemPrompt => Ok(&mut self.prompt.system_prompt.overrides),
            Kind::ContextTemplate | Kind::InstructTemplate => Err(Error::NoOverrides { kind }),
            Kind::Persona => Ok(&mut self.participants.persona.overrides),
            Kind::Character => Ok(&mut self.participants.character.overrides),
        }
    }

    /// Refuse, with its path under `root`, a selection naming no item of its kind or an override
    /// the item's field refuses, as a load refuses a config value; keep each override in the
    /// form a field decodes it to.
    pub(crate) fn validate(&mut self, config: &Config, root: &str) -> config::Result<()> {
        for kind in KINDS {
            let path = format!("{root}.{}", selection_path(kind));
            if let Some(name) = self.selection(kind)
                && !config.item_exists(kind, name)
            {
                return Err(config::Error::InvalidValue {
                    path: format!("{path}.preset"),
                });
            }
            let Ok(overrides) = self.overrides_mut(kind) else {
                continue;
            };
            let path = format!("{path}.overrides");
            for (key, value) in overrides.iter_mut() {
                *value = match config.decode_field(kind, key, value, &path) {
                    Err(config::Error::NotOverridable { key }) => {
                        return Err(config::Error::UnknownKey {
                            path: format!("{path}.{key}"),
                        });
                    }
                    result => result?,
                };
            }
        }
        Ok(())
    }

    /// Point the selection of `kind` naming `name` at `new_name` instead. Returns whether it
    /// changed.
    pub(crate) fn rename_selection(&mut self, kind: Kind, name: &str, new_name: &str) -> bool {
        let renamed = name != new_name && self.selection(kind) == Some(name);
        if renamed {
            self.select(kind, Some(new_name.to_owned()));
        }
        renamed
    }

    /// Select the item of `kind` named `name`, which must exist, or none.
    fn select_existing(&mut self, config: &Config, kind: Kind, name: Option<String>) -> Result<()> {
        if let Some(name) = &name
            && !config.item_exists(kind, name)
        {
            return Err(crate::config::Error::UnknownItem {
                kind,
                name: name.clone(),
            }
            .into());
        }
        self.select(kind, name);
        Ok(())
    }

    /// The connection's provider value: its override, else the selected preset's.
    fn provider_value(&self, config: &Config) -> Value {
        match self.connection.overrides.get("provider") {
            Some(value) => value.clone(),
            None => config
                .current_fields(Kind::Connection, self.selection(Kind::Connection))
                .ok()
                .and_then(|mut fields| fields.remove("provider"))
                .unwrap_or(Value::Null),
        }
    }

    /// The connection's provider: its override, else the selected preset's.
    pub fn provider(&self, config: &Config) -> Option<ProviderKey> {
        Option::<ProviderKey>::decode(&self.provider_value(config)).flatten()
    }

    /// The connection's protocol: the one it names if its provider speaks it, else the
    /// provider's first; none without a provider.
    pub fn protocol(&self, config: &Config) -> Option<Protocol> {
        let provider = config.provider(self.provider(config)?);
        let value = self.value(config, Kind::Connection, "protocol").ok()?;
        provider.protocol(Option::<Protocol>::decode(&value).flatten())
    }

    /// The value of `key` in the selected item of `kind`, or its default. A connection field
    /// that is null takes the provider's value for it.
    fn base_value(&self, config: &Config, kind: Kind, key: &str) -> Result<Value> {
        let mut fields = config.current_fields(kind, self.selection(kind))?;
        let value = fields.remove(key).ok_or_else(|| unknown_key(kind, key))?;
        if kind == Kind::Connection
            && value.is_null()
            && let Some(provider) = self.provider(config)
        {
            return Ok(config.provider(provider).field(key));
        }
        Ok(value)
    }

    /// The field `key` of `kind`: the override, else the base value, and the base value. A
    /// connection field the preset leaves null takes the provider's value.
    pub fn setting(&self, config: &Config, kind: Kind, key: &str) -> Result<Setting> {
        let base = self.base_value(config, kind, key)?;
        let value = self
            .overrides(kind)
            .and_then(|overrides| overrides.get(key))
            .cloned()
            .unwrap_or_else(|| base.clone());
        Ok(Setting { value, base })
    }

    /// The value of `key` the chat reads for `kind`: its override, else the base value.
    fn value(&self, config: &Config, kind: Kind, key: &str) -> Result<Value> {
        Ok(self.setting(config, kind, key)?.value)
    }

    /// Override `key` of `kind` with `value`, decoded and validated; a value equal to the base
    /// value removes the override instead. Returns the decoded value.
    fn set_value(
        &mut self,
        config: &Config,
        kind: Kind,
        key: &str,
        value: &Value,
    ) -> Result<Value> {
        self.overrides_mut(kind)?;
        let decoded = config.decode_field(kind, key, value, &overrides_path(kind))?;
        let base = self.base_value(config, kind, key)?;
        let overrides = self.overrides_mut(kind)?;
        if decoded == base {
            overrides.remove(key);
        } else {
            overrides.insert(key.to_owned(), decoded.clone());
        }
        Ok(decoded)
    }

    /// Remove the override of `key` of `kind`.
    fn reset_value(&mut self, config: &Config, kind: Kind, key: &str) -> Result<()> {
        self.overrides_mut(kind)?;
        config.check_field(kind, key, &overrides_path(kind))?;
        self.overrides_mut(kind)?.remove(key);
        Ok(())
    }

    fn set_values(&mut self, config: &Config, kind: Kind, values: &Overrides) -> Result<()> {
        for (key, value) in values {
            self.set_value(config, kind, key, value)?;
        }
        Ok(())
    }

    fn reset_values(&mut self, config: &Config, kind: Kind, keys: &[String]) -> Result<()> {
        for key in keys {
            self.reset_value(config, kind, key)?;
        }
        Ok(())
    }

    pub(super) fn clear_overrides(&mut self, kind: Kind) {
        if let Ok(overrides) = self.overrides_mut(kind) {
            overrides.clear();
        }
    }

    /// With a provider, override the protocol with the one the connection derives, so that it
    /// names one the provider speaks. A provider value naming no provider is an error.
    pub(super) fn refresh_connection(&mut self, config: &Config) -> Result<()> {
        let provider =
            Option::<ProviderKey>::decode(&self.provider_value(config)).ok_or_else(|| {
                Error::InvalidValue {
                    path: format!("{}.provider", overrides_path(Kind::Connection)),
                }
            })?;
        if provider.is_some()
            && let Some(protocol) = self.protocol(config)
        {
            self.set_value(config, Kind::Connection, "protocol", &protocol.encode())?;
        }
        Ok(())
    }

    fn update_connection(&mut self, config: &Config, patch: &SettingsPatch) -> Result<()> {
        let kind = Kind::Connection;
        if let Some(name) = &patch.connection_preset {
            self.connection.overrides.clear();
            self.select_existing(config, kind, name.clone())?;
        }
        if let Some(provider) = patch.connection_provider {
            self.connection.overrides.clear();
            match provider {
                None => self.connection.preset = None,
                Some(provider) => {
                    self.set_value(config, kind, "provider", &provider.encode())?;
                    self.refresh_connection(config)?;
                }
            }
        }
        if let Some(protocol) = patch.connection_protocol {
            self.set_value(config, kind, "protocol", &protocol.encode())?;
            self.refresh_connection(config)?;
        }
        if !patch.connection_resets.is_empty() {
            self.reset_values(config, kind, &patch.connection_resets)?;
            self.refresh_connection(config)?;
        }
        if !patch.connection_overrides.is_empty() {
            self.set_values(config, kind, &patch.connection_overrides)?;
            self.refresh_connection(config)?;
        }
        Ok(())
    }

    /// Check that each of `keys` is a sampler of `protocol`.
    fn check_sampler_keys<'a>(
        config: &Config,
        protocol: Protocol,
        keys: impl IntoIterator<Item = &'a String>,
    ) -> Result<()> {
        let samplers = config.sampler_keys(protocol);
        match keys.into_iter().find(|key| !samplers.contains(key)) {
            Some(key) => Err(unknown_key(Kind::samplers(protocol), key)),
            None => Ok(()),
        }
    }

    /// Override the sampler `key` of `protocol` with `value`, as [`State::set_value`] does; a
    /// value its spec field refuses is an error saying why in the field's label's terms.
    fn set_sampler_value(
        &mut self,
        config: &Config,
        protocol: Protocol,
        key: &str,
        value: &Value,
    ) -> Result<()> {
        match self.set_value(config, Kind::samplers(protocol), key, value) {
            Err(Error::Config(config::Error::InvalidValue { path })) => {
                Err(match view::sampler_field(protocol, key) {
                    Some(field) => Error::InvalidSetting {
                        path,
                        message: view::check_sampler_value(&field, value),
                    },
                    None => config::Error::InvalidValue { path }.into(),
                })
            }
            result => result.map(drop),
        }
    }

    fn update_samplers(&mut self, config: &Config, patch: &SettingsPatch) -> Result<()> {
        let changes = patch.sampler_preset.is_some()
            || patch.discard_sampler_overrides
            || !patch.sampler_resets.is_empty()
            || patch.use_sampler_defaults
            || !patch.sampler_overrides.is_empty();
        let Some(protocol) = self.protocol(config) else {
            return if changes {
                Err(Error::NoProvider)
            } else {
                Ok(())
            };
        };
        let kind = Kind::samplers(protocol);
        let changed = match &patch.sampler_preset {
            Some(name) => {
                let changed = self.selection(kind) != name.as_deref();
                self.select_existing(config, kind, name.clone())?;
                changed
            }
            None => true,
        };
        if changed && patch.discard_sampler_overrides {
            self.clear_overrides(kind);
        }
        Self::check_sampler_keys(config, protocol, &patch.sampler_resets)?;
        self.reset_values(config, kind, &patch.sampler_resets)?;
        if patch.use_sampler_defaults {
            let defaults = config.current_fields(kind, None)?;
            for key in config.sampler_keys(protocol) {
                self.set_value(config, kind, &key, &defaults[&key])?;
            }
        }
        Self::check_sampler_keys(config, protocol, patch.sampler_overrides.keys())?;
        for (key, value) in &patch.sampler_overrides {
            self.set_sampler_value(config, protocol, key, value)?;
        }
        if let Some(groups) = &patch.sampler_hidden_groups {
            if let Some(index) = groups.iter().position(String::is_empty) {
                return Err(Error::InvalidValue {
                    path: format!("{}.hidden_groups[{index}]", state_path(kind)),
                });
            }
            let selection = match protocol {
                Protocol::ChatCompletions => &mut self.samplers.chat_completions,
                Protocol::TextCompletions => &mut self.samplers.text_completions,
            };
            selection.hidden_groups = groups.clone();
        }
        Ok(())
    }

    fn update_system_prompt(&mut self, config: &Config, patch: &SettingsPatch) -> Result<()> {
        let kind = Kind::SystemPrompt;
        if let Some(name) = &patch.system_prompt_preset {
            self.select_existing(config, kind, name.clone())?;
        }
        if patch.discard_system_prompt_override {
            self.reset_value(config, kind, "content")?;
        }
        match &patch.system_prompt {
            Some(Some(content)) => {
                self.set_value(config, kind, "content", &Value::String(content.clone()))?;
            }
            Some(None) => self.reset_value(config, kind, "content")?,
            None => {}
        }
        Ok(())
    }

    /// Select the persona or character named `name`, which must exist, clearing the overrides
    /// if it is not the one selected.
    fn select_participant(&mut self, config: &Config, kind: Kind, name: &str) -> Result<()> {
        let changed = self.selection(kind) != Some(name);
        self.select_existing(config, kind, Some(name.to_owned()))?;
        if changed {
            self.clear_overrides(kind);
        }
        Ok(())
    }

    /// Remove, then set, the persona and character overrides `patch` names.
    fn update_participant_values(&mut self, config: &Config, patch: &SettingsPatch) -> Result<()> {
        self.reset_values(config, Kind::Persona, &patch.persona_resets)?;
        self.reset_values(config, Kind::Character, &patch.character_resets)?;
        self.set_values(config, Kind::Persona, &patch.persona_overrides)?;
        self.set_values(config, Kind::Character, &patch.character_overrides)
    }

    /// The URL of `endpoint` of `provider`: its scheme, address, and port, with each of the
    /// address and port the connection's value when it is in the provider's connection fields,
    /// else the provider's.
    fn connection_url(
        &self,
        config: &Config,
        provider: &Provider,
        endpoint: &ProviderEndpoint,
    ) -> Result<String> {
        let fields = provider.connection_fields();
        let value = |key: &str| {
            if fields.contains(&key) {
                self.value(config, Kind::Connection, key)
            } else {
                Ok(provider.field(key))
            }
        };
        Ok(provider.url(&value("address")?, &value("port")?, endpoint))
    }

    /// The item of `kind` in `items` selected, or the kind's shipped default.
    fn current<'a, T: Item>(&self, items: &'a [T], kind: Kind) -> Result<&'a T> {
        current(
            items,
            kind,
            self.selection(kind),
            kind.default_name().unwrap_or_default(),
        )
    }

    /// The context template selected, or the shipped default.
    pub fn context_template<'a>(&self, config: &'a Config) -> Result<&'a ContextTemplate> {
        self.current(&config.context_templates, Kind::ContextTemplate)
    }

    /// The instruct template selected, or the shipped default.
    pub fn instruct_template<'a>(&self, config: &'a Config) -> Result<&'a InstructTemplate> {
        self.current(&config.instruct_templates, Kind::InstructTemplate)
    }

    /// The persona selected, or the shipped default.
    pub fn persona<'a>(&self, config: &'a Config) -> Result<&'a Persona> {
        self.current(&config.personas, Kind::Persona)
    }

    /// The character selected, or the shipped default.
    pub fn character<'a>(&self, config: &'a Config) -> Result<&'a Character> {
        self.current(&config.characters, Kind::Character)
    }

    /// Apply `patch`, and its global banned tokens to `config`: all [`Chat::update_settings`]
    /// does but seed greetings and mark a chat modified.
    pub(crate) fn update_settings(
        &mut self,
        config: &mut Config,
        patch: &SettingsPatch,
    ) -> Result<()> {
        if let Some(tokens) = &patch.global_banned_tokens {
            config.sampler_globals.banned_tokens = tokens.clone();
        }
        self.update_connection(config, patch)?;
        self.update_samplers(config, patch)?;
        self.update_system_prompt(config, patch)?;
        if let Some(name) = &patch.context_template {
            self.select_existing(config, Kind::ContextTemplate, name.clone())?;
        }
        if let Some(name) = &patch.instruct_template {
            self.select_existing(config, Kind::InstructTemplate, name.clone())?;
        }
        if let Some(name) = &patch.persona {
            self.select_participant(config, Kind::Persona, name)?;
        }
        if let Some(name) = &patch.character {
            self.select_participant(config, Kind::Character, name)?;
        }
        self.update_participant_values(config, patch)
    }

    /// A connection preset is saved only once the connection has a provider.
    fn check_preset_savable(&self, config: &Config, kind: Kind) -> Result<()> {
        if kind == Kind::Connection && self.provider(config).is_none() {
            return Err(Error::NoProvider);
        }
        Ok(())
    }

    /// Write the overrides of `kind` into the selected item and clear them.
    pub(crate) fn save_preset(&mut self, config: &mut Config, kind: Kind) -> Result<()> {
        self.check_preset_savable(config, kind)?;
        let overrides = self.overrides_mut(kind)?.clone();
        let name = self.selection(kind).ok_or(Error::NoSelection { kind })?;
        config.update_item(kind, name, &overrides)?;
        self.clear_overrides(kind);
        Ok(())
    }

    /// Add an item of `kind` named `name`: the selected item, or the kind's default, with the
    /// overrides of `kind` written into it. Select it and clear the overrides. Returns the name,
    /// trimmed.
    pub(crate) fn save_preset_as(
        &mut self,
        config: &mut Config,
        kind: Kind,
        name: &str,
    ) -> Result<String> {
        self.check_preset_savable(config, kind)?;
        let overrides: Map<String, Value> = self.overrides_mut(kind)?.clone();
        let name = config.create_item(kind, self.selection(kind), name, &overrides)?;
        self.select(kind, Some(name.clone()));
        self.clear_overrides(kind);
        Ok(name)
    }
}

impl Chat {
    /// The field `key` of the item of `kind` the chat selects, or of the kind's default when it
    /// selects none: the value the chat reads, its override shadowing the item's, and the item's.
    /// A connection field the preset leaves null takes the provider's value.
    pub fn setting(&self, config: &Config, kind: Kind, key: &str) -> Result<Setting> {
        self.state.setting(config, kind, key)
    }

    /// Override the field `key` of `kind` with `value`, decoded and validated as the config
    /// validates it; a value equal to the item's removes the override instead. Returns the
    /// decoded value.
    pub fn set_setting(
        &mut self,
        config: &Config,
        kind: Kind,
        key: &str,
        value: &Value,
    ) -> Result<Value> {
        self.state.set_value(config, kind, key, value)
    }

    /// Remove the override of the field `key` of `kind`.
    pub fn reset_setting(&mut self, config: &Config, kind: Kind, key: &str) -> Result<()> {
        self.state.reset_value(config, kind, key)
    }

    /// The connection's provider: its override, else the selected preset's.
    pub fn provider(&self, config: &Config) -> Option<ProviderKey> {
        self.state.provider(config)
    }

    /// The connection's protocol: the one it names if its provider speaks it, else the
    /// provider's first; none without a provider.
    pub fn protocol(&self, config: &Config) -> Option<Protocol> {
        self.state.protocol(config)
    }

    /// The URL of the connection's provider endpoint with `intent`, or none when the provider
    /// has no such endpoint.
    pub fn endpoint_url(&self, config: &Config, intent: EndpointIntent) -> Result<Option<String>> {
        let provider = config.provider(self.provider(config).ok_or(Error::NoProvider)?);
        provider
            .endpoint(intent)
            .map(|endpoint| self.state.connection_url(config, provider, endpoint))
            .transpose()
    }

    /// The context template the chat selects, or the shipped default.
    pub fn context_template<'a>(&self, config: &'a Config) -> Result<&'a ContextTemplate> {
        self.state.context_template(config)
    }

    /// The instruct template the chat selects, or the shipped default.
    pub fn instruct_template<'a>(&self, config: &'a Config) -> Result<&'a InstructTemplate> {
        self.state.instruct_template(config)
    }

    /// The persona the chat selects, or the shipped default.
    pub fn persona<'a>(&self, config: &'a Config) -> Result<&'a Persona> {
        self.state.persona(config)
    }

    /// The character the chat selects, or the shipped default.
    pub fn character<'a>(&self, config: &'a Config) -> Result<&'a Character> {
        self.state.character(config)
    }

    /// The text-completions stop sequences: the `stop` sampler's strings; the instruct
    /// template's stop sequence and, when it uses its sequences as stop strings, each line of its
    /// user, assistant, turn-end assistant, and system prefixes; then, as the context template
    /// sets, the persona's name after a newline and a colon, and its chat start and example
    /// separator after a newline. Blank strings and repeats are skipped.
    pub fn text_completions_stop_sequences(&self, config: &Config) -> Result<Vec<String>> {
        let state = &self.state;
        let mut strings = Vec::new();
        let stop = state.value(config, Kind::TextCompletions, "stop")?;
        collect_stop_value(&mut strings, &stop);
        let instruct = self.instruct_template(config)?;
        match &instruct.stop_sequence {
            Some(StopSequence::Text(text)) => collect_stop(&mut strings, text),
            Some(StopSequence::List(items)) => {
                for item in items {
                    collect_stop(&mut strings, item);
                }
            }
            None => {}
        }
        if instruct.sequences_as_stop_strings {
            let prefixes = [
                &instruct.user_prefix,
                &instruct.assistant_prefix,
                &instruct.turn_end_assistant_prefix,
                &instruct.system_prefix,
            ];
            for line in prefixes.into_iter().flat_map(|prefix| prefix.split('\n')) {
                collect_stop(&mut strings, line);
            }
        }
        let context = self.context_template(config)?;
        if context.names_as_stop_strings {
            let persona = self.persona(config)?;
            collect_stop(&mut strings, &format!("\n{}:", persona.name));
        }
        if context.separators_as_stop_strings {
            for separator in [&context.chat_start, &context.example_separator] {
                if !separator.is_empty() {
                    collect_stop(&mut strings, &format!("\n{separator}"));
                }
            }
        }
        Ok(strings)
    }

    /// Whether the chat's only turn holds greetings alone: every alternate a human message with
    /// the assistant role, which only a greeting is.
    fn holds_only_greetings(&self) -> bool {
        let greeting = |message: &Message| matches!(message, Message::Human(message) if message.role == Role::Assistant);
        matches!(self.turns.as_slice(), [turn] if turn.alternates.iter().all(greeting))
    }

    /// Apply `patch` to the chat, and its global banned tokens to `config`, then mark the chat
    /// modified. A patch picking another character than the one selected takes out a greetings
    /// turn that is the chat's only turn, and a chat left without turns is seeded with the
    /// selected character's greetings. The patch is logged at `debug`, without an API key it sets.
    pub fn update_settings(&mut self, config: &mut Config, patch: &SettingsPatch) -> Result<()> {
        debug!(
            "Patching the settings of chat {}: {:?}",
            self.id,
            patch.redacted()
        );
        let character = self.state.participants.character.preset.clone();
        self.state.update_settings(config, patch)?;
        if patch.character.is_some() {
            if self.state.participants.character.preset != character && self.holds_only_greetings()
            {
                self.turns.clear();
                self.state.leaf = None;
            }
            self.insert_selected_character_greetings(config)?;
        }
        self.mark_modified();
        Ok(())
    }

    /// Seed a chat without turns on any branch with the selected character's non-blank
    /// greetings: one turn, the first and the leaf, holding each, in order, as an alternate, the
    /// first active. Each is a human message with the `assistant` role stamped with the
    /// character's name, its content with `{{user}}` replaced by the persona's name, then
    /// `{{char}}` by the character's, then formatted as the context template sets. The items' own
    /// values are read, not the chat's overrides.
    pub(crate) fn insert_selected_character_greetings(&mut self, config: &Config) -> Result<()> {
        if !self.turns.is_empty() {
            return Ok(());
        }
        let character = self.character(config)?;
        let persona = &self.persona(config)?.name;
        let template = self.context_template(config)?;
        let mut messages = character
            .greetings
            .iter()
            .filter(|greeting| !is_blank(greeting))
            .map(|greeting| {
                let text = expand_participant_names(greeting, persona, &character.name);
                let content = apply_context_formatting(template, &text, false);
                Message::Human(HumanMessage::with_participant(
                    Role::Assistant,
                    character.name.clone(),
                    content,
                ))
            });
        let Some(first) = messages.next() else {
            return Ok(());
        };
        let mut turn = Turn::new(first);
        for message in messages {
            turn.append_item(message);
        }
        turn.active_message = Some(0);
        self.register_turn(turn);
        Ok(())
    }

    /// Write the overrides of `kind` into the selected item and clear them, then mark the chat
    /// modified.
    pub fn save_preset(&mut self, config: &mut Config, kind: Kind) -> Result<()> {
        self.state.save_preset(config, kind)?;
        self.mark_modified();
        Ok(())
    }

    /// Add an item of `kind` named `name`: the selected item, or the kind's default, with the
    /// overrides of `kind` written into it. Select it, clear the overrides, and mark the chat
    /// modified. Returns the name, trimmed.
    pub fn save_preset_as(
        &mut self,
        config: &mut Config,
        kind: Kind,
        name: &str,
    ) -> Result<String> {
        let name = self.state.save_preset_as(config, kind, name)?;
        self.mark_modified();
        Ok(name)
    }
}
