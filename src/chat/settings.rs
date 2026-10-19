use std::sync::Arc;

use log::debug;
use serde_json::{Map, Value};
use uuid::Uuid;

use super::{Chat, Error, HumanMessage, Message, Overrides, Result, Role, SWIPE_LIMIT, State, Turn};
use crate::config::node::{self, DISPLAY_NAME, Item};
use crate::config::value as v;
use crate::config::{
    self, Character, Config, ContextTemplate, EndpointIntent, InstructTemplate, Kind, LoreSettings, Persona, Protocol,
    Provider, ProviderEndpoint, ProviderKey, Refusal, RegexTarget, StopSequence,
};
use crate::prompt::{Macros, apply_context_formatting};
use crate::rules::Rules;
use crate::text::is_blank;

#[derive(Debug, Clone, PartialEq)]
pub struct Setting {
    pub value: Value,
    pub base: Value,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SettingsPatch {
    pub global_banned_tokens: Option<Vec<String>>,
    pub connection_preset: Option<Option<String>>,
    pub connection_provider: Option<Option<ProviderKey>>,
    pub connection_protocol: Option<Protocol>,
    pub connection_resets: Vec<String>,
    pub connection_overrides: Overrides,
    pub sampler_preset: Option<Option<String>>,
    pub discard_sampler_overrides: bool,
    pub sampler_resets: Vec<String>,
    pub use_sampler_defaults: bool,
    pub sampler_overrides: Overrides,
    pub system_prompt_preset: Option<Option<String>>,
    pub discard_system_prompt_override: bool,
    pub system_prompt: Option<Option<String>>,
    pub context_template: Option<Option<String>>,
    pub instruct_template: Option<Option<String>>,
    pub persona: Option<String>,
    pub character: Option<String>,
    pub persona_resets: Vec<String>,
    pub character_resets: Vec<String>,
    pub persona_overrides: Overrides,
    pub character_overrides: Overrides,
    pub lore_books: Option<Vec<String>>,
    pub lore_settings: Overrides,
}

#[macro_export]
macro_rules! settings_patch {
    ($($part:ident: $value:expr),+ $(,)?) => {
        $crate::chat::SettingsPatch {
            $($part: $value,)+
            ..$crate::chat::SettingsPatch::default()
        }
    };
}

const ACCOUNT: &str = "account";

const BASE_URL: &str = "base_url";

const LORE_PATH: &str = "state.lore";

const EXCLUSIVE: [(&str, &str); 2] =
    [("lore_min_activations", "lore_max_recursion_steps"), ("lore_max_recursion_steps", "lore_min_activations")];

pub(super) const SLOTS: [(Kind, &str); 8] = [
    (Kind::Connection, "connection"),
    (Kind::ChatCompletions, "samplers.chat_completions"),
    (Kind::TextCompletions, "samplers.text_completions"),
    (Kind::SystemPrompt, "prompt.system_prompt"),
    (Kind::ContextTemplate, "prompt.context_template"),
    (Kind::InstructTemplate, "prompt.instruct_template"),
    (Kind::Persona, "participants.persona"),
    (Kind::Character, "participants.character"),
];

fn selection_path(kind: Kind) -> &'static str {
    SLOTS.iter().find_map(|&(slot, path)| (slot == kind).then_some(path)).unwrap_or_else(|| kind.file_kind())
}

enum Preset<O, R> {
    Optional(O),
    Required(R),
}

impl<'a> Preset<&'a Option<String>, &'a String> {
    fn name(self) -> Option<&'a str> {
        match self {
            Preset::Optional(name) => name.as_deref(),
            Preset::Required(name) => Some(name),
        }
    }
}

impl Preset<&mut Option<String>, &mut String> {
    fn set(self, kind: Kind, name: Option<String>) {
        match self {
            Preset::Optional(preset) => *preset = name,
            Preset::Required(preset) => {
                *preset = name.unwrap_or_else(|| kind.default_name().unwrap_or_default().to_owned());
            }
        }
    }
}

struct Slot<O, R, V> {
    preset: Preset<O, R>,
    overrides: Option<V>,
}

