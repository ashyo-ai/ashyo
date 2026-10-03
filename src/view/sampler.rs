use serde_json::{Map, Value};

use super::field::{Control, Group, Spec, display, grouped, valued};
use crate::chat::{Result, State};
use crate::config::{Config, Kind, Number, Protocol, request_sampler_value};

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

#[derive(Default)]
struct Draft {
    label: Option<&'static str>,
    control: Option<Control>,
    min: Option<Number>,
    max: Option<Number>,
    nullable: bool,
    integer: bool,
    options: &'static [&'static str],
    order: &'static [&'static str],
    related: Option<Related>,
}

fn key_label(key: &str) -> String {
    let text = key.replace('_', " ");
    let mut chars = text.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

fn sampler(key: &'static str, draft: Draft) -> SamplerField<()> {
    let label = draft.label.map_or_else(|| key_label(key), str::to_owned);
    let limits = [draft.min, draft.max];
    let integer = draft.integer || limits.iter().flatten().any(|limit| limit.is_integer());
    let step = if integer {
        Some(Number::Integer(1))
    } else if limits.iter().flatten().next().is_some() || draft.control == Some(Control::Number) {
        Some(Number::Real(0.01))
    } else {
        None
    };
    let control = draft.control.unwrap_or(if step.is_some() { Control::Number } else { Control::Enum });
    SamplerField {
        key,
        label,
        control,
        integer,
        nullable: draft.nullable,
        min: draft.min,
        max: draft.max,
        step,
        options: draft.options,
        order: draft.order,
        related: draft.related,
        value: (),
    }
}

fn int(value: i64) -> Option<Number> {
    Some(Number::Integer(value))
}

fn real(value: f64) -> Option<Number> {
    Some(Number::Real(value))
}

fn range(min: Option<Number>, max: Option<Number>) -> Draft {
    Draft { min, max, ..Draft::default() }
}

fn real_number() -> Draft {
    control(Control::Number)
}

fn whole() -> Draft {
    Draft { integer: true, ..control(Control::Number) }
}

fn control(control: Control) -> Draft {
    Draft { control: Some(control), ..Draft::default() }
}

fn labeled(label: &'static str, draft: Draft) -> Draft {
    Draft { label: Some(label), ..draft }
}

fn chat_completions() -> Spec<SamplerField<()>> {
    vec![
        (
            "Output",
            vec![
                sampler("max_tokens", labeled("Max tokens", range(int(1), None))),
                sampler("seed", range(int(-1), None)),
            ],
        ),
        (
            "Sampling",
            vec![
                sampler("min_p", labeled("Min P", range(real(0.0), real(1.0)))),
                sampler("temperature", range(real(0.0), real(2.0))),
                sampler("top_a", labeled("Top A", range(real(0.0), real(1.0)))),
                sampler("top_k", labeled("Top K", range(int(0), None))),
                sampler("top_p", labeled("Top P", range(real(0.0), real(1.0)))),
            ],
        ),
        (
            "Penalties",
            vec![
                sampler("frequency_penalty", range(real(-2.0), real(2.0))),
                sampler("presence_penalty", range(real(-2.0), real(2.0))),
                sampler("repetition_penalty", range(real(0.0), real(2.0))),
            ],
        ),
        (
            "Model behavior",
            vec![
                sampler(
                    "reasoning_effort",
                    Draft {
                        nullable: true,
                        options: &["none", "minimal", "low", "medium", "high", "xhigh"],
                        ..Draft::default()
                    },
                ),
                sampler("verbosity", Draft { nullable: true, options: &["low", "medium", "high"], ..Draft::default() }),
            ],
        ),
        (
            "Misc.",
            vec![
                sampler("logit_bias", Draft { nullable: true, ..control(Control::Json) }),
                sampler("stop", control(Control::Json)),
            ],
        ),
    ]
}

fn text_completions() -> Spec<SamplerField<()>> {
    let unit = || range(real(0.0), real(1.0));
    vec![
        (
            "Output",
            vec![
                sampler("max_tokens", labeled("Max length", range(int(1), None))),
                sampler("seed", range(int(-1), None)),
            ],
        ),
        (
            "Sampling",
            vec![
                sampler("temperature", real_number()),
                sampler("min_p", labeled("Min P", unit())),
                sampler("top_p", labeled("Top P", unit())),
                sampler("top_k", labeled("Top K", whole())),
                sampler("top_a", labeled("Top A", unit())),
                sampler("typical_p", labeled("Typical P", unit())),
                sampler("tfs", labeled("TFS", unit())),
                sampler("top_n_sigma", labeled("Top N sigma", real_number())),
            ],
        ),
        (
            "XTC",
            vec![
                sampler("xtc_threshold", labeled("XTC threshold", unit())),
                sampler("xtc_probability", labeled("XTC probability", unit())),
            ],
        ),
        (
            "DRY",
            vec![
                sampler("dry_multiplier", labeled("DRY multiplier", real_number())),
                sampler("dry_base", labeled("DRY base", real_number())),
                sampler("dry_allowed_length", labeled("DRY allowed length", whole())),
                sampler("dry_penalty_last_n", labeled("DRY penalty last N", whole())),
                sampler("dry_sequence_breakers", labeled("DRY sequence breakers", control(Control::Json))),
            ],
        ),
        (
            "Filters / bans",
            vec![
                sampler(
                    "banned_tokens",
                    Draft {
                        related: Some(GLOBAL_BANNED_TOKENS),
                        ..labeled("Banned tokens/strings", control(Control::BannedTokens))
                    },
                ),
                sampler("logit_bias", Draft { nullable: true, ..control(Control::Json) }),
                sampler("stop", control(Control::Json)),
            ],
        ),
        (
            "Mirostat",
            vec![
                sampler("mirostat_mode", range(int(0), int(2))),
                sampler("mirostat_tau", real_number()),
                sampler("mirostat_eta", real_number()),
            ],
        ),
        (
            "Repetition",
            vec![
                sampler("repetition_penalty", real_number()),
                sampler("repetition_penalty_range", whole()),
                sampler("repetition_penalty_slope", real_number()),
                sampler("presence_penalty", real_number()),
            ],
        ),
        ("Smoothing", vec![sampler("smoothing_factor", real_number()), sampler("smoothing_curve", real_number())]),
        ("Adaptive", vec![sampler("adaptive_target", range(None, real(1.0))), sampler("adaptive_decay", unit())]),
        (
            "Dynamic temperature",
            vec![
                sampler("dynamic_temperature_range", range(real(0.0), None)),
                sampler("dynamic_temperature_exponent", real_number()),
            ],
        ),
        (
            "EOS token",
            vec![
                sampler("ban_eos_token", labeled("Ban EOS token", control(Control::Boolean))),
                sampler("ignore_eos_token", labeled("Ignore EOS token", control(Control::Boolean))),
            ],
        ),
        (
            "Grammar",
            vec![
                sampler("grammar_string", labeled("Grammar", control(Control::TextArea))),
                sampler("grammar_retain_state", control(Control::Boolean)),
            ],
        ),
        (
            "Sampler order",
            vec![sampler(
                "sampler_order",
                Draft {
                    order: &["Top K", "Top A", "Top P", "TFS", "Typical P", "Temperature", "Repetition penalty"],
                    ..control(Control::Orderable)
                },
            )],
        ),
    ]
}

fn spec(protocol: Protocol) -> Spec<SamplerField<()>> {
    match protocol {
        Protocol::ChatCompletions => chat_completions(),
        Protocol::TextCompletions => text_completions(),
    }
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
