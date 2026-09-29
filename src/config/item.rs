use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::node::{Item, Node, default_fields, fields, sort_by_name};
use super::{Config, Error, Protocol, ProviderKey, Result, builtin};
use crate::text::trim_whitespace;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Connection,
    ChatCompletions,
    TextCompletions,
    SystemPrompt,
    ContextTemplate,
    InstructTemplate,
    Persona,
    Character,
}

impl Kind {
    pub fn samplers(protocol: Protocol) -> Kind {
        match protocol {
            Protocol::ChatCompletions => Kind::ChatCompletions,
            Protocol::TextCompletions => Kind::TextCompletions,
        }
    }

    /// Connection and sampler presets have none; their default is the schema defaults.
    pub fn default_name(self) -> Option<&'static str> {
        match self {
            Kind::Connection | Kind::ChatCompletions | Kind::TextCompletions => None,
            Kind::SystemPrompt => Some(builtin::DEFAULT_SYSTEM_PROMPT),
            Kind::ContextTemplate => Some(builtin::DEFAULT_CONTEXT_TEMPLATE),
            Kind::InstructTemplate => Some(builtin::DEFAULT_INSTRUCT_TEMPLATE),
            Kind::Persona => Some(builtin::DEFAULT_PERSONA),
            Kind::Character => Some(builtin::DEFAULT_CHARACTER),
        }
    }

    /// Every load seeds a missing built-in.
    fn is_builtin(self, name: &str) -> bool {
        fn named<T: Item>(items: Vec<T>, name: &str) -> bool {
            items.iter().any(|item| item.name() == name)
        }
        match self {
            Kind::Connection | Kind::ChatCompletions | Kind::TextCompletions => false,
            Kind::SystemPrompt => named(builtin::system_prompts(), name),
            Kind::ContextTemplate => named(builtin::context_templates(), name),
            Kind::InstructTemplate => named(builtin::instruct_templates(), name),
            Kind::Persona => named(builtin::personas(), name),
            Kind::Character => named(builtin::characters(), name),
        }
    }

    fn path(self) -> &'static str {
        match self {
            Kind::Connection => "config.connection_presets",
            Kind::ChatCompletions => "config.sampler_presets.chat_completions",
            Kind::TextCompletions => "config.sampler_presets.text_completions",
            Kind::SystemPrompt => "config.system_prompts",
            Kind::ContextTemplate => "config.context_templates",
            Kind::InstructTemplate => "config.instruct_templates",
            Kind::Persona => "config.personas",
            Kind::Character => "config.characters",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Kind::Connection => "connection preset",
            Kind::ChatCompletions => "chat-completions sampler preset",
            Kind::TextCompletions => "text-completions sampler preset",
            Kind::SystemPrompt => "system prompt",
            Kind::ContextTemplate => "context template",
            Kind::InstructTemplate => "instruct template",
            Kind::Persona => "persona",
            Kind::Character => "character",
        })
    }
}

/// Binds `$items` to `$kind`'s vector by reference (`&items`) or mutably (`&mut items`).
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
        }
    };
}

fn position<T: Item>(items: &[T], name: &str) -> Option<usize> {
    items.iter().position(|item| item.name() == name)
}

fn index_of<T: Item>(items: &[T], kind: Kind, name: &str) -> Result<usize> {
    position(items, name).ok_or_else(|| Error::unknown_item(kind, name))
}

/// Falls back to the shipped item named `default`, else the schema defaults.
fn current_fields<T: Item>(
    items: &[T],
    kind: Kind,
    name: Option<&str>,
    default: Option<&str>,
) -> Result<Map<String, Value>> {
    let found = |name: &str| position(items, name).map(|index| fields(&items[index]));
    if let Some(fields) = name.and_then(found) {
        return Ok(fields);
    }
    match default {
        Some(default) => found(default).ok_or_else(|| Error::unknown_item(kind, default)),
        None => Ok(default_fields::<T>()),
    }
}

fn decode_field<T: Node>(_: &[T], key: &str, value: &Value, path: &str) -> Result<Value> {
    if key == "name" {
        return Err(Error::NotOverridable {
            key: key.to_owned(),
        });
    }
    T::decode_field(key, value, path).unwrap_or_else(|| {
        Err(Error::UnknownKey {
            path: format!("{path}.{key}"),
        })
    })
}

fn check_field<T: Node>(_: &[T], key: &str, path: &str) -> Result<()> {
    if key == "name" {
        Err(Error::NotOverridable {
            key: key.to_owned(),
        })
    } else if T::is_known(key) {
        Ok(())
    } else {
        Err(Error::UnknownKey {
            path: format!("{path}.{key}"),
        })
    }
}

/// Trimmed; must be non-empty and used by no item other than the one at `allowed`.
fn validate_name<T: Item>(items: &[T], name: &str, allowed: Option<usize>) -> Result<String> {
    let name = trim_whitespace(name);
    if name.is_empty() {
        return Err(Error::NameRequired);
    }
    let taken = items
        .iter()
        .enumerate()
        .any(|(index, item)| item.name() == name && Some(index) != allowed);
    if taken {
        return Err(Error::NameTaken {
            name: name.to_owned(),
        });
    }
    Ok(name.to_owned())
}