macro_rules! slot {
    ($state:expr, $kind:expr, [$($mut:tt)?]) => {
        match $kind {
            Kind::Connection => slot!(@ [$($mut)?] Optional $state.connection, overrides),
            Kind::ChatCompletions => slot!(@ [$($mut)?] Optional $state.samplers.chat_completions, overrides),
            Kind::TextCompletions => slot!(@ [$($mut)?] Optional $state.samplers.text_completions, overrides),
            Kind::SystemPrompt => slot!(@ [$($mut)?] Optional $state.prompt.system_prompt, overrides),
            Kind::ContextTemplate => slot!(@ [$($mut)?] Optional $state.prompt.context_template),
            Kind::InstructTemplate => slot!(@ [$($mut)?] Optional $state.prompt.instruct_template),
            Kind::Persona => slot!(@ [$($mut)?] Required $state.participants.persona, overrides),
            Kind::Character => slot!(@ [$($mut)?] Required $state.participants.character, overrides),
            Kind::LoreBook | Kind::RegexScript => None,
        }
    };
    (@ [$($mut:tt)?] $preset:ident $selection:expr, overrides) => {
        Some(Slot {
            preset: Preset::$preset(&$($mut)? $selection.preset),
            overrides: Some(&$($mut)? $selection.overrides),
        })
    };
    (@ [$($mut:tt)?] $preset:ident $selection:expr) => {
        Some(Slot { preset: Preset::$preset(&$($mut)? $selection.preset), overrides: None })
    };
}

fn state_path(kind: Kind) -> String {
    format!("state.{}", selection_path(kind))
}

fn overrides_path(kind: Kind) -> String {
    format!("{}.overrides", state_path(kind))
}

fn unknown_key(kind: Kind, key: &str) -> Error {
    Error::UnknownKey { path: format!("{}.{key}", overrides_path(kind)) }
}

fn current<'a, T: Item>(items: &'a [T], kind: Kind, selection: Option<&str>, default: &str) -> Result<&'a T> {
    let find = |name: &str| items.iter().find(|item| item.name() == name);
    selection
        .and_then(find)
        .or_else(|| find(default))
        .ok_or_else(|| crate::config::Error::unknown_item(kind, default).into())
}

