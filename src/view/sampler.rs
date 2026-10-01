//! Samplers and their definitions.

use serde_json::{Map, Value};

use super::field::{Control, Group, Spec, display, grouped, valued};
use crate::chat::{Result, State};
use crate::config::{Config, Kind, Number, Protocol, request_sampler_value};

/// A field of another spec a sampler field is shown with, and the patch key that sets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Related {
    pub scope: &'static str,
    pub settings_key: &'static str,
    pub key: &'static str,
    pub label: &'static str,
    pub control: Control,
}

/// Shown with a text-completions preset's own.
const GLOBAL_BANNED_TOKENS: Related = Related {
    scope: "samplers.global",
    settings_key: "global_banned_tokens",
    key: "banned_tokens",
    label: "Global bans",
    control: Control::BannedTokens,
};

#[derive(Debug, Clone, PartialEq)]
pub struct SamplerField<V> {
    pub key: &'static str,
    pub label: String,
    pub short_label: String,
    pub control: Control,
    pub integer: bool,
    pub nullable: bool,
    pub min: Option<Number>,
    pub max: Option<Number>,
    pub step: Option<Number>,
    pub options: &'static [&'static str],
    /// Each entry is its index here.
    pub order: &'static [&'static str],
    related: Option<Related>,
    pub value: V,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SamplerChatValue {
    /// The chat's override, else the preset's value.
    pub value: Value,
    pub display: String,
    pub default_value: Value,
    pub default_display: String,
    /// Null when there is none.
    pub override_value: Value,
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

/// The rest follows from it.
#[derive(Default)]
struct Draft {
    label: Option<&'static str>,
    short_label: Option<&'static str>,
    control: Option<Control>,
    min: Option<Number>,
    max: Option<Number>,
    nullable: bool,
    /// A number with no limit is integral; one with a limit takes its kind from the limit.
    integer: bool,
    options: &'static [&'static str],
    order: &'static [&'static str],
    related: Option<Related>,
}