/// Rejects `name`.
fn decode_values<T: Node>(
    items: &[T],
    values: &Map<String, Value>,
    path: &str,
) -> Result<Map<String, Value>> {
    values
        .iter()
        .map(|(key, value)| Ok((key.clone(), decode_field(items, key, value, path)?)))
        .collect()
}

fn create<T: Item>(
    items: &mut Vec<T>,
    mut fields: Map<String, Value>,
    name: &str,
    values: &Map<String, Value>,
    path: &str,
) -> Result<String> {
    let path = format!("{path}[{}]", items.len());
    let values = decode_values(items, values, &path)?;
    let name = validate_name(items, name, None)?;
    fields.insert("name".to_owned(), Value::String(name.clone()));
    fields.extend(values);
    let item = T::load_fields(&fields, None, &path)?;
    items.push(item);
    sort_by_name(items);
    Ok(name)
}

fn rename<T: Item>(items: &mut [T], kind: Kind, name: &str, new_name: &str) -> Result<String> {
    let index = index_of(items, kind, name)?;
    let new_name = validate_name(items, new_name, Some(index))?;
    if new_name != name && kind.is_builtin(name) {
        return Err(Error::RenameBuiltin {
            kind,
            name: name.to_owned(),
        });
    }
    items[index].set_name(new_name.clone());
    sort_by_name(items);
    Ok(new_name)
}

fn update<T: Item>(
    items: &mut [T],
    kind: Kind,
    name: &str,
    values: &Map<String, Value>,
    path: &str,
) -> Result<()> {
    let index = index_of(items, kind, name)?;
    let path = format!("{path}[{index}]");
    let values = decode_values(items, values, &path)?;
    let mut fields = fields(&items[index]);
    fields.extend(values);
    items[index] = T::load_fields(&fields, None, &path)?;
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

    /// No name is always accepted.
    pub fn check_item(&self, kind: Kind, name: Option<&str>) -> Result<()> {
        match name {
            Some(name) if !self.item_exists(kind, name) => Err(Error::unknown_item(kind, name)),
            _ => Ok(()),
        }
    }

    /// In the order the config keeps them: by name.
    pub fn item_names(&self, kind: Kind) -> Vec<String> {
        with_items!(self, kind, &items => items.iter().map(|item| item.name().to_owned()).collect())
    }

    /// Falls back to the kind's default: its shipped item, else schema defaults with nulls.
    pub fn current_fields(&self, kind: Kind, name: Option<&str>) -> Result<Map<String, Value>> {
        with_items!(self, kind, &items => current_fields(items, kind, name, kind.default_name()))
    }

    /// Validated as a load validates it; `name` is not settable this way.
    pub(crate) fn decode_field(
        &self,
        kind: Kind,
        key: &str,
        value: &Value,
        path: &str,
    ) -> Result<Value> {
        with_items!(self, kind, &items => decode_field(items, key, value, path))
    }

    /// Settable through [`Config::decode_field`].
    pub(crate) fn check_field(&self, kind: Kind, key: &str, path: &str) -> Result<()> {
        with_items!(self, kind, &items => check_field(items, key, path))
    }

    /// Copies `source`, or the kind's default when none or missing; trimmed `name` must be unused.
    /// A connection preset copied onto another provider leaves the source's account behind.
    pub fn create_item(
        &mut self,
        kind: Kind,
        source: Option<&str>,
        name: &str,
        values: &Map<String, Value>,
    ) -> Result<String> {
        let fields = self.current_fields(kind, source)?;
        let provider = self.preset_provider(kind, source);
        let name = with_items!(self, kind, &mut items => create(items, fields, name, values, kind.path()))?;
        self.drop_foreign_account(kind, &name, provider, values);
        Ok(name)
    }

    /// The provider of the connection preset named `name`, if `kind` is the connection's.
    fn preset_provider(&self, kind: Kind, name: Option<&str>) -> Option<ProviderKey> {
        let name = name.filter(|_| kind == Kind::Connection)?;
        let preset = self.connection_presets.iter().find(|p| p.name == name)?;
        Some(preset.provider)
    }

    /// Accounts are a provider's: a connection preset whose provider is no longer `provider` names
    /// none, unless `values` named one along with the change.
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

    /// A built-in keeps its name, as every load reseeds a missing built-in.
    pub fn rename_item(&mut self, kind: Kind, name: &str, new_name: &str) -> Result<String> {
        with_items!(self, kind, &mut items => rename(items, kind, name, new_name))
    }

    /// A connection preset whose provider changes names no account, unless `values` names one.
    pub fn update_item(
        &mut self,
        kind: Kind,
        name: &str,
        values: &Map<String, Value>,
    ) -> Result<()> {
        let provider = self.preset_provider(kind, Some(name));
        with_items!(self, kind, &mut items => update(items, kind, name, values, kind.path()))?;
        self.drop_foreign_account(kind, name, provider, values);
        Ok(())
    }

    /// The kind's shipped default cannot be removed.
    pub fn delete_item(&mut self, kind: Kind, name: &str) -> Result<()> {
        with_items!(self, kind, &mut items => delete(items, kind, name))
    }
}
