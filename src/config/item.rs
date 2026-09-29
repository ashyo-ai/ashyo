
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::node::{Item, Node, default_fields, fields, sort_by_name};
use super::{Config, Error, Protocol, Result, builtin};
use crate::text::trim_whitespace;

/// A kind of config item a chat selects.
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
    /// The sampler-preset kind of `protocol`.
    pub fn samplers(protocol: Protocol) -> Kind {
        match protocol {
            Protocol::ChatCompletions => Kind::ChatCompletions,
            Protocol::TextCompletions => Kind::TextCompletions,
        }
    }

    /// The name of the shipped item that is the kind's default; a connection or sampler preset
    /// has none, its default being the schema defaults.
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

    /// Whether the kind ships an item named `name`, which every load seeds if missing.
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

    /// The config path of the kind's vector.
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

/// Evaluate `$body` with `$items` bound to the vector of `$kind`'s items in `$config`, by
/// reference (`&items`) or mutably (`&mut items`).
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

/// The index of the item of `kind` named `name`, which must exist.
fn index_of<T: Item>(items: &[T], kind: Kind, name: &str) -> Result<usize> {
    position(items, name).ok_or_else(|| Error::unknown_item(kind, name))
}

/// Every field of the item named `name`, or else of the kind's default: the shipped item named
/// `default`, or the schema defaults when there is none.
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

/// `name` with surrounding whitespace trimmed, which must leave it non-empty and used by no item
/// other than the one at `allowed`.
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

/// Decode each of `values` for a field of the items, rejecting `name`.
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
    /// Whether an item of `kind` is named `name`.
    pub fn item_exists(&self, kind: Kind, name: &str) -> bool {
        with_items!(self, kind, &items => position(items, name).is_some())
    }

    /// Refuse `name` unless an item of `kind` is so named; no name is always accepted.
    pub fn check_item(&self, kind: Kind, name: Option<&str>) -> Result<()> {
        match name {
            Some(name) if !self.item_exists(kind, name) => Err(Error::unknown_item(kind, name)),
            _ => Ok(()),
        }
    }

    /// The names of the items of `kind`, in the order the config keeps them: by name.
    pub fn item_names(&self, kind: Kind) -> Vec<String> {
        with_items!(self, kind, &items => items.iter().map(|item| item.name().to_owned()).collect())
    }

    /// Every field, in JSON form, of the item of `kind` named `name`, or, when there is no such
    /// item, of the kind's default: its shipped default item, or else the schema defaults with
    /// null for each field without one.
    pub fn current_fields(&self, kind: Kind, name: Option<&str>) -> Result<Map<String, Value>> {
        with_items!(self, kind, &items => current_fields(items, kind, name, kind.default_name()))
    }

    /// Decode `value` for the field `key` of an item of `kind`, validated as a load validates it,
    /// and return it in its JSON form. `name` is not settable this way.
    pub(crate) fn decode_field(
        &self,
        kind: Kind,
        key: &str,
        value: &Value,
        path: &str,
    ) -> Result<Value> {
        with_items!(self, kind, &items => decode_field(items, key, value, path))
    }

    /// Check that `key` is a field of an item of `kind` settable through
    /// [`Config::decode_field`].
    pub(crate) fn check_field(&self, kind: Kind, key: &str, path: &str) -> Result<()> {
        with_items!(self, kind, &items => check_field(items, key, path))
    }

    /// Add an item of `kind` named `name`, trimmed, which must be non-empty and unused: a copy of
    /// the item named `source`, or of the kind's default when `source` is none or names no item,
    /// with each field in `values` set. Returns the name.
    pub fn create_item(
        &mut self,
        kind: Kind,
        source: Option<&str>,
        name: &str,
        values: &Map<String, Value>,
    ) -> Result<String> {
        let fields = self.current_fields(kind, source)?;
        with_items!(self, kind, &mut items => create(items, fields, name, values, kind.path()))
    }

    /// Rename the item of `kind` named `name` to `new_name`, trimmed, which must be non-empty and
    /// used by no other item. A built-in item keeps its name, as every load seeds a built-in
    /// missing by name. Returns the new name.
    pub fn rename_item(&mut self, kind: Kind, name: &str, new_name: &str) -> Result<String> {
        with_items!(self, kind, &mut items => rename(items, kind, name, new_name))
    }

    /// Set each field in `values` on the item of `kind` named `name`.
    pub fn update_item(
        &mut self,
        kind: Kind,
        name: &str,
        values: &Map<String, Value>,
    ) -> Result<()> {
        with_items!(self, kind, &mut items => update(items, kind, name, values, kind.path()))
    }

    /// Remove the item of `kind` named `name`; the kind's shipped default cannot be removed.
    pub fn delete_item(&mut self, kind: Kind, name: &str) -> Result<()> {
        with_items!(self, kind, &mut items => delete(items, kind, name))
    }
}
