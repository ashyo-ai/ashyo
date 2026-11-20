use std::sync::Arc;

use log::debug;
use serde_json::{Map, Value};
use uuid::Uuid;

use super::{Chat, Error, Message, Overrides, Result, Role, Selection, State, TreeViewKind, Turn};
use crate::config::node::{self, DISPLAY_NAME, Item};
use crate::config::value as v;
use crate::config::{
    self, Character, Config, ConnectionPreset, ContextTemplate, EndpointIntent, InstructTemplate, Kind, LoreSettings,
    Persona, Protocol, Provider, ProviderEndpoint, ProviderKey, Refusal, StopSequence, sampler_keys,
};
use crate::prompt::{Macros, apply_context_formatting};
use crate::text::is_blank;

#[derive(Debug, Clone, PartialEq)]
pub struct Setting {
    pub value: Value,
    pub base: Value,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Patch<T> {
    #[default]
    Keep,
    Clear,
    Set(T),
}

impl<T> From<Option<T>> for Patch<T> {
    fn from(value: Option<T>) -> Patch<T> {
        value.map_or(Patch::Clear, Patch::Set)
    }
}

impl<T> Patch<T> {
    pub fn changes(&self) -> bool {
        !matches!(self, Patch::Keep)
    }

    pub fn value(&self) -> Option<&T> {
        if let Patch::Set(value) = self { Some(value) } else { None }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SettingsPatch {
    pub global_banned_tokens: Option<Vec<String>>,
    pub connection_preset: Patch<String>,
    pub connection_provider: Patch<ProviderKey>,
    pub connection_protocol: Option<Protocol>,
    pub connection_resets: Vec<String>,
    pub connection_overrides: Overrides,
    pub sampler_preset: Patch<String>,
    pub discard_sampler_overrides: bool,
    pub sampler_resets: Vec<String>,
    pub use_sampler_defaults: bool,
    pub sampler_overrides: Overrides,
    pub system_prompt_preset: Patch<String>,
    pub discard_system_prompt_override: bool,
    pub system_prompt: Patch<String>,
    pub context_template: Patch<String>,
    pub instruct_template: Patch<String>,
    pub persona: Option<String>,
    pub character: Option<String>,
    pub persona_resets: Vec<String>,
    pub character_resets: Vec<String>,
    pub persona_overrides: Overrides,
    pub character_overrides: Overrides,
    pub lore_books: Option<Vec<String>>,
    pub lore_settings: Overrides,
}

pub type Naming = [Value; 6];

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    pub kind: Kind,
    pub key: &'static str,
    pub overrides: bool,
    pub required: bool,
}

const fn slot(kind: Kind, key: &'static str, overrides: bool, required: bool) -> Slot {
    Slot { kind, key, overrides, required }
}

pub const SLOTS: [Slot; 8] = [
    slot(Kind::Connection, "connection", true, false),
    slot(Kind::ChatCompletions, "chat_completions", true, false),
    slot(Kind::TextCompletions, "text_completions", true, false),
    slot(Kind::SystemPrompt, "system_prompt", true, false),
    slot(Kind::ContextTemplate, "context_template", false, false),
    slot(Kind::InstructTemplate, "instruct_template", false, false),
    slot(Kind::Persona, "persona", true, true),
    slot(Kind::Character, "character", true, true),
];

impl Slot {
    pub fn of(kind: Kind) -> Option<Slot> {
        SLOTS.iter().copied().find(|slot| slot.kind == kind)
    }

    pub fn key(kind: Kind) -> &'static str {
        Slot::of(kind).map_or_else(|| kind.file_kind(), |slot| slot.key)
    }
}

fn overrides_path(kind: Kind) -> String {
    format!("state.{}.overrides", Slot::key(kind))
}

fn unknown_key(kind: Kind, key: &str) -> Error {
    Error::UnknownKey { path: format!("{}.{key}", overrides_path(kind)) }
}

fn collect_stop(strings: &mut Vec<String>, value: &str) {
    if !is_blank(value) && !strings.iter().any(|known| known == value) {
        strings.push(value.to_owned());
    }
}

impl Default for State {
    fn default() -> State {
        let selection = |slot: &Slot| {
            (slot.kind, Selection { preset: slot.kind.default_name().map(str::to_owned), ..Selection::default() })
        };
        State {
            selections: SLOTS.iter().map(selection).collect(),
            lore: LoreSettings::default(),
            leaf: None,
            tree_view: TreeViewKind::All,
        }
    }
}

impl State {
    pub fn selection(&self, kind: Kind) -> Option<&str> {
        self.selections.get(&kind)?.preset.as_deref()
    }