fn collect_stop(strings: &mut Vec<String>, value: &str) {
    if !is_blank(value) && !strings.iter().any(|known| known == value) {
        strings.push(value.to_owned());
    }
}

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
    fn slot(&self, kind: Kind) -> Option<Slot<&Option<String>, &String, &Overrides>> {
        slot!(self, kind, [])
    }

    fn slot_mut(&mut self, kind: Kind) -> Option<Slot<&mut Option<String>, &mut String, &mut Overrides>> {
        slot!(self, kind, [mut])
    }

    pub fn selection(&self, kind: Kind) -> Option<&str> {
        self.slot(kind).and_then(|slot| slot.preset.name())
    }

    pub(super) fn select(&mut self, kind: Kind, name: Option<String>) {
        if let Some(slot) = self.slot_mut(kind) {
            slot.preset.set(kind, name);
        }
    }

    pub fn overrides(&self, kind: Kind) -> Option<&Overrides> {
        self.slot(kind).and_then(|slot| slot.overrides)
    }

    fn overrides_mut(&mut self, kind: Kind) -> Result<&mut Overrides> {
        self.slot_mut(kind).and_then(|slot| slot.overrides).ok_or(Error::NoOverrides { kind })
    }

    pub(crate) fn validate(&mut self, config: &Config, root: &str) -> config::Result<()> {
        if let Some(index) = self.lore.books.iter().position(|name| config.lore_book(name).is_none()) {
            let path = format!("{root}.lore.books[{index}]");
            return Err(config::Error::InvalidValue { path, reason: Refusal::WrongType, field: None });
        }
        for (kind, path) in SLOTS {
            let path = format!("{root}.{path}");
            if let Some(name) = self.selection(kind)
                && !config.item_exists(kind, name)
            {
                let path = format!("{path}.preset");
                return Err(config::Error::InvalidValue { path, reason: Refusal::WrongType, field: None });
            }
            let Ok(overrides) = self.overrides_mut(kind) else {
                continue;
            };
            let path = format!("{path}.overrides");
            for (key, value) in overrides.iter_mut() {
                *value = match config.decode_field(kind, key, value, &path) {
                    Err(config::Error::NotOverridable { key }) => {
                        return Err(config::Error::UnknownKey { path: format!("{path}.{key}") });
                    }
                    result => result?,
                };
            }
        }
        Ok(())
    }

    pub(crate) fn rename_selection(&mut self, kind: Kind, name: &str, new_name: &str) -> bool {
        if kind == Kind::LoreBook {
            let renamed = name != new_name && self.lore.books.iter().any(|book| book == name);
            config::repoint(&mut self.lore.books, name, Some(new_name));
            return renamed;
        }
        let renamed = name != new_name && self.selection(kind) == Some(name);
        if renamed {
            self.select(kind, Some(new_name.to_owned()));
        }
        renamed
    }

    fn overrides_account(&self, config: &Config, provider: ProviderKey, name: &str) -> bool {
        self.provider(config) == Some(provider)
            && self.connection.overrides.get(ACCOUNT).and_then(Value::as_str) == Some(name)
    }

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

    pub(crate) fn clear_account_override(&mut self, config: &Config, provider: ProviderKey, name: &str) -> bool {
        if !self.overrides_account(config, provider, name) {
            return false;
        }
        self.override_account(config, Value::Null);
        true
    }

    fn override_account(&mut self, config: &Config, account: Value) {
        let base = self.base_value(config, Kind::Connection, ACCOUNT);
        if base.is_ok_and(|base| base == account) {
            self.connection.overrides.shift_remove(ACCOUNT);
        } else {
            self.connection.overrides.insert(ACCOUNT.to_owned(), account);
        }
    }

    fn select_existing(&mut self, config: &Config, kind: Kind, name: Option<String>) -> Result<()> {
        config.check_item(kind, name.as_deref())?;
        self.select(kind, name);
        Ok(())
    }

    fn preset_provider_value(&self, config: &Config) -> Value {
        let value = config.current_value(Kind::Connection, self.selection(Kind::Connection), "provider");
        value.ok().flatten().unwrap_or(Value::Null)
    }

    fn provider_value(&self, config: &Config) -> Value {
        match self.connection.overrides.get("provider") {
            Some(value) => value.clone(),
            None => self.preset_provider_value(config),
        }
    }

    pub fn provider(&self, config: &Config) -> Option<ProviderKey> {
        v::decode::<Option<ProviderKey>>(&self.provider_value(config)).flatten()
    }

    pub fn protocol(&self, config: &Config) -> Option<Protocol> {
        let provider = config.provider(self.provider(config)?);
        let value = self.value(config, Kind::Connection, "protocol").ok()?;
        provider.protocol(v::decode::<Option<Protocol>>(&value).flatten())
    }

    fn base_value(&self, config: &Config, kind: Kind, key: &str) -> Result<Value> {
        let value = config.current_value(kind, self.selection(kind), key)?.ok_or_else(|| unknown_key(kind, key))?;
        if kind == Kind::Connection
            && value.is_null()
            && let Some(provider) = self.provider(config)
        {
            return Ok(config.provider(provider).field(key));
        }
        Ok(value)
    }

    pub fn setting(&self, config: &Config, kind: Kind, key: &str) -> Result<Setting> {
        let base = self.base_value(config, kind, key)?;
        let value =
            self.overrides(kind).and_then(|overrides| overrides.get(key)).cloned().unwrap_or_else(|| base.clone());
        Ok(Setting { value, base })
    }

    fn value(&self, config: &Config, kind: Kind, key: &str) -> Result<Value> {
        Ok(self.setting(config, kind, key)?.value)
    }

    fn set_value(&mut self, config: &Config, kind: Kind, key: &str, value: &Value) -> Result<Value> {
        self.overrides_mut(kind)?;
        let decoded = config
            .decode_field(kind, key, value, &overrides_path(kind))
            .map_err(|error| error.at_field(config::Field::Item(kind, key.to_owned())))?;
        let base = self.base_value(config, kind, key)?;
        let overrides = self.overrides_mut(kind)?;
        if decoded == base {
            overrides.shift_remove(key);
        } else {
            overrides.insert(key.to_owned(), decoded.clone());
        }
        Ok(decoded)
    }

    fn reset_value(&mut self, config: &Config, kind: Kind, key: &str) -> Result<()> {
        self.overrides_mut(kind)?;
        config.check_field(kind, key, &overrides_path(kind))?;
        self.overrides_mut(kind)?.shift_remove(key);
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

    pub(super) fn refresh_connection(&mut self, config: &Config) -> Result<()> {
        let provider =
            v::decode::<Option<ProviderKey>>(&self.provider_value(config)).ok_or_else(|| Error::InvalidValue {
                path: format!("{}.provider", overrides_path(Kind::Connection)),
                reason: Refusal::WrongType,
            })?;
        if provider.is_some()
            && let Some(protocol) = self.protocol(config)
        {
            self.set_value(config, Kind::Connection, "protocol", &v::encode(&protocol))?;
        }
        Ok(())
    }

    fn update_connection(&mut self, config: &Config, patch: &SettingsPatch) -> Result<()> {
        let provider = self.provider(config);
        self.patch_connection(config, patch)?;
        if self.provider(config) != provider && !patch.connection_overrides.contains_key(ACCOUNT) {
            if self.provider(config) != self.preset_provider(config) {
                self.override_account(config, Value::Null);
            } else {
                self.connection.overrides.shift_remove(ACCOUNT);
            }
        }
        Ok(())
    }

    fn preset_provider(&self, config: &Config) -> Option<ProviderKey> {
        v::decode::<Option<ProviderKey>>(&self.preset_provider_value(config)).flatten()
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
                    self.set_value(config, kind, "provider", &v::encode(&provider))?;
                    self.refresh_connection(config)?;
                }
            }
        }
        if let Some(protocol) = patch.connection_protocol {
            self.set_value(config, kind, "protocol", &v::encode(&protocol))?;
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

    fn update_samplers(&mut self, config: &Config, patch: &SettingsPatch) -> Result<()> {
        let changes = patch.sampler_preset.is_some()
            || patch.discard_sampler_overrides
            || !patch.sampler_resets.is_empty()
            || patch.use_sampler_defaults
            || !patch.sampler_overrides.is_empty();
        let Some(protocol) = self.protocol(config) else {
            return if changes { Err(Error::NoProvider) } else { Ok(()) };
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
            self.set_value(config, kind, key, value)?;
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

    fn select_participant(&mut self, config: &Config, kind: Kind, name: &str) -> Result<()> {
        let changed = self.selection(kind) != Some(name);
        self.select_existing(config, kind, Some(name.to_owned()))?;
        if changed {
            self.clear_overrides(kind);
        }
        Ok(())
    }

    fn update_participant_values(&mut self, config: &Config, patch: &SettingsPatch) -> Result<()> {
        self.reset_values(config, Kind::Persona, &patch.persona_resets)?;
        self.reset_values(config, Kind::Character, &patch.character_resets)?;
        self.set_values(config, Kind::Persona, &patch.persona_overrides)?;
        self.set_values(config, Kind::Character, &patch.character_overrides)
    }

    fn connection_url(&self, config: &Config, provider: &Provider, endpoint: &ProviderEndpoint) -> Result<String> {
        let fields = provider.connection_fields();
        let value = |key: &str| {
            if fields.contains(&key) { self.value(config, Kind::Connection, key) } else { Ok(provider.field(key)) }
        };
        if fields.contains(&BASE_URL) {
            let base = self.value(config, Kind::Connection, BASE_URL)?;
            return Ok(endpoint.under(base.as_str().ok_or(Error::BaseUrlRequired)?));
        }
        Ok(provider.url(&value("address")?, &value("port")?, endpoint))
    }

    fn current<'a, T: Item>(&self, items: &'a [T], kind: Kind) -> Result<&'a T> {
        current(items, kind, self.selection(kind), kind.default_name().unwrap_or_default())
    }

    pub fn context_template<'a>(&self, config: &'a Config) -> Result<&'a ContextTemplate> {
        self.current(&config.context_templates, Kind::ContextTemplate)
    }

    pub fn instruct_template<'a>(&self, config: &'a Config) -> Result<&'a InstructTemplate> {
        self.current(&config.instruct_templates, Kind::InstructTemplate)
    }

    pub fn persona<'a>(&self, config: &'a Config) -> Result<&'a Persona> {
        self.current(&config.personas, Kind::Persona)
    }

    pub fn character<'a>(&self, config: &'a Config) -> Result<&'a Character> {
        self.current(&config.characters, Kind::Character)
    }

    pub(crate) fn preferred_card_text(&self, config: &Config, key: &str) -> Result<Option<String>> {
        let prefers = self.value(config, Kind::Character, &format!("prefer_{key}"))?;
        Ok(match (prefers, self.value(config, Kind::Character, key)?) {
            (Value::Bool(true), Value::String(text)) if !is_blank(&text) => Some(text),
            _ => None,
        })
    }

    pub fn speaker(&self, config: &Config, kind: Kind) -> String {
        let name = self.selection(kind).unwrap_or_default();
        let display = (config.item_exists(kind, name)).then(|| self.value(config, kind, DISPLAY_NAME).ok()).flatten();
        display.as_ref().and_then(Value::as_str).unwrap_or(name).to_owned()
    }

    pub(crate) fn update_settings(&mut self, config: &mut Config, patch: &SettingsPatch) -> Result<()> {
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
        self.update_participant_values(config, patch)?;
        if let Some(books) = &patch.lore_books {
            for name in books {
                config.check_item(Kind::LoreBook, Some(name))?;
            }
            self.lore.books.clone_from(books);
        }
        self.update_lore(&patch.lore_settings)
    }

    fn update_lore(&mut self, values: &Overrides) -> Result<()> {
        let mut lore = node::fields(&self.lore);
        for (key, value) in values {
            let shown = LoreSettings::FIELDS.iter().any(|field| field.key == key && field.shown());
            let decoded = (shown.then(|| node::decode_field::<LoreSettings>(key, value, LORE_PATH)).flatten())
                .ok_or_else(|| Error::UnknownKey { path: format!("{LORE_PATH}.{key}") })?
                .map_err(|error| error.at_field(config::Field::Lore(key.clone())))?;
            if let Some((_, other)) = EXCLUSIVE.iter().find(|(set, _)| set == key)
                && decoded.as_i64().is_some_and(|count| count > 0)
            {
                lore.insert((*other).to_owned(), Value::from(0));
            }
            lore.insert(key.clone(), decoded);
        }
        self.lore = node::load_fields(&lore, None, LORE_PATH)?;
        Ok(())
    }

    fn check_preset_savable(&self, config: &Config, kind: Kind) -> Result<()> {
        if kind == Kind::Connection && self.provider(config).is_none() {
            return Err(Error::NoProvider);
        }
        Ok(())
    }

    pub(crate) fn save_preset(&mut self, config: &mut Config, kind: Kind) -> Result<()> {
        self.check_preset_savable(config, kind)?;
        let overrides = self.overrides_mut(kind)?.clone();
        let name = self.selection(kind).ok_or(Error::NoSelection { kind })?;
        config.update_item(kind, name, &overrides)?;
        self.clear_overrides(kind);
        Ok(())
    }

    pub(crate) fn save_preset_as(&mut self, config: &mut Config, kind: Kind, name: &str) -> Result<String> {
        self.check_preset_savable(config, kind)?;
        let overrides: Map<String, Value> = self.overrides(kind).cloned().unwrap_or_default();
        let name = config.create_item(kind, self.selection(kind), name, &overrides)?;
        self.select(kind, Some(name.clone()));
        self.clear_overrides(kind);
        Ok(name)
    }
}