/// Its words spaced, the first capitalized.
fn key_label(key: &str) -> String {
    let text = key.replace('_', " ");
    let mut chars = text.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// Integer when a limit is or the draft says so (step 1), else step 0.01; a number with a limit or
/// a number control, else an enum with options.
fn sampler(key: &'static str, draft: Draft) -> SamplerField<()> {
    let label = draft.label.map_or_else(|| key_label(key), str::to_owned);
    let short_label = draft.short_label.map_or_else(|| label.clone(), str::to_owned);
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
        short_label,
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

/// A number with no limit: no backend bounds it.
fn real_number() -> Draft {
    control(Control::Number)
}

/// An integer with no limit: no backend bounds it.
fn whole() -> Draft {
    Draft { integer: true, ..control(Control::Number) }
}

fn control(control: Control) -> Draft {
    Draft { control: Some(control), ..Draft::default() }
}

fn labeled(label: &'static str, draft: Draft) -> Draft {
    Draft { label: Some(label), ..draft }
}

fn short(short_label: &'static str, draft: Draft) -> Draft {
    Draft { short_label: Some(short_label), ..draft }
}

fn chat_completions() -> Spec<SamplerField<()>> {
    vec![
        (
            "Output",
            Some(9),
            vec![
                sampler("max_tokens", labeled("Max tokens", range(int(1), None))),
                sampler("seed", range(int(-1), None)),
            ],
        ),
        (
            "Sampling",
            Some(8),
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
            Some(9),
            vec![
                sampler("frequency_penalty", short("Frequency", range(real(-2.0), real(2.0)))),
                sampler("presence_penalty", short("Presence", range(real(-2.0), real(2.0)))),
                sampler("repetition_penalty", short("Repetition", range(real(0.0), real(2.0)))),
            ],
        ),
        (
            "Model behavior",
            Some(10),
            vec![
                sampler(
                    "reasoning_effort",
                    Draft {
                        short_label: Some("Reasoning"),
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
            None,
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
            Some(9),
            vec![
                sampler("max_tokens", labeled("Max length", range(int(1), None))),
                sampler("seed", range(int(-1), None)),
                sampler("num_beams", labeled("Beams", whole())),
            ],
        ),
        (
            "Sampling",
            Some(8),
            vec![
                sampler("temperature", real_number()),
                sampler("min_p", labeled("Min P", unit())),
                sampler("top_p", labeled("Top P", unit())),
                sampler("top_k", labeled("Top K", whole())),
                sampler("top_a", labeled("Top A", unit())),
                sampler("typical_p", labeled("Typical P", unit())),
                sampler("tfs", labeled("TFS", unit())),
            ],
        ),
        (
            "XTC",
            Some(9),
            vec![
                sampler("xtc_threshold", labeled("XTC threshold", short("Threshold", unit()))),
                sampler("xtc_probability", labeled("XTC probability", short("Probability", unit()))),
            ],
        ),
        (
            "DRY",
            Some(8),
            vec![
                sampler("dry_multiplier", labeled("DRY multiplier", short("Multiplier", real_number()))),
                sampler("dry_base", labeled("DRY base", short("Base", real_number()))),
                sampler("dry_allowed_length", labeled("DRY allowed length", short("Allowed length", whole()))),
                sampler("dry_penalty_last_n", labeled("DRY penalty last N", short("Last N", whole()))),
                sampler(
                    "dry_sequence_breakers",
                    labeled("DRY sequence breakers", short("Sequence breakers", control(Control::Json))),
                ),
            ],
        ),
        (
            "Filters / bans",
            None,
            vec![
                sampler(
                    "banned_tokens",
                    Draft {
                        related: Some(GLOBAL_BANNED_TOKENS),
                        ..labeled("Banned tokens/strings", short("Banned", control(Control::BannedTokens)))
                    },
                ),
                sampler("logit_bias", control(Control::Json)),
                sampler("stop", control(Control::Json)),
            ],
        ),
        (
            "Mirostat",
            Some(9),
            vec![
                sampler("mirostat_mode", short("Mode", range(int(0), int(2)))),
                sampler("mirostat_tau", short("Tau", real_number())),
                sampler("mirostat_eta", short("Eta", real_number())),
            ],
        ),
        (
            "Repetition",
            Some(9),
            vec![
                sampler("repetition_penalty", short("Penalty", real_number())),
                sampler("repetition_penalty_range", short("Range", whole())),
                sampler("repetition_penalty_slope", short("Slope", real_number())),
                sampler("repetition_penalty_decay", short("Decay", real_number())),
                sampler("repetition_penalty_size", short("Size", whole())),
            ],
        ),
        (
            "Penalties",
            Some(9),
            vec![
                sampler("frequency_penalty", short("Frequency", real_number())),
                sampler("presence_penalty", short("Presence", real_number())),
            ],
        ),
        (
            "Smoothing",
            Some(9),
            vec![
                sampler("smoothing_factor", short("Factor", real_number())),
                sampler("smoothing_curve", short("Curve", real_number())),
            ],
        ),
        (
            "Tail filtering",
            Some(8),
            vec![
                sampler("epsilon_cutoff", short("Epsilon", real_number())),
                sampler("eta_cutoff", short("Eta", real_number())),
                sampler("min_keep", whole()),
                sampler("skew", real_number()),
                sampler("top_n_sigma", labeled("Top N sigma", real_number())),
            ],
        ),
        (
            "Adaptive",
            Some(8),
            vec![
                sampler("adaptive_target", short("Target", range(None, real(1.0)))),
                sampler("adaptive_decay", short("Decay", unit())),
            ],
        ),
        (
            "Dynamic temperature",
            Some(8),
            vec![
                sampler("dynamic_temperature", short("DynaTemp", control(Control::Boolean))),
                sampler("dynamic_temperature_min", short("Min", real_number())),
                sampler("dynamic_temperature_max", short("Max", real_number())),
                sampler("dynamic_temperature_exponent", short("Exponent", real_number())),
            ],
        ),
        (
            "Special tokens / sampling",
            Some(10),
            vec![
                sampler("do_sample", labeled("Sample", control(Control::Boolean))),
                sampler("ban_eos_token", labeled("Ban EOS token", control(Control::Boolean))),
                sampler("ignore_eos_token", labeled("Ignore EOS token", control(Control::Boolean))),
            ],
        ),
        (
            "Grammar",
            None,
            vec![
                sampler("grammar_string", labeled("Grammar", control(Control::TextArea))),
                sampler("grammar_retain_state", short("Retain grammar", control(Control::Boolean))),
            ],
        ),
        (
            "Sampler order",
            None,
            vec![sampler(
                "sampler_order",
                Draft {
                    order: &["Top K", "Top A", "Top P", "TFS", "Typical P", "Temperature", "Repetition penalty"],
                    ..short("Order", control(Control::Orderable))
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
    spec(protocol).into_iter().flat_map(|(_, _, fields)| fields).find(|field| field.key == key)
}

valued! {
    SamplerField {
        key, label, short_label, control, integer, nullable,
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

/// Each in-range index once in its order, then each left out, ascending; other values as is.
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

/// A real keeps its fractional part; `defaults` are the samplers' defaults.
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
        default_value,
        override_value: overridden.map_or(Value::Null, exact),
        overridden: overridden.is_some(),
        related: field.related.into_iter().collect(),
    })
}

/// A real keeps its fractional part.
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
