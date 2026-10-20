use log::debug;
use serde_json::{Map, Value};

use super::{Config, Error, Kind, Result};
use crate::chat::{self, SettingsPatch, State, parse_settings};

const PATH: &str = "config.defaults";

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
        chat::Error::InvalidValue { path, reason } => Error::InvalidValue { path, reason, field: None },
        other => unreachable!("the settings reader raises only validation errors: {other}"),
    }
}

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

pub(super) fn save(defaults: &State) -> Map<String, Value> {
    match difference(&state_value(defaults), &state_value(&State::default())) {
        Some(Value::Object(object)) => object,
        _ => Map::new(),
    }
}

impl Config {
    fn edit_defaults<T>(&mut self, edit: impl FnOnce(&mut State, &mut Self) -> chat::Result<T>) -> chat::Result<T> {
        let mut defaults = self.defaults.clone();
        let value = edit(&mut defaults, self)?;
        self.defaults = defaults;
        Ok(value)
    }

    pub fn update_defaults(&mut self, patch: &SettingsPatch) -> chat::Result<()> {
        debug!("Patching the chat defaults: {patch:?}");
        self.edit_defaults(|defaults, config| defaults.update_settings(config, patch))
    }

    pub fn save_default_preset(&mut self, kind: Kind) -> chat::Result<()> {
        self.edit_defaults(|defaults, config| defaults.save_preset(config, kind))
    }

    pub fn save_default_preset_as(&mut self, kind: Kind, name: &str) -> chat::Result<String> {
        self.edit_defaults(|defaults, config| defaults.save_preset_as(config, kind, name))
    }
}