    pub fn select(&mut self, kind: Kind, name: Option<String>) {
        let Some(slot) = Slot::of(kind) else {
            return;
        };
        let fallback = || slot.required.then(|| kind.default_name().unwrap_or_default().to_owned());
        self.selections.entry(kind).or_default().preset = name.or_else(fallback);
    }

    pub fn overrides(&self, kind: Kind) -> Option<&Overrides> {
        let slot = Slot::of(kind).filter(|slot| slot.overrides)?;
        Some(&self.selections.get(&slot.kind)?.overrides)
    }

    pub fn overrides_mut(&mut self, kind: Kind) -> Result<&mut Overrides> {
        match Slot::of(kind) {
            Some(slot) if slot.overrides => Ok(&mut self.selections.entry(kind).or_default().overrides),
            _ => Err(Error::NoOverrides { kind }),
        }
    }

    fn connection_overrides(&mut self) -> &mut Overrides {
        &mut self.selections.entry(Kind::Connection).or_default().overrides
    }

    pub(crate) fn validate(&mut self, config: &Config, root: &str) -> config::Result<()> {
        if let Some(index) = self.lore.books.iter().position(|name| config.lore_book(name).is_none()) {
            let path = format!("{root}.lore.books[{index}]");
            return Err(config::Error::InvalidValue { path, reason: Refusal::WrongType, field: None });
        }
        for Slot { kind, key, .. } in SLOTS {
            let path = format!("{root}.{key}");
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
            config::repoint(&mut self.lore.books, name, new_name);
            return renamed;
        }
        let renamed = name != new_name && self.selection(kind) == Some(name);
        if renamed {
            self.select(kind, Some(new_name.to_owned()));
        }
        renamed
    }

    pub(crate) fn account_override(&self, config: &Config) -> Option<(ProviderKey, String)> {
        let account = self.overrides(Kind::Connection)?.get(ACCOUNT)?.as_str()?;
        Some((self.provider(config)?, account.to_owned()))
    }

