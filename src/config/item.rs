use serde_json::{Map, Value};
use strum::{EnumProperty, IntoEnumIterator};

use super::lore::LORE_BOOKS;
use super::node::{self, DISPLAY_NAME, Item, Node, default_fields, fields, sort_by_name};
use super::regex::REGEX_SCRIPTS;
use super::registry::Lookup;
use super::{Config, Error, Field, Protocol, ProviderKey, Result, builtin};
use crate::text::trim_whitespace;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, strum::Display, EnumProperty, strum::EnumIter)]
pub enum Kind {
    #[strum(serialize = "connection preset", props(path = "config.connection_presets", file = "connection_preset"))]
    Connection,
    #[strum(
        serialize = "chat-completions sampler preset",
        props(path = "config.sampler_presets.chat_completions", file = "chat_completions_sampler_preset")
    )]
    ChatCompletions,
    #[strum(
        serialize = "text-completions sampler preset",
        props(path = "config.sampler_presets.text_completions", file = "text_completions_sampler_preset")
    )]
    TextCompletions,
    #[strum(serialize = "system prompt", props(path = "config.system_prompts", file = "system_prompt"))]
    SystemPrompt,
    #[strum(serialize = "context template", props(path = "config.context_templates", file = "context_template"))]
    ContextTemplate,
    #[strum(serialize = "instruct template", props(path = "config.instruct_templates", file = "instruct_template"))]
    InstructTemplate,
    #[strum(serialize = "persona", props(path = "config.personas", file = "persona"))]
    Persona,
    #[strum(serialize = "character", props(path = "config.characters", file = "character"))]
    Character,
    #[strum(serialize = "lore book", props(path = "config.lore_books", file = "lore_book"))]
    LoreBook,
    #[strum(serialize = "regex script", props(path = "config.regex_scripts", file = "regex_script"))]
    RegexScript,
}

impl Kind {
    pub fn samplers(protocol: Protocol) -> Kind {
        match protocol {
            Protocol::ChatCompletions => Kind::ChatCompletions,
            Protocol::TextCompletions => Kind::TextCompletions,
        }
    }

    pub fn default_name(self) -> Option<&'static str> {
        match self {
            Kind::Connection | Kind::ChatCompletions | Kind::TextCompletions | Kind::LoreBook | Kind::RegexScript => {
                None
            }
            Kind::SystemPrompt => Some(builtin::DEFAULT_SYSTEM_PROMPT),
            Kind::ContextTemplate => Some(builtin::DEFAULT_CONTEXT_TEMPLATE),
            Kind::InstructTemplate => Some(builtin::DEFAULT_INSTRUCT_TEMPLATE),
            Kind::Persona => Some(builtin::DEFAULT_PERSONA),
            Kind::Character => Some(builtin::DEFAULT_CHARACTER),
        }
    }

    fn is_builtin(self, name: &str) -> bool {
        fn named<T: Item>(items: Vec<T>, name: &str) -> bool {
            items.iter().any(|item| item.name() == name)
        }
        match self {
            Kind::Connection | Kind::ChatCompletions | Kind::TextCompletions | Kind::LoreBook | Kind::RegexScript => {
                false
            }
            Kind::SystemPrompt => named(builtin::system_prompts(), name),
            Kind::ContextTemplate => named(builtin::context_templates(), name),
            Kind::InstructTemplate => named(builtin::instruct_templates(), name),
            Kind::Persona => named(builtin::personas(), name),
            Kind::Character => named(builtin::characters(), name),
        }
    }

    pub(super) fn path(self) -> &'static str {
        self.get_str("path").expect("every kind has a config path")
    }

    pub fn file_kind(self) -> &'static str {
        self.get_str("file").expect("every kind has an item file name")
    }

    pub fn from_file_kind(name: &str) -> Option<Kind> {
        Kind::iter().find(|kind| kind.file_kind() == name)
    }

    pub(crate) fn lists(self) -> &'static [(&'static str, Kind)] {
        match self {
            Kind::Persona => &[(LORE_BOOKS, Kind::LoreBook)],
            Kind::Character => &[(LORE_BOOKS, Kind::LoreBook), (REGEX_SCRIPTS, Kind::RegexScript)],
            _ => &[],
        }
    }
}

