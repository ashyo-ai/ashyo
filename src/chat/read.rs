use serde_json::{Map, Value};
use uuid::Uuid;

use super::settings::{SLOTS, Slot};
use super::{Error, LoreSettings, Overrides, Result, Selection, State, TreeViewKind};
use crate::config::node::load_fields;
use crate::config::{self, Refusal};

const LORE: &str = "lore";

fn slot_keys() -> Vec<&'static str> {
    SLOTS.iter().map(|slot| slot.key).collect()
}

fn invalid(path: String) -> Error {
    Error::InvalidValue { path, reason: Refusal::WrongType }
}

struct Object<'a> {
    map: &'a Map<String, Value>,
    path: String,
}

impl<'a> Object<'a> {
    fn new(value: &'a Value, path: String, known: &[&[&str]]) -> Result<Self> {
        let map = value.as_object().ok_or_else(|| invalid(path.clone()))?;
        let object = Object { map, path };
        if let Some(key) = map.keys().find(|key| !known.iter().any(|keys| keys.contains(&key.as_str()))) {
            return Err(Error::UnknownKey { path: object.path(key) });
        }
        Ok(object)
    }

    fn path(&self, key: &str) -> String {
        format!("{}.{key}", self.path)
    }

    fn get(&self, key: &str) -> Result<&'a Value> {
        self.map.get(key).ok_or_else(|| Error::MissingKey { path: self.path(key) })
    }

    fn decode<T>(&self, key: &str, decode: impl FnOnce(&'a Value) -> Option<T>) -> Result<T> {
        decode(self.get(key)?).ok_or_else(|| invalid(self.path(key)))
    }

    fn nullable<T>(&self, key: &str, decode: impl FnOnce(&'a Value) -> Option<T>) -> Result<Option<T>> {
        match self.get(key)? {
            Value::Null => Ok(None),
            value => decode(value).map(Some).ok_or_else(|| invalid(self.path(key))),
        }
    }

    fn optional<T>(&self, key: &str, decode: impl FnOnce(&'a Value) -> Option<T>) -> Result<Option<T>> {
        match self.map.get(key) {
            None => Ok(None),
            Some(value) => decode(value).map(Some).ok_or_else(|| invalid(self.path(key))),
        }
    }

    fn object(&self, key: &str, known: &[&str]) -> Result<Object<'a>> {
        Object::new(self.get(key)?, self.path(key), &[known])
    }

    fn kind(&self, kind: &str) -> Result<()> {
        self.decode("kind", |value| (value.as_str() == Some(kind)).then_some(()))
    }
}

fn string(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn leaf(value: &Value) -> Option<Uuid> {
    super::database::uuid(value.as_str()?).ok().map(Uuid::from_bytes)
}

fn overrides(value: &Value) -> Option<Overrides> {
    value.as_object().cloned()
}

fn parse_json(text: &str, path: &str) -> Result<Value> {
    serde_json::from_str(text).map_err(|error| Error::Parse { path: path.to_owned(), error })
}

fn selection(object: &Object<'_>, slot: &Slot) -> Result<Selection> {
    let known: &[&str] = if slot.overrides { &["preset", "overrides"] } else { &["preset"] };
    let object = object.object(slot.key, known)?;
    let preset = match slot.required {
        true => Some(object.decode("preset", string)?),
        false => object.nullable("preset", string)?,
    };
    let overrides = if slot.overrides { object.decode("overrides", overrides)? } else { Overrides::new() };
    Ok(Selection { preset, overrides })
}

fn lore(object: &Object<'_>) -> Result<LoreSettings> {
    let keys: Vec<&str> = LoreSettings::FIELDS.iter().map(|field| field.key).collect();
    let object = object.object(LORE, &keys)?;
    for key in &keys {
        object.get(key)?;
    }
    let lore = load_fields::<LoreSettings>(object.map, None, &object.path).map_err(|error| match error {
        config::Error::InvalidValue { path, reason, .. } => Error::InvalidValue { path, reason },
        _ => invalid(object.path.clone()),
    })?;
    if lore.lore_min_activations > 0 && lore.lore_max_recursion_steps > 0 {
        return Err(invalid(object.path("lore_max_recursion_steps")));
    }
    Ok(lore)
}

fn tree_view(value: &Value) -> Option<TreeViewKind> {
    match value.as_str()? {
        "all" => Some(TreeViewKind::All),
        "active_branch" => Some(TreeViewKind::ActiveBranch),
        _ => None,
    }
}

fn state(value: &Value) -> Result<State> {
    let object = Object::new(value, "state".to_owned(), &[&["kind"], &slot_keys(), &[LORE, "leaf", "tree_view"]])?;
    object.kind("state")?;
    let leaf = object.optional("leaf", leaf)?;
    let tree_view = object.optional("tree_view", tree_view)?.unwrap_or_default();
    Ok(State { leaf, tree_view, ..settings(&object)? })
}

fn settings(object: &Object<'_>) -> Result<State> {
    let selections = SLOTS.iter().map(|slot| Ok((slot.kind, selection(object, slot)?))).collect::<Result<_>>()?;
    Ok(State { selections, lore: lore(object)?, leaf: None, tree_view: TreeViewKind::All })
}

pub(crate) fn parse_settings(value: &Value, path: &str) -> Result<State> {
    settings(&Object::new(value, path.to_owned(), &[&slot_keys(), &[LORE]])?)
}

pub fn parse_state(text: &str) -> Result<State> {
    state(&parse_json(text, "state")?)
}
