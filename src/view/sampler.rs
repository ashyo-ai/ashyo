use serde_json::{Map, Value};

use super::field::{ChatValue, Group, ViewField, display, grouped};
use super::library::ItemValue;
use crate::chat::{Result, State};
use crate::config::{Config, Kind, Protocol, request_sampler_value};

pub const UNSET: &str = "Unset";

pub(super) fn sampler_fields<V>(
    protocol: Protocol,
    value: impl FnMut(&ViewField<()>) -> Result<V>,
) -> Result<Vec<Group<V>>> {
    grouped(Kind::samplers(protocol).fields(), |field| Some(ViewField::new(field, ())), value)
}

pub(super) fn chat_value(
    state: &State,
    config: &Config,
    protocol: Protocol,
    defaults: &Map<String, Value>,
    field: &ViewField<()>,
) -> Result<ChatValue> {
    let kind = Kind::samplers(protocol);
    let exact = |value: &Value| request_sampler_value(protocol, field.key, value);
    let setting = state.setting(config, kind, field.key)?;
    let overridden = state.overrides(kind).and_then(|overrides| overrides.get(field.key));
    let value = exact(&setting.value);
    let default_value = exact(defaults.get(field.key).unwrap_or(&Value::Null));
    Ok(ChatValue {
        display: shown(field, &value),
        value,
        base_display: shown(field, &default_value),
        overridden: overridden.is_some(),
    })
}

pub(super) fn library_value(protocol: Protocol, fields: &Map<String, Value>, field: &ViewField<()>) -> ItemValue {
    let value = fields.get(field.key).unwrap_or(&Value::Null);
    let value = request_sampler_value(protocol, field.key, value);
    ItemValue { display: shown(field, &value), value, ..ItemValue::default() }
}

fn shown(field: &ViewField<()>, value: &Value) -> String {
    match value {
        Value::Null if field.nullable => UNSET.to_owned(),
        _ => display(value, field.control, &[]),
    }
}
