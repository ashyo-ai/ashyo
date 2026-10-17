use serde_json::{Map, Value};

use super::field::{Control, Group, Spec, display, grouped, valued};
use crate::chat::{Result, State};
use crate::config::registry::Field;
use crate::config::{
    ChatCompletionsSamplers, Config, Kind, Number, Protocol, TextCompletionsSamplers, request_sampler_value,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Related {
    pub label: &'static str,
    pub control: Control,
}

const GLOBAL_BANNED_TOKENS: Related = Related { label: "Global bans", control: Control::BannedTokens };

#[derive(Debug, Clone, PartialEq)]
pub struct SamplerField<V> {
    pub key: &'static str,
    pub label: String,
    pub control: Control,
    pub integer: bool,
    pub nullable: bool,
    pub min: Option<Number>,
    pub max: Option<Number>,
    pub step: Option<Number>,
    pub options: &'static [&'static str],
    pub order: &'static [&'static str],
    related: Option<Related>,
    pub value: V,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SamplerChatValue {
    pub value: Value,
    pub display: String,
    pub default_display: String,
    pub overridden: bool,
    pub related: Vec<Related>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SamplerLibraryValue {
    pub value: Value,
    pub display: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SamplerFields<V> {
    pub sampler_groups: Vec<Group>,
    pub sampler_fields: Vec<SamplerField<V>>,
}

const SAMPLER_ORDER: &[&str] = &["Top K", "Top A", "Top P", "TFS", "Typical P", "Temperature", "Repetition penalty"];

fn options(key: &str) -> &'static [&'static str] {
    match key {
        "reasoning_effort" => &["none", "minimal", "low", "medium", "high", "xhigh"],
        "verbosity" => &["low", "medium", "high"],
        _ => &[],
    }
}

fn sampler(field: &Field) -> SamplerField<()> {
    let step = if field.integer { Number::Integer(1) } else { Number::Real(0.01) };
    SamplerField {
        key: field.key,
        label: field.label(),
        control: field.control,
        integer: field.integer,
        nullable: field.nullable,
        min: field.min,
        max: field.max,
        step: (field.control == Control::Number).then_some(step),
        options: options(field.key),
        order: if field.key == "sampler_order" { SAMPLER_ORDER } else { &[] },
        related: (field.key == "banned_tokens").then_some(GLOBAL_BANNED_TOKENS),
        value: (),
    }
}

fn spec(protocol: Protocol) -> Spec<SamplerField<()>> {
    let fields = match protocol {
        Protocol::ChatCompletions => ChatCompletionsSamplers::FIELDS,
        Protocol::TextCompletions => TextCompletionsSamplers::FIELDS,
    };
    (fields.chunk_by(|a, b| a.category == b.category))
        .filter_map(|group| Some((group.first()?.category?, group.iter().map(sampler).collect())))
        .collect()
}

pub(super) fn sampler_field(protocol: Protocol, key: &str) -> Option<SamplerField<()>> {
    spec(protocol).into_iter().flat_map(|(_, fields)| fields).find(|field| field.key == key)
}

valued! {
    SamplerField {
        key, label, control, integer, nullable,
        min, max, step, options, order, related
    }
}

pub(super) fn sampler_fields<V>(
    protocol: Protocol,
    value: impl FnMut(&SamplerField<()>) -> Result<V>,
) -> Result<SamplerFields<V>> {
    let (sampler_groups, sampler_fields) = grouped(spec(protocol), |_| true, value)?;
    Ok(SamplerFields { sampler_groups, sampler_fields })
}

fn resolve_order(field: &SamplerField<()>, value: Value) -> Value {
    let (false, Value::Array(ids)) = (field.order.is_empty(), &value) else {
        return value;
    };
    let count = field.order.len() as i64;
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
        related: field.related.into_iter().collect(),
    })
}

pub(super) fn library_value(
    protocol: Protocol,
    fields: &Map<String, Value>,
    field: &SamplerField<()>,
) -> SamplerLibraryValue {
    let value = fields.get(field.key).unwrap_or(&Value::Null);
    let value = resolve_order(field, request_sampler_value(protocol, field.key, value));
    SamplerLibraryValue { display: shown(field, &value), value }
}

fn shown(field: &SamplerField<()>, value: &Value) -> String {
    display(value, field.control, &[], field.order)
}