impl Chat {
    pub fn setting(&self, config: &Config, kind: Kind, key: &str) -> Result<Setting> {
        self.state.setting(config, kind, key)
    }

    pub fn set_setting(&mut self, config: &Config, kind: Kind, key: &str, value: &Value) -> Result<Value> {
        let before = self.state.clone();
        let set = self.state.set_value(config, kind, key, value)?;
        if self.state != before {
            self.unsaved.change_state();
        }
        Ok(set)
    }

    pub fn provider(&self, config: &Config) -> Option<ProviderKey> {
        self.state.provider(config)
    }

    pub fn protocol(&self, config: &Config) -> Option<Protocol> {
        self.state.protocol(config)
    }

    pub fn endpoint_url(&self, config: &Config, intent: EndpointIntent) -> Result<Option<String>> {
        let provider = config.provider(self.provider(config).ok_or(Error::NoProvider)?);
        provider.endpoint(intent).map(|endpoint| self.state.connection_url(config, provider, endpoint)).transpose()
    }

    pub fn context_template<'a>(&self, config: &'a Config) -> Result<&'a ContextTemplate> {
        self.state.context_template(config)
    }

    pub fn instruct_template<'a>(&self, config: &'a Config) -> Result<&'a InstructTemplate> {
        self.state.instruct_template(config)
    }

    pub fn persona<'a>(&self, config: &'a Config) -> Result<&'a Persona> {
        self.state.persona(config)
    }

    pub fn character<'a>(&self, config: &'a Config) -> Result<&'a Character> {
        self.state.character(config)
    }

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
            collect_stop(&mut strings, &format!("\n{}:", state.speaker(config, Kind::Persona)));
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

    fn greeting_path(&self) -> Option<Uuid> {
        let greeting =
            |message: &Message| matches!(message, Message::Human(message) if message.role == Role::Assistant);
        match self.path().as_slice() {
            [turn] if self.path_read() && turn.alternates.iter().all(greeting) => self.state.leaf,
            _ => None,
        }
    }

    fn refresh_greeting(&mut self, config: &Config) -> Result<()> {
        let Some(greeting) = self.greeting_path().filter(|_| !self.streaming) else {
            return Ok(());
        };
        let turn = Arc::clone(self.path()[0]);
        if turn.alternates.iter().any(|message| message.time_modified().is_some()) {
            return Ok(());
        }
        let Some(mut seeded) = self.greetings_turn(config)? else {
            return Ok(());
        };
        let count = seeded.item_count();
        seeded.active_message = turn.active_message.filter(|&at| usize::from(at) < count).or(Some(0));
        seeded.label.clone_from(&turn.label);
        seeded.enabled = turn.enabled;
        self.drop_leaf();
        self.drop_greeting(greeting)?;
        self.register_turn(seeded);
        Ok(())
    }

    pub fn update_settings(&mut self, config: &mut Config, patch: &SettingsPatch) -> Result<()> {
        debug!("Patching the settings of chat {}: {patch:?}", self.id);
        let character = self.state.participants.character.preset.clone();
        let persona = self.state.participants.persona.preset.clone();
        self.state.update_settings(config, patch)?;
        if self.state.participants.character.preset != character {
            if let Some(greeting) = self.greeting_path() {
                self.drop_leaf();
                self.drop_greeting(greeting)?;
            }
        } else if self.state.participants.persona.preset != persona {
            self.refresh_greeting(config)?;
        }
        if patch.character.is_some() && self.path_read() && self.path().is_empty() {
            self.insert_selected_character_greetings(config)?;
        }
        self.mark_modified();
        Ok(())
    }

    pub fn restart(&mut self, config: &Config) -> Result<()> {
        let seeded = self.greetings_turn(config)?;
        self.switch_leaf(None)?;
        if let Some(turn) = seeded {
            self.register_turn(turn);
        }
        Ok(())
    }

    pub(crate) fn insert_selected_character_greetings(&mut self, config: &Config) -> Result<()> {
        if let Some(turn) = self.greetings_turn(config)? {
            self.register_turn(turn);
        }
        Ok(())
    }

    fn greetings_turn(&self, config: &Config) -> Result<Option<Turn>> {
        let character = self.character(config)?;
        let persona = self.state.speaker(config, Kind::Persona);
        let speaker = self.state.speaker(config, Kind::Character);
        let template = self.context_template(config)?;
        let macros = Macros::new(&persona, &speaker, &self.id, std::iter::empty());
        let rules = Rules::new(config, character);
        let seeded = character.greetings.iter().filter(|greeting| greeting.enabled && !is_blank(&greeting.text));
        if seeded.clone().count() > SWIPE_LIMIT {
            return Err(Error::SwipesFull);
        }
        let mut messages = seeded.map(|greeting| {
            let text = rules.stored(&greeting.text, Some(RegexTarget::Replies), false, &macros);
            let content = apply_context_formatting(template, &macros.expand(&text), false);
            Message::Human(HumanMessage::with_participant(Role::Assistant, speaker.clone(), content))
        });
        let Some(first) = messages.next() else {
            return Ok(None);
        };
        let mut turn = Turn::new(first);
        for message in messages {
            turn.append_item(message);
        }
        turn.active_message = Some(0);
        Ok(Some(turn))
    }

    pub fn save_preset(&mut self, config: &mut Config, kind: Kind) -> Result<()> {
        self.state.save_preset(config, kind)?;
        self.mark_modified();
        Ok(())
    }

    pub fn save_preset_as(&mut self, config: &mut Config, kind: Kind, name: &str) -> Result<String> {
        let name = self.state.save_preset_as(config, kind, name)?;
        self.mark_modified();
        Ok(name)
    }
}