macro_rules! with_items {
    ($config:expr, $kind:expr, &mut $items:ident => $body:expr) => {
        with_items!(@ $config, $kind, $items, [mut], $body)
    };
    ($config:expr, $kind:expr, & $items:ident => $body:expr) => {
        with_items!(@ $config, $kind, $items, [], $body)
    };
    (@ $config:expr, $kind:expr, $items:ident, [$($mut:tt)?], $body:expr) => {
        match $kind {
            Kind::Connection => {
                let $items = &$($mut)? $config.connection_presets;
                $body
            }
            Kind::ChatCompletions => {
                let $items = &$($mut)? $config.sampler_presets.chat_completions;
                $body
            }
            Kind::TextCompletions => {
                let $items = &$($mut)? $config.sampler_presets.text_completions;
                $body
            }
            Kind::SystemPrompt => {
                let $items = &$($mut)? $config.system_prompts;
                $body
            }
            Kind::ContextTemplate => {
                let $items = &$($mut)? $config.context_templates;
                $body
            }
            Kind::InstructTemplate => {
                let $items = &$($mut)? $config.instruct_templates;
                $body
            }
            Kind::Persona => {
                let $items = &$($mut)? $config.personas;
                $body
            }
            Kind::Character => {
                let $items = &$($mut)? $config.characters;
                $body
            }
            Kind::LoreBook => {
                let $items = &$($mut)? $config.lore_books;
                $body
            }
            Kind::RegexScript => {
                let $items = &$($mut)? $config.regex_scripts;
                $body
            }
        }
    };
}

pub(super) use with_items;

fn position<T: Item>(items: &[T], name: &str) -> Option<usize> {
    items.iter().position(|item| item.name() == name)
}

pub(super) fn index_of<T: Item>(items: &[T], kind: Kind, name: &str) -> Result<usize> {
    position(items, name).ok_or_else(|| Error::unknown_item(kind, name))
}

fn current<'a, T: Item>(items: &'a [T], kind: Kind, name: Option<&str>) -> Result<Option<&'a T>> {
    let found = |name: &str| items.iter().find(|item| item.name() == name);
    if let Some(item) = name.and_then(found) {
        return Ok(Some(item));
    }
    kind.default_name().map(|default| found(default).ok_or_else(|| Error::unknown_item(kind, default))).transpose()
}

fn current_fields<T: Item>(items: &[T], kind: Kind, name: Option<&str>) -> Result<Map<String, Value>> {
    Ok(current(items, kind, name)?.map_or_else(default_fields::<T>, fields))
}

fn current_value<T: Item + Lookup>(items: &[T], kind: Kind, name: Option<&str>, key: &str) -> Result<Option<Value>> {
    Ok(match current(items, kind, name)? {
        Some(item) => item.lookup(key),
        None if T::REQUIRED.contains(&key) => Some(Value::Null),
        None => T::default().lookup(key),
    })
}

fn decode_field<T: Node>(_: &[T], key: &str, value: &Value, path: &str) -> Result<Value> {
    if key == "name" {
        return Err(Error::NotOverridable { key: key.to_owned() });
    }
    node::decode_field::<T>(key, value, path)
        .unwrap_or_else(|| Err(Error::UnknownKey { path: format!("{path}.{key}") }))
}

fn check_field<T: Node>(_: &[T], key: &str, path: &str) -> Result<()> {
    if key == "name" {
        Err(Error::NotOverridable { key: key.to_owned() })
    } else if node::is_known::<T>(key) {
        Ok(())
    } else {
        Err(Error::UnknownKey { path: format!("{path}.{key}") })
    }
}

