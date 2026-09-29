//! Chat settings and participants.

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
use crate::text::is_blank;
use crate::view;

#[derive(Debug, Clone, PartialEq)]
pub struct Setting {
    /// What the chat reads: its override, else the item's value.
    pub value: Value,
    pub base: Value,
}

/// Parts left at their default change nothing; parts apply in field order, samplers last.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SettingsPatch {
    /// Replace the banned tokens applied under every text-completions sampler preset.
    pub global_banned_tokens: Option<Vec<String>>,
    /// Select a connection preset, or none; either clears the connection overrides.
    pub connection_preset: Option<Option<String>>,
    /// Clear the connection overrides and override the provider; none also deselects the preset.
    pub connection_provider: Option<Option<ProviderKey>>,
    /// Override the protocol; a provider that does not speak it gets its first protocol.
    pub connection_protocol: Option<Protocol>,
    pub connection_resets: Vec<String>,
    pub connection_overrides: Overrides,
    /// Select a sampler preset, or none, keeping the sampler overrides.
    pub sampler_preset: Option<Option<String>>,
    /// Clear the sampler overrides, when the sampler preset is left alone or changes.
    pub discard_sampler_overrides: bool,
    pub sampler_resets: Vec<String>,
    /// Override every sampler with its schema default wherever the preset differs from it.
    pub use_sampler_defaults: bool,
    pub sampler_overrides: Overrides,
    /// Replace the names of the sampler groups hidden for this chat; ignored without a protocol.
    pub sampler_hidden_groups: Option<Vec<String>>,
    /// Select a system prompt, or none for the shipped default, keeping its override.
    pub system_prompt_preset: Option<Option<String>>,
    pub discard_system_prompt_override: bool,
    /// Override the system prompt's content, or with none remove its override.
    pub system_prompt: Option<Option<String>>,
    /// Select a context template, or none for the shipped default.
    pub context_template: Option<Option<String>>,
    /// Select an instruct template, or none for the shipped default.
    pub instruct_template: Option<Option<String>>,
    /// Select a persona, clearing its overrides if it differs from the selected one.
    pub persona: Option<String>,
    /// Select a character, clearing its overrides if it changes; seeds a turnless chat's greetings.
    pub character: Option<String>,
    pub persona_resets: Vec<String>,
    pub character_resets: Vec<String>,
    pub persona_overrides: Overrides,
    pub character_overrides: Overrides,
}

/// Every part not given stays at its default, which changes nothing.
#[macro_export]
macro_rules! settings_patch {
    ($($part:ident: $value:expr),+ $(,)?) => {
        $crate::chat::SettingsPatch {
            $($part: $value,)+
            ..$crate::chat::SettingsPatch::default()
        }
    };
}