    fn overrides_account(&self, config: &Config, provider: ProviderKey, name: &str) -> bool {
        self.provider(config) == Some(provider)
            && self.overrides(Kind::Connection).and_then(|overrides| overrides.get(ACCOUNT)?.as_str()) == Some(name)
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
            self.connection_overrides().shift_remove(ACCOUNT);
        } else {
            self.connection_overrides().insert(ACCOUNT.to_owned(), account);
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
        match self.overrides(Kind::Connection).and_then(|overrides| overrides.get("provider")) {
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

    pub fn model(&self, config: &Config) -> Result<Option<String>> {
        if !self.provider(config).is_some_and(|key| ConnectionPreset::persists("model", config.provider(key))) {
            return Ok(None);
        }
        let model = self.value(config, Kind::Connection, "model")?;
        Ok(model.as_str().filter(|model| !model.is_empty()).map(str::to_owned))
    }

    pub fn naming(&self, config: &Config) -> Naming {
        let setting = |key| self.value(config, Kind::Connection, key).unwrap_or_default();
        let preset = Value::from(self.selection(Kind::Connection));
        [preset, setting("provider"), setting("model"), setting("address"), setting("port"), setting(BASE_URL)]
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

    pub fn clear_overrides(&mut self, kind: Kind) {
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
            if self.provider(config) == self.preset_provider(config) {
                self.connection_overrides().shift_remove(ACCOUNT);
            } else {
                self.override_account(config, Value::Null);
            }
        }
        Ok(())
    }

    fn preset_provider(&self, config: &Config) -> Option<ProviderKey> {
        v::decode::<Option<ProviderKey>>(&self.preset_provider_value(config)).flatten()
    }

    fn patch_connection(&mut self, config: &Config, patch: &SettingsPatch) -> Result<()> {
        let kind = Kind::Connection;
        if patch.connection_preset.changes() {
            self.clear_overrides(kind);
            self.select_existing(config, kind, patch.connection_preset.value().cloned())?;
        }
        if patch.connection_provider.changes() {
            self.clear_overrides(kind);
            match patch.connection_provider.value() {
                None => self.select(kind, None),
                Some(provider) => {
                    self.set_value(config, kind, "provider", &v::encode(provider))?;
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

    fn check_sampler_keys<'a>(protocol: Protocol, keys: impl IntoIterator<Item = &'a String>) -> Result<()> {
        let samplers = sampler_keys(protocol);
        match keys.into_iter().find(|key| !samplers.contains(key)) {
            Some(key) => Err(unknown_key(Kind::samplers(protocol), key)),
            None => Ok(()),
        }
    }

    fn update_samplers(&mut self, config: &Config, patch: &SettingsPatch) -> Result<()> {
        let changes = patch.sampler_preset.changes()
            || patch.discard_sampler_overrides
            || !patch.sampler_resets.is_empty()
            || patch.use_sampler_defaults
            || !patch.sampler_overrides.is_empty();
        let Some(protocol) = self.protocol(config) else {
            return if changes { Err(Error::NoProvider) } else { Ok(()) };
        };
        let kind = Kind::samplers(protocol);
        let changed = if patch.sampler_preset.changes() {
            let name = patch.sampler_preset.value().cloned();
            let changed = self.selection(kind) != name.as_deref();
            self.select_existing(config, kind, name)?;
            changed
        } else {
            true
        };
        if changed && patch.discard_sampler_overrides {
            self.clear_overrides(kind);
        }
        Self::check_sampler_keys(protocol, &patch.sampler_resets)?;
        self.reset_values(config, kind, &patch.sampler_resets)?;
        if patch.use_sampler_defaults {
            let defaults = config.current_fields(kind, None)?;
            for key in sampler_keys(protocol) {
                self.set_value(config, kind, &key, &defaults[&key])?;
            }
        }
        Self::check_sampler_keys(protocol, patch.sampler_overrides.keys())?;
        for (key, value) in &patch.sampler_overrides {
            self.set_value(config, kind, key, value)?;
        }
        Ok(())
    }

    fn update_system_prompt(&mut self, config: &Config, patch: &SettingsPatch) -> Result<()> {
        let kind = Kind::SystemPrompt;
        if patch.system_prompt_preset.changes() {
            self.select_existing(config, kind, patch.system_prompt_preset.value().cloned())?;
        }
        if patch.discard_system_prompt_override {
            self.reset_value(config, kind, "content")?;
        }
        match &patch.system_prompt {
            Patch::Set(content) => {
                self.set_value(config, kind, "content", &Value::String(content.clone()))?;
            }
            Patch::Clear => self.reset_value(config, kind, "content")?,
            Patch::Keep => {}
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
        let default = kind.default_name().unwrap_or_default();
        let find = |name: &str| items.iter().find(|item| item.name() == name);
        (self.selection(kind).and_then(find).or_else(|| find(default)))
            .ok_or_else(|| crate::config::Error::unknown_item(kind, default).into())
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

    pub fn speaker(&self, config: &Config, kind: Kind) -> String {
        let name = self.selection(kind).unwrap_or_default();
        let display = (config.item_exists(kind, name)).then(|| self.value(config, kind, DISPLAY_NAME).ok()).flatten();
        display.as_ref().and_then(Value::as_str).unwrap_or(name).to_owned()
    }

    pub(crate) fn update_settings(&mut self, config: &mut Config, patch: &SettingsPatch) -> Result<()> {
        if let Some(tokens) = &patch.global_banned_tokens {
            config.sampler_globals.banned_tokens.clone_from(tokens);
        }
        self.update_connection(config, patch)?;
        self.update_samplers(config, patch)?;
        self.update_system_prompt(config, patch)?;
        if patch.context_template.changes() {
            self.select_existing(config, Kind::ContextTemplate, patch.context_template.value().cloned())?;
        }
        if patch.instruct_template.changes() {
            self.select_existing(config, Kind::InstructTemplate, patch.instruct_template.value().cloned())?;
        }
        if let Some(name) = &patch.persona {
            self.select_participant(config, Kind::Persona, name)?;
        }
        if let Some(name) = &patch.character {
            self.select_participant(config, Kind::Character, name)?;
        }
        self.reset_values(config, Kind::Persona, &patch.persona_resets)?;
        self.reset_values(config, Kind::Character, &patch.character_resets)?;
        self.set_values(config, Kind::Persona, &patch.persona_overrides)?;
        self.set_values(config, Kind::Character, &patch.character_overrides)?;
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
    pub fn set_setting(&mut self, config: &Config, kind: Kind, key: &str, value: &Value) -> Result<Value> {
        let before = self.state.clone();
        let set = self.state.set_value(config, kind, key, value)?;
        if self.state != before {
            self.unsaved.change_state();
        }
        Ok(set)
    }

    pub fn ask_name(&mut self, config: &Config) -> Option<Naming> {
        let naming = self.state.naming(config);
        if self.named.as_ref().is_some_and(|(asked, _)| *asked == naming) {
            return None;
        }
        let provider = self.state.provider(config);
        let listed = provider.is_some_and(|key| key.adapter().names_models());
        let typed = self.state.model(config).ok().flatten().filter(|_| !listed);
        let asking = (provider.is_some() && typed.is_none()).then(|| naming.clone());
        self.named = Some((naming, typed));
        asking
    }

    pub fn name_model(&mut self, config: &Config, naming: Naming, name: Option<String>) {
        if self.state.naming(config) == naming {
            self.named = Some((naming, name));
        }
    }

    pub fn endpoint_url(&self, config: &Config, intent: EndpointIntent) -> Result<Option<String>> {
        let provider = config.provider(self.state.provider(config).ok_or(Error::NoProvider)?);
        provider.endpoint(intent).map(|endpoint| self.state.connection_url(config, provider, endpoint)).transpose()
    }

    pub fn text_completions_stop_sequences(&self, config: &Config) -> Result<Vec<String>> {
        let state = &self.state;
        let mut strings = Vec::new();
        match state.value(config, Kind::TextCompletions, "stop")? {
            Value::String(text) => collect_stop(&mut strings, &text),
            Value::Array(items) => {
                for item in items.iter().filter_map(Value::as_str) {
                    collect_stop(&mut strings, item);
                }
            }
            _ => {}
        }
        let instruct = state.instruct_template(config)?;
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
        let context = state.context_template(config)?;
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
        match self.path().as_slice() {
            [turn] if self.path_read() && turn.alternates.iter().all(|message| message.greeting) => self.state.leaf,
            _ => None,
        }
    }

    fn refresh_greeting(&mut self, config: &Config) -> Result<()> {
        let Some(greeting) = self.greeting_path().filter(|_| !self.streaming) else {
            return Ok(());
        };
        let turn = Arc::clone(self.path()[0]);
        if turn.alternates.iter().any(|message| message.time_modified.is_some()) {
            return Ok(());
        }
        let Some(mut seeded) = self.greetings_turn(config)? else {
            return Ok(());
        };
        let count = seeded.item_count();
        seeded.active_message = turn.active_message.filter(|&at| usize::from(at) < count).or(Some(0));
        seeded.label.clone_from(&turn.label);
        seeded.hidden = turn.hidden;
        self.drop_leaf();
        self.drop_greeting(greeting)?;
        self.register_turn(seeded);
        Ok(())
    }

    pub fn update_settings(&mut self, config: &mut Config, patch: &SettingsPatch) -> Result<()> {
        debug!("Patching the settings of chat {}: {patch:?}", self.id);
        let character = self.state.selection(Kind::Character).map(str::to_owned);
        let persona = self.state.selection(Kind::Persona).map(str::to_owned);
        self.state.update_settings(config, patch)?;
        if self.state.selection(Kind::Character) != character.as_deref() {
            if let Some(greeting) = self.greeting_path() {
                self.drop_leaf();
                self.drop_greeting(greeting)?;
            }
        } else if self.state.selection(Kind::Persona) != persona.as_deref() {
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
        let character = self.state.character(config)?;
        let persona = self.state.speaker(config, Kind::Persona);
        let speaker = self.state.speaker(config, Kind::Character);
        let template = self.state.context_template(config)?;
        let macros = Macros::new(&persona, &speaker);
        let seeded = character.greetings.iter().filter(|greeting| greeting.enabled && !is_blank(&greeting.text));
        let mut messages = seeded.map(|greeting| {
            let content = apply_context_formatting(template, &macros.expand(&greeting.text), false);
            Message {
                greeting: true,
                ..Message::with_participant(Role::Assistant, speaker.clone(), content, &self.source)
            }
        });
        let Some(first) = messages.next() else {
            return Ok(None);
        };
        let mut turn = Turn::with_source(first, &self.source);
        for message in messages {
            turn.append_item(message, self.source.now());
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