fn check_overridable(kind: Kind, key: &str) -> Result<()> {
    if kind.lists().iter().any(|&(list, _)| list == key) {
        return Err(Error::NotOverridable { key: key.to_owned() });
    }
    Ok(())
}

fn validate_name<T: Item>(items: &[T], name: &str, allowed: Option<usize>) -> Result<String> {
    let name = trim_whitespace(name);
    if name.is_empty() {
        return Err(Error::NameRequired);
    }
    let taken = items.iter().enumerate().any(|(index, item)| item.name() == name && Some(index) != allowed);
    if taken {
        return Err(Error::NameTaken { name: name.to_owned() });
    }
    Ok(name.to_owned())
}

pub(super) fn decode_values<T: Node>(
    items: &[T],
    kind: Kind,
    values: &Map<String, Value>,
    path: &str,
) -> Result<Map<String, Value>> {
    (values.iter())
        .map(|(key, value)| {
            let value = decode_field(items, key, value, path)
                .map_err(|error| error.at_field(Field::Item(kind, key.to_owned())))?;
            Ok((key.clone(), value))
        })
        .collect()
}

pub(super) fn free_name<T: Item>(items: &[T], name: &str) -> String {
    let taken = |name: &str| position(items, name).is_some();
    if !taken(name) {
        return name.to_owned();
    }
    (2..).map(|count| format!("{name} ({count})")).find(|name| !taken(name)).expect("a suffix is free")
}

fn create<T: Item>(
    items: &mut Vec<T>,
    kind: Kind,
    mut fields: Map<String, Value>,
    name: &str,
    values: &Map<String, Value>,
    path: &str,
) -> Result<String> {
    let path = format!("{path}[{}]", items.len());
    let values = decode_values(items, kind, values, &path)?;
    let name = validate_name(items, name, None)?;
    fields.insert("name".to_owned(), Value::String(name.clone()));
    fields.extend(values);
    let item = node::load_fields::<T>(&fields, None, &path)?;
    items.push(item);
    sort_by_name(items);
    Ok(name)
}

fn rename<T: Item>(items: &mut [T], kind: Kind, name: &str, new_name: &str) -> Result<String> {
    let index = index_of(items, kind, name)?;
    let new_name = validate_name(items, new_name, Some(index))?;
    if new_name != name && kind.is_builtin(name) {
        return Err(Error::RenameBuiltin { kind, name: name.to_owned() });
    }
    if let Some(display) = items[index].display_name_mut()
        && display == name
    {
        display.clone_from(&new_name);
    }
    items[index].set_name(new_name.clone());
    sort_by_name(items);
    Ok(new_name)
}

fn update<T: Item>(items: &mut [T], kind: Kind, name: &str, values: &Map<String, Value>, path: &str) -> Result<()> {
    let index = index_of(items, kind, name)?;
    let path = format!("{path}[{index}]");
    let values = decode_values(items, kind, values, &path)?;
    let mut fields = fields(&items[index]);
    fields.extend(values);
    items[index] = node::load_fields::<T>(&fields, None, &path)?;
    Ok(())
}

fn delete<T: Item>(items: &mut Vec<T>, kind: Kind, name: &str) -> Result<()> {
    if kind.default_name() == Some(name) {
        return Err(Error::DeleteDefault { kind });
    }
    let index = index_of(items, kind, name)?;
    items.remove(index);
    Ok(())
}

impl Config {
    pub fn item_exists(&self, kind: Kind, name: &str) -> bool {
        with_items!(self, kind, &items => position(items, name).is_some())
    }

    pub fn check_item(&self, kind: Kind, name: Option<&str>) -> Result<()> {
        match name {
            Some(name) if !self.item_exists(kind, name) => Err(Error::unknown_item(kind, name)),
            _ => Ok(()),
        }
    }

    pub fn item_names(&self, kind: Kind) -> Vec<String> {
        with_items!(self, kind, &items => items.iter().map(|item| item.name().to_owned()).collect())
    }

