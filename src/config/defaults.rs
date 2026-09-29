//! Chat defaults: the settings a new chat starts from, stored sparsely against `State::default`.

use log::debug;
use serde_json::{Map, Value};

use super::load::{API_KEY, HeldKey};
use super::{Config, Error, Kind, Result};
use crate::chat::{self, SettingsPatch, State, parse_settings};
use crate::text::is_blank;

const PATH: &str = "config.defaults";

/// Objects merge key by key; any other value replaces `base`.
fn overlay(base: &mut Value, value: &Value) {
    match (base, value) {
        (Value::Object(base), Value::Object(value)) => {
            for (key, value) in value {
                match base.get_mut(key) {
                    Some(base) => overlay(base, value),
                    None => {
                        base.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        (base, value) => *base = value.clone(),
    }
}

/// Objects diff key by key, recursively; `None` when equal.
fn difference(value: &Value, base: &Value) -> Option<Value> {
    match (value, base) {
        _ if value == base => None,
        (Value::Object(value), Value::Object(base)) => Some(Value::Object(
            (value.iter())
                .filter_map(|(key, value)| {
                    let differs = match base.get(key) {
                        Some(base) => difference(value, base),
                        None => Some(value.clone()),
                    };
                    differs.map(|value| (key.clone(), value))
                })
                .collect(),
        )),
        _ => Some(value.clone()),
    }
}

fn state_value(state: &State) -> Value {
    serde_json::to_value(state).expect("a state serializes")
}

fn read_error(error: chat::Error) -> Error {
    match error {
        chat::Error::UnknownKey { path } => Error::UnknownKey { path },
        chat::Error::MissingKey { path } => Error::MissingKey { path },
        chat::Error::InvalidValue { path } => Error::InvalidValue { path },
        other => unreachable!("the settings reader raises only validation errors: {other}"),
    }
}

/// The name of the account an API key the defaults still override becomes.
const HOLDER: &str = "Defaults";

/// Laid over [`State::default`]; the default when `root` has no `defaults` key. An `api_key`
/// connection override comes back as a held key when the defaults have a provider, and is kept
/// as it is when they have none, as nothing reads it.
pub(super) fn load(root: &Map<String, Value>, config: &Config) -> Result<(State, Option<HeldKey>)> {
    let Some(value) = root.get("defaults") else {
        return Ok((State::default(), None));
    };
    let mut object = state_value(&State::default());
    overlay(&mut object, value);
    let mut defaults = parse_settings(&object, PATH).map_err(read_error)?;
    let key = defaults.connection.overrides.remove(API_KEY);
    defaults.validate(config, PATH)?;
    let held = match (key, defaults.provider(config)) {
        (None, _) => None,
        (Some(key), None) => {
            defaults
                .connection
                .overrides
                .insert(API_KEY.to_owned(), key);
            None
        }
        (Some(Value::String(key)), Some(provider)) if !is_blank(&key) => Some(HeldKey {
            holder: HOLDER.to_owned(),
            provider,
            key,
        }),
        (Some(Value::String(_) | Value::Null), Some(_)) => None,
        (Some(_), Some(_)) => {
            return Err(Error::InvalidValue {
                path: format!("{PATH}.connection.overrides.{API_KEY}"),
            });
        }
    };
    Ok((defaults, held))
}

pub(super) fn save(defaults: &State) -> Map<String, Value> {
    match difference(&state_value(defaults), &state_value(&State::default())) {
        Some(Value::Object(object)) => object,
        _ => Map::new(),
    }
}

impl Config {
    /// A refusal still leaves the banned tokens it set, so the caller applies it to a copy.
    pub fn update_defaults(&mut self, patch: &SettingsPatch) -> chat::Result<()> {
        debug!("Patching the chat defaults: {patch:?}");
        let mut defaults = self.defaults.clone();
        defaults.update_settings(self, patch)?;
        self.defaults = defaults;
        Ok(())
    }

    /// As [`chat::Chat::save_preset`] does for a chat.
    pub fn save_default_preset(&mut self, kind: Kind) -> chat::Result<()> {
        let mut defaults = self.defaults.clone();
        defaults.save_preset(self, kind)?;
        self.defaults = defaults;
        Ok(())
    }

    /// As [`chat::Chat::save_preset_as`] does for a chat; returns the name, trimmed.
    pub fn save_default_preset_as(&mut self, kind: Kind, name: &str) -> chat::Result<String> {
        let mut defaults = self.defaults.clone();
        let name = defaults.save_preset_as(self, kind, name)?;
        self.defaults = defaults;
        Ok(name)
    }
}
