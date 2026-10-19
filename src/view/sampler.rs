use serde_json::{Map, Value};

use super::field::{Control, Group, ViewField, display, grouped};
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

#[derive(Debug, Clone, PartialEq)]
pub struct SamplerExtra {
    pub order: &'static [&'static str],
    pub related: Option<Related>,
}

pub type SamplerField<V> = ViewField<V, SamplerExtra>;

#[derive(Debug, Clone, PartialEq)]
pub struct SamplerChatValue {
    pub value: Value,
    pub display: String,
    pub default_display: String,
    pub overridden: bool,
}

const SAMPLER_ORDER: &[&str] = &["Top K", "Top A", "Top P", "TFS", "Typical P", "Temperature", "Repetition penalty"];

pub(super) fn sampler_fields<V>(
    protocol: Protocol,
    value: impl FnMut(&SamplerField<()>) -> Result<V>,
) -> Result<Vec<Group<V, SamplerExtra>>> {
    let view = |field: &Field| {
        let order = if field.key == "sampler_order" { SAMPLER_ORDER } else { &[] };
        let related = (field.key == "banned_tokens").then_some(GLOBAL_BANNED_TOKENS);
        Some(ViewField::new(field, SamplerExtra { order, related }))
    };
    grouped(Kind::samplers(protocol).fields(), view, value)
}

fn resolve_order(field: &SamplerField<()>, value: Value) -> Value {
    let (false, Value::Array(ids)) = (field.extra.order.is_empty(), &value) else {
        return value;
    };
    let count = field.extra.order.len() as i64;
    let mut result: Vec<i64> = Vec::new();
    let ids = ids.iter().filter_map(Value::as_i64).chain(0..count);
    for id in ids {
        if (0..count).contains(&id) && !result.contains(&id) {
            result.push(id);
        }
    }
    Value::from(result)
}

pub(super) fn chat_value(
    state: &State,
    config: &Config,
    protocol: Protocol,
    defaults: &Map<String, Value>,
    field: &SamplerField<()>,
) -> Result<SamplerChatValue> {
    let kind = Kind::samplers(protocol);
    let exact = |value: &Value| request_sampler_value(protocol, field.key, value);
    let setting = state.setting(config, kind, field.key)?;
    let overridden = state.overrides(kind).and_then(|overrides| overrides.get(field.key));
    let value = resolve_order(field, exact(&setting.value));
    let default_value = exact(defaults.get(field.key).unwrap_or(&Value::Null));
    Ok(SamplerChatValue {
        display: shown(field, &value),
        value,
        default_display: shown(field, &default_value),
        overridden: overridden.is_some(),
    })
}

pub(super) fn library_value(protocol: Protocol, fields: &Map<String, Value>, field: &SamplerField<()>) -> ItemValue {
    let value = fields.get(field.key).unwrap_or(&Value::Null);
    let value = resolve_order(field, request_sampler_value(protocol, field.key, value));
    ItemValue { display: shown(field, &value), value, ..ItemValue::default() }
}

fn shown(field: &SamplerField<()>, value: &Value) -> String {
    match value {
        Value::Null if field.nullable => UNSET.to_owned(),
        _ => display(value, field.control, &[], field.extra.order),
    }
}