    pub fn current_fields(&self, kind: Kind, name: Option<&str>) -> Result<Map<String, Value>> {
        with_items!(self, kind, &items => current_fields(items, kind, name))
    }

    pub(crate) fn current_value(&self, kind: Kind, name: Option<&str>, key: &str) -> Result<Option<Value>> {
        with_items!(self, kind, &items => current_value(items, kind, name, key))
    }

    pub(crate) fn decode_field(&self, kind: Kind, key: &str, value: &Value, path: &str) -> Result<Value> {
        check_overridable(kind, key)?;
        with_items!(self, kind, &items => decode_field(items, key, value, path))
    }

    pub(crate) fn check_field(&self, kind: Kind, key: &str, path: &str) -> Result<()> {
        check_overridable(kind, key)?;
        with_items!(self, kind, &items => check_field(items, key, path))
    }

    pub fn create_item(
        &mut self,
        kind: Kind,
        source: Option<&str>,
        name: &str,
        values: &Map<String, Value>,
    ) -> Result<String> {
        self.check_listed(kind, values)?;
        let values = &self.number_lore_entries(kind, source, values);
        let mut fields = self.current_fields(kind, source)?;
        if source.is_none() || fields.get(DISPLAY_NAME) == fields.get("name") {
            fields.shift_remove(DISPLAY_NAME);
        }
        let provider = self.preset_provider(kind, source);
        let name = with_items!(self, kind, &mut items => create(items, kind, fields, name, values, kind.path()))?;
        self.drop_foreign_account(kind, &name, provider, values);
        Ok(name)
    }

    pub(super) fn preset_provider(&self, kind: Kind, name: Option<&str>) -> Option<ProviderKey> {
        let name = name.filter(|_| kind == Kind::Connection)?;
        let preset = self.connection_presets.iter().find(|p| p.name == name)?;
        Some(preset.provider)
    }

    fn drop_foreign_account(
        &mut self,
        kind: Kind,
        name: &str,
        provider: Option<ProviderKey>,
        values: &Map<String, Value>,
    ) {
        if kind != Kind::Connection || values.contains_key("account") {
            return;
        }
        if let Some(preset) = (self.connection_presets.iter_mut()).find(|p| p.name == name)
            && Some(preset.provider) != provider
        {
            preset.account = None;
        }
    }

    pub fn rename_item(&mut self, kind: Kind, name: &str, new_name: &str) -> Result<String> {
        let renamed = with_items!(self, kind, &mut items => rename(items, kind, name, new_name))?;
        match kind {
            Kind::LoreBook => self.repoint_lore_book(name, Some(&renamed)),
            Kind::RegexScript => self.repoint_regex_script(name, Some(&renamed)),
            Kind::Character => self.repoint_character_filters(name, &renamed),
            _ => {}
        }
        Ok(renamed)
    }

    pub fn update_item(&mut self, kind: Kind, name: &str, values: &Map<String, Value>) -> Result<()> {
        self.check_listed(kind, values)?;
        let values = &self.number_lore_entries(kind, Some(name), values);
        let provider = self.preset_provider(kind, Some(name));
        with_items!(self, kind, &mut items => update(items, kind, name, values, kind.path()))?;
        self.drop_foreign_account(kind, name, provider, values);
        Ok(())
    }

    pub(super) fn check_listed(&self, kind: Kind, values: &Map<String, Value>) -> Result<()> {
        for &(list, listed) in kind.lists() {
            let mut names = values.get(list).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
            if let Some(name) = names.find(|name| !self.item_exists(listed, name)) {
                return Err(Error::unknown_item(listed, name));
            }
        }
        Ok(())
    }

    pub fn delete_item(&mut self, kind: Kind, name: &str) -> Result<()> {
        with_items!(self, kind, &mut items => delete(items, kind, name))?;
        match kind {
            Kind::LoreBook => self.repoint_lore_book(name, None),
            Kind::RegexScript => self.repoint_regex_script(name, None),
            _ => {}
        }
        Ok(())
    }
}