/// The connection field naming the account a request authenticates with.
const ACCOUNT: &str = "account";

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
        .ok_or_else(|| crate::config::Error::unknown_item(kind, default).into())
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

    /// None selects a persona's or character's shipped default, as one is always selected.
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

    /// Refuse, pathed under `root`, a dangling selection or refused override; keeps them decoded.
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

    /// Point the selection of `kind` naming `name` at `new_name`; returns whether it changed.
    pub(crate) fn rename_selection(&mut self, kind: Kind, name: &str, new_name: &str) -> bool {
        let renamed = name != new_name && self.selection(kind) == Some(name);
        if renamed {
            self.select(kind, Some(new_name.to_owned()));
        }
        renamed
    }

    /// Whether the connection's `account` override names `name` at `provider`.
    fn overrides_account(&self, config: &Config, provider: ProviderKey, name: &str) -> bool {
        self.provider(config) == Some(provider)
            && self
                .connection
                .overrides
                .get(ACCOUNT)
                .and_then(Value::as_str)
                == Some(name)
    }

    /// The `account` override naming `name` at `provider` names `new_name`, or goes when that is
    /// what the preset names; returns whether it changed.
    pub(crate) fn rename_account_override(
        &mut self,
        config: &Config,
        provider: ProviderKey,
        name: &str,
        new_name: &str,
    ) -> bool {
        if name == new_name || !self.overrides_account(config, provider, name) {
            return false;
        }
        self.override_account(config, Value::from(new_name));
        true
    }

    /// The `account` override naming `name` at `provider` names none; returns whether it changed.
    pub(crate) fn clear_account_override(
        &mut self,
        config: &Config,
        provider: ProviderKey,
        name: &str,
    ) -> bool {
        if !self.overrides_account(config, provider, name) {
            return false;
        }
        self.override_account(config, Value::Null);
        true
    }

    /// The connection names `account`, or none: overridden, unless the preset names the same.
    pub(crate) fn set_account(&mut self, config: &Config, account: Option<&str>) {
        self.override_account(config, account.map_or(Value::Null, Value::from));
    }

    fn override_account(&mut self, config: &Config, account: Value) {
        let base = self.base_value(config, Kind::Connection, ACCOUNT);
        if base.is_ok_and(|base| base == account) {
            self.connection.overrides.remove(ACCOUNT);
        } else {
            self.connection
                .overrides
                .insert(ACCOUNT.to_owned(), account);
        }
    }

    /// Select the item of `kind` named `name`, which must exist, or none.
    fn select_existing(&mut self, config: &Config, kind: Kind, name: Option<String>) -> Result<()> {
        config.check_item(kind, name.as_deref())?;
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

    /// The protocol it names if the provider speaks it, else the provider's first.
    pub fn protocol(&self, config: &Config) -> Option<Protocol> {
        let provider = config.provider(self.provider(config)?);
        let value = self.value(config, Kind::Connection, "protocol").ok()?;
        provider.protocol(Option::<Protocol>::decode(&value).flatten())
    }

    /// The selected item's `key`, or its default; a null connection field takes the provider's.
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

    /// The override else base, and the base; a connection field left null takes the provider's.
    pub fn setting(&self, config: &Config, kind: Kind, key: &str) -> Result<Setting> {
        let base = self.base_value(config, kind, key)?;
        let value = self
            .overrides(kind)
            .and_then(|overrides| overrides.get(key))
            .cloned()
            .unwrap_or_else(|| base.clone());
        Ok(Setting { value, base })
    }

    fn value(&self, config: &Config, kind: Kind, key: &str) -> Result<Value> {
        Ok(self.setting(config, kind, key)?.value)
    }

    /// A value equal to the base value removes the override instead; returns the decoded value.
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

    /// Override the protocol with one the provider speaks; a provider naming no provider errs.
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

    /// Accounts are a provider's: an `account` override the patch leaves behind on another
    /// provider is dropped.
    fn update_connection(&mut self, config: &Config, patch: &SettingsPatch) -> Result<()> {
        let provider = self.provider(config);
        self.patch_connection(config, patch)?;
        if self.provider(config) != provider && !patch.connection_overrides.contains_key(ACCOUNT) {
            self.connection.overrides.remove(ACCOUNT);
        }
        Ok(())
    }

    fn patch_connection(&mut self, config: &Config, patch: &SettingsPatch) -> Result<()> {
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

    /// As [`State::set_value`]; a refused value errors in the field's label's terms.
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

    /// Select an existing persona or character, clearing the overrides if it changes.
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

    /// Address and port come from the connection when among the provider's connection fields.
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

    /// All [`Chat::update_settings`] does but seed greetings and mark a chat modified.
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

    /// Add the selected item (or default) plus the overrides as `name`, select it, clear overrides.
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
    /// Of the selected item or the kind's default; a null connection field takes the provider's.
    pub fn setting(&self, config: &Config, kind: Kind, key: &str) -> Result<Setting> {
        self.state.setting(config, kind, key)
    }

    /// Validated as the config does; a value equal to the item's removes the override instead.
    pub fn set_setting(
        &mut self,
        config: &Config,
        kind: Kind,
        key: &str,
        value: &Value,
    ) -> Result<Value> {
        self.state.set_value(config, kind, key, value)
    }

    pub fn reset_setting(&mut self, config: &Config, kind: Kind, key: &str) -> Result<()> {
        self.state.reset_value(config, kind, key)
    }

    /// The connection's provider: its override, else the selected preset's.
    pub fn provider(&self, config: &Config) -> Option<ProviderKey> {
        self.state.provider(config)
    }

    /// The protocol it names if the provider speaks it, else the provider's first.
    pub fn protocol(&self, config: &Config) -> Option<Protocol> {
        self.state.protocol(config)
    }

    /// None when the provider has no endpoint with `intent`.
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

    /// The `stop` strings, instruct stops and prefix lines, then context-template ones; deduped.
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

    /// Every alternate a human message with the assistant role, which only a greeting is.
    fn holds_only_greetings(&self) -> bool {
        let greeting = |message: &Message| matches!(message, Message::Human(message) if message.role == Role::Assistant);
        matches!(self.turns.as_slice(), [turn] if turn.alternates.iter().all(greeting))
    }

    /// Changing character drops a lone greetings turn and reseeds.
    pub fn update_settings(&mut self, config: &mut Config, patch: &SettingsPatch) -> Result<()> {
        debug!("Patching the settings of chat {}: {patch:?}", self.id);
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

    /// One turn of the character's greetings as alternates; reads items' values, not overrides.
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

    /// Write the overrides into the selected item, clear them, and mark the chat modified.
    pub fn save_preset(&mut self, config: &mut Config, kind: Kind) -> Result<()> {
        self.state.save_preset(config, kind)?;
        self.mark_modified();
        Ok(())
    }

    /// Add the selected item plus the overrides as `name`, select it, and mark the chat modified.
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
