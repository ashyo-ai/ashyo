use serde_json::{Map, Value};

use super::field::{ChatValue, Control, Group, ViewField, display, grouped};
use super::library::ItemValue;
use crate::chat::{Result, State};
use crate::config::registry::Field;
use crate::config::{Config, Kind, Protocol, request_sampler_value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Related {
    pub label: &'static str,
    pub control: Control,
}

pub const UNSET: &str = "Unset";

const GLOBAL_BANNED_TOKENS: Related = Related { label: "Global bans", control: Control::BannedTokens };

pub type SamplerField<V> = ViewField<V, Option<Related>>;

pub(super) fn sampler_fields<V>(
    protocol: Protocol,
    value: impl FnMut(&SamplerField<()>) -> Result<V>,
) -> Result<Vec<Group<V, Option<Related>>>> {
    let view =
        |field: &Field| Some(ViewField::new(field, (field.key == "banned_tokens").then_some(GLOBAL_BANNED_TOKENS)));
    grouped(Kind::samplers(protocol).fields(), view, value)
}

pub(super) fn chat_value(
    state: &State,
    config: &Config,
    protocol: Protocol,
    defaults: &Map<String, Value>,
    field: &SamplerField<()>,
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

pub(super) fn library_value(protocol: Protocol, fields: &Map<String, Value>, field: &SamplerField<()>) -> ItemValue {
    let value = fields.get(field.key).unwrap_or(&Value::Null);
    let value = request_sampler_value(protocol, field.key, value);
    ItemValue { display: shown(field, &value), value, ..ItemValue::default() }
}

fn shown(field: &SamplerField<()>, value: &Value) -> String {
    match value {
        Value::Null if field.nullable => UNSET.to_owned(),
        _ => display(value, field.control, &[]),
    }
}
