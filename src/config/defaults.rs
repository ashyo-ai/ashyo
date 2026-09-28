//! The chat defaults: the settings part of a chat's state that a new chat starts from, read by
//! the chat state's reader, validated against the config's items, written as what differs from
//! [`State::default`], and changed by the chat settings' patch and preset saves.

use log::debug;
use serde_json::{Map, Value};

use super::{Config, Error, Kind, Result};
use crate::chat::{self, SettingsPatch, State, parse_settings};

const PATH: &str = "config.defaults";

/// `value` laid over `base`: each key of an object over `base`'s, anything else in its place.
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

/// What of `value` differs from `base`: of an object, each key that differs, by what differs of
/// it; none when they are equal.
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

/// A settings reader error as the config's.
fn read_error(error: chat::Error) -> Error {
    match error {
        chat::Error::UnknownKey { path } => Error::UnknownKey { path },
        chat::Error::MissingKey { path } => Error::MissingKey { path },
        chat::Error::InvalidValue { path } => Error::InvalidValue { path },
        other => unreachable!("the settings reader raises only validation errors: {other}"),
    }
}

/// The chat defaults `root` holds, laid over [`State::default`], read as a chat's settings are,
/// and validated against `config`'s items; the default without a `defaults` key.
pub(super) fn load(root: &Map<String, Value>, config: &Config) -> Result<State> {
    let Some(value) = root.get("defaults") else {
        return Ok(State::default());
    };
    let mut object = state_value(&State::default());
    overlay(&mut object, value);
    let mut defaults = parse_settings(&object, PATH).map_err(read_error)?;
    defaults.validate(config, PATH)?;
    Ok(defaults)
}

/// The sparse form of `defaults`: what differs from [`State::default`].
pub(super) fn save(defaults: &State) -> Map<String, Value> {
    match difference(&state_value(defaults), &state_value(&State::default())) {
        Some(Value::Object(object)) => object,
        _ => Map::new(),
    }
}

impl Config {
    /// Apply `patch` to [`Config::defaults`] as [`chat::Chat::update_settings`] applies it to a
    /// chat's state, its global banned tokens included, without seeding greetings. The patch is
    /// logged at `debug`, without an API key it sets. A refusal leaves the defaults as they
    /// were, though not the banned tokens it set, so the caller applies it to a copy.
    pub fn update_defaults(&mut self, patch: &SettingsPatch) -> chat::Result<()> {
        debug!("Patching the chat defaults: {:?}", patch.redacted());
        let mut defaults = self.defaults.clone();
        defaults.update_settings(self, patch)?;
        self.defaults = defaults;
        Ok(())
    }

    /// Write the defaults' overrides of `kind` into the item they select and clear them, as
    /// [`chat::Chat::save_preset`] does for a chat.
    pub fn save_default_preset(&mut self, kind: Kind) -> chat::Result<()> {
        let mut defaults = self.defaults.clone();
        defaults.save_preset(self, kind)?;
        self.defaults = defaults;
        Ok(())
    }

    /// Add an item of `kind` named `name` from the defaults' selection and overrides, select it
    /// in the defaults, and clear the overrides, as [`chat::Chat::save_preset_as`] does for a
    /// chat. Returns the name, trimmed.
    pub fn save_default_preset_as(&mut self, kind: Kind, name: &str) -> chat::Result<String> {
        let mut defaults = self.defaults.clone();
        let name = defaults.save_preset_as(self, kind, name)?;
        self.defaults = defaults;
        Ok(name)
    }
}
