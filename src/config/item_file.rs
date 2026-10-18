use serde_json::{Map, Value};

use super::card::{is_png, script_names};
use super::item::{free_name, index_of, with_items};
use super::load::check_preset_keys;
use super::lore::number_entries;
use super::node::{DISPLAY_NAME, Item, field_path, fields, is_known, load_fields, sort_by_name};
use super::sillytavern::is_sillytavern;
use super::world_info::is_world_info;
use super::{Config, ConnectionPreset, Error, Field, Kind, Provider, Result, VERSION};
use crate::json::plain;
use crate::text::{is_blank, trim_whitespace};

pub(super) const ROOT: &str = "item";

const ACCOUNT: &str = "account";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedItem {
    pub kind: Kind,
    pub name: String,
    pub notice: Option<String>,
}

fn top_key(path: &str) -> &str {
    let rest = path.strip_prefix(ROOT).and_then(|rest| rest.strip_prefix('.')).unwrap_or(path);
    rest.split(['.', '[']).next().unwrap_or(rest)
}

fn last_key(path: &str) -> String {
    match path.rfind("].") {
        Some(at) => path[at + 2..].to_owned(),
        None => path.strip_prefix(ROOT).and_then(|rest| rest.strip_prefix('.')).unwrap_or(path).to_owned(),
    }
}

fn item_error(kind: Kind, error: Error) -> Error {
    match error {
        Error::UnknownKey { path } => Error::UnknownItemKey { kind, key: last_key(&path) },
        Error::MissingKey { path } => Error::MissingItemKey { kind, key: last_key(&path) },
        Error::InvalidValue { path, reason, field: None } => {
            let field = Field::Item(kind, top_key(&path).to_owned());
            Error::InvalidValue { path, reason, field: Some(field) }
        }
        other => other,
    }
}

fn travels(key: &str, provider: &Provider) -> bool {
    key != ACCOUNT && ConnectionPreset::persists(key, provider)
}

pub(super) fn import<T: Item>(items: &mut Vec<T>, mut object: Map<String, Value>) -> Result<String> {
    let name = match object.get("name") {
        None => return Err(Error::MissingKey { path: field_path(ROOT, "name") }),
        Some(Value::String(name)) if !is_blank(name) => trim_whitespace(name).to_owned(),
        Some(_) => return Err(Error::NameRequired),
    };
    if is_known::<T>(DISPLAY_NAME) {
        object.entry(DISPLAY_NAME).or_insert_with(|| Value::String(name.clone()));
    }
    let name = free_name(items, &name);
    object.insert("name".to_owned(), Value::String(name.clone()));
    items.push(load_fields(&object, None, ROOT)?);
    sort_by_name(items);
    Ok(name)
}

enum Read {
    Card,
    WorldInfo(Map<String, Value>),
    SillyTavern(Map<String, Value>),
    Item(Map<String, Value>),
}

fn read(body: &[u8]) -> Result<Read> {
    if is_png(body) {
        return Ok(Read::Card);
    }
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return Err(Error::NotItemFile);
    };
    Ok(match value {
        Value::Object(object) if object.contains_key("kind") => Read::Item(object),
        Value::Object(file) if is_world_info(&file) => Read::WorldInfo(file),
        Value::Object(file) if is_sillytavern(&file) => Read::SillyTavern(file),
        _ => Read::Card,
    })
}

pub fn carried_scripts(body: &[u8]) -> Vec<String> {
    match read(body) {
        Ok(Read::Card) => script_names(body),
        _ => Vec::new(),
    }
}

impl Config {
    pub fn import_item(&mut self, stem: &str, body: &[u8], keep_scripts: bool) -> Result<ImportedItem> {
        let mut object = match read(body)? {
            Read::Card => return self.import_character_card(body, keep_scripts),
            Read::WorldInfo(file) => return self.import_world_info(stem, &file),
            Read::SillyTavern(file) => return self.import_sillytavern(stem, &file),
            Read::Item(object) => object,
        };
        let named = object.shift_remove("kind").unwrap_or_default();
        let kind = named.as_str().and_then(Kind::from_file_kind);
        let kind = kind.ok_or_else(|| Error::UnknownItemKind { kind: plain(&named) })?;
        if let Some(version) = object.shift_remove("version").filter(|version| version.as_i64() != Some(VERSION)) {
            return Err(Error::UnsupportedVersion { version: version.to_string() });
        }
        let name = self.import_fields(kind, object).map_err(|error| item_error(kind, error))?;
        Ok(ImportedItem { kind, name, notice: None })
    }

    fn import_fields(&mut self, kind: Kind, mut object: Map<String, Value>) -> Result<String> {
        if kind == Kind::Connection {
            check_preset_keys(&object, ROOT, travels)?;
        }
        for &(list, listed) in kind.lists() {
            if let Some(Value::Array(names)) = object.get_mut(list) {
                names.retain(|name| name.as_str().is_none_or(|name| self.item_exists(listed, name)));
            }
        }
        if kind == Kind::LoreBook {
            number_entries(&mut object, 0);
        }
        with_items!(self, kind, &mut items => import(items, object))
    }

    pub fn export_item(&self, kind: Kind, name: &str) -> Result<String> {
        let fields = with_items!(self, kind, &items => fields(&items[index_of(items, kind, name)?]));
        let provider = self.preset_provider(kind, Some(name)).map(|key| self.provider(key));
        let mut file = Map::new();
        file.insert("version".to_owned(), Value::from(VERSION));
        file.insert("kind".to_owned(), Value::from(kind.file_kind()));
        file.extend(fields.into_iter().filter(|(key, _)| provider.is_none_or(|provider| travels(key, provider))));
        Ok(serde_json::to_string_pretty(&Value::Object(file)).expect("a JSON value serializes"))
    }
}
