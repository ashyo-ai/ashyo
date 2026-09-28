
use serde::Serialize;
use serde_json::{Map, Value};

use super::field::{Control, Group, Number, Spec, display};
use crate::chat::{Result, State};
use crate::config::{Config, Kind, Protocol, request_sampler_value};

/// A field of another spec a sampler field is shown with, and the settings patch key that sets
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Related {
    pub scope: &'static str,
    pub settings_key: &'static str,
    pub key: &'static str,
    pub label: &'static str,
    pub control: Control,
}

/// The global banned tokens, shown with a text-completions preset's own.
const GLOBAL_BANNED_TOKENS: Related = Related {
    scope: "samplers.global",
    settings_key: "global_banned_tokens",
    key: "banned_tokens",
    label: "Global bans",
    control: Control::BannedTokens,
};

/// A sampler field and, as `V`, its value.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SamplerField<V> {
    pub key: &'static str,
    pub label: String,
    /// The label where space is short.
    pub short_label: String,
    pub control: Control,
    pub integer: bool,
    pub nullable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<Number>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<Number>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<Number>,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub options: &'static [&'static str],
    /// The labels of the entries an orderable field orders, each entry its index here.
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub order: &'static [&'static str],
    #[serde(skip)]
    related: Option<Related>,
    #[serde(flatten)]
    pub value: V,
}

/// A sampler's value as a chat reads it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SamplerChatValue {
    /// The chat's override, else the preset's value.
    pub value: Value,
    /// The sampler's default.
    pub default_value: Value,
    /// The chat's override, null when there is none.
    pub override_value: Value,
    pub overridden: bool,
    /// The fields of other specs shown with the sampler.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<Related>,
}

/// A sampler's value as a library preset holds it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SamplerLibraryValue {
    pub value: Value,
    pub display: String,
}

/// A protocol's samplers, in their groups.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SamplerFields<V> {
    pub sampler_groups: Vec<Group>,
    pub sampler_fields: Vec<SamplerField<V>>,
}

/// What a spec entry sets; the rest follows from it.
#[derive(Default)]
struct Draft {
    label: Option<&'static str>,
    short_label: Option<&'static str>,
    control: Option<Control>,
    min: Option<Number>,
    max: Option<Number>,
    nullable: bool,
    options: &'static [&'static str],
    order: &'static [&'static str],
    related: Option<Related>,
}

/// `key` as a label: its words spaced, the first capitalized.
fn key_label(key: &str) -> String {
    let text = key.replace('_', " ");
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// The field `key` of `draft`: labeled from its key unless labeled, its short label its label
/// unless given; an integer when a limit is; stepping by 1 as an integer, else by 0.01 with a
/// real limit; a number when it has a limit, else an enum when it has options, unless its
/// control is given.
fn sampler(key: &'static str, draft: Draft) -> SamplerField<()> {
    let label = draft.label.map_or_else(|| key_label(key), str::to_owned);
    let short_label = draft
        .short_label
        .map_or_else(|| label.clone(), str::to_owned);
    let limits = [draft.min, draft.max];
    let integer = limits.iter().flatten().any(|limit| limit.is_integer());
    let step = if integer {
        Some(Number::Integer(1))
    } else if limits.iter().flatten().next().is_some() {
        Some(Number::Real(0.01))
    } else {
        None
    };
    let control = draft.control.unwrap_or(if step.is_some() {
        Control::Number
    } else {
        Control::Enum
    });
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

/// A field between `min` and `max`.
fn range(min: Option<Number>, max: Option<Number>) -> Draft {
    Draft {
        min,
        max,
        ..Draft::default()
    }
}

/// A field with `control`.
fn control(control: Control) -> Draft {
    Draft {
        control: Some(control),
        ..Draft::default()
    }
}

/// `draft` labeled `label`.
fn labeled(label: &'static str, draft: Draft) -> Draft {
    Draft {
        label: Some(label),
        ..draft
    }
}

/// `draft` labeled `short_label` where space is short.
fn short(short_label: &'static str, draft: Draft) -> Draft {
    Draft {
        short_label: Some(short_label),
        ..draft
    }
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
                sampler("top_k", labeled("Top K", range(int(-1), int(500)))),
                sampler("top_p", labeled("Top P", range(real(0.0), real(1.0)))),
            ],
        ),
        (
            "Penalties",
            Some(9),
            vec![
                sampler(
                    "frequency_penalty",
                    short("Frequency", range(real(-2.0), real(2.0))),
                ),
                sampler(
                    "presence_penalty",
                    short("Presence", range(real(-2.0), real(2.0))),
                ),
                sampler(
                    "repetition_penalty",
                    short("Repetition", range(real(0.0), real(2.0))),
                ),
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
                sampler(
                    "verbosity",
                    Draft {
                        nullable: true,
                        options: &["low", "medium", "high"],
                        ..Draft::default()
                    },
                ),
            ],
        ),
        (
            "Misc.",
            None,
            vec![
                sampler(
                    "logit_bias",
                    Draft {
                        nullable: true,
                        ..control(Control::Json)
                    },
                ),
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
                sampler("num_beams", labeled("Beams", range(int(1), int(20)))),
            ],
        ),
        (
            "Sampling",
            Some(8),
            vec![
                sampler("temperature", range(real(0.0), real(2.0))),
                sampler("min_p", labeled("Min P", unit())),
                sampler("top_p", labeled("Top P", unit())),
                sampler("top_k", labeled("Top K", range(int(-1), int(500)))),
                sampler("top_a", labeled("Top A", unit())),
                sampler("typical_p", labeled("Typical P", unit())),
                sampler("tfs", labeled("TFS", unit())),
            ],
        ),
        (
            "XTC",
            Some(9),
            vec![
                sampler(
                    "xtc_threshold",
                    labeled("XTC threshold", short("Threshold", unit())),
                ),
                sampler(
                    "xtc_probability",
                    labeled("XTC probability", short("Probability", unit())),
                ),
            ],
        ),
        (
            "DRY",
            Some(8),
            vec![
                sampler(
                    "dry_multiplier",
                    labeled(
                        "DRY multiplier",
                        short("Multiplier", range(real(0.0), real(5.0))),
                    ),
                ),
                sampler(
                    "dry_base",
                    labeled("DRY base", short("Base", range(real(0.0), real(4.0)))),
                ),
                sampler(
                    "dry_allowed_length",
                    labeled(
                        "DRY allowed length",
                        short("Allowed length", range(int(0), int(20))),
                    ),
                ),
                sampler(
                    "dry_penalty_last_n",
                    labeled(
                        "DRY penalty last N",
                        short("Last N", range(int(-1), int(8192))),
                    ),
                ),
                sampler(
                    "dry_sequence_breakers",
                    labeled(
                        "DRY sequence breakers",
                        short("Sequence breakers", control(Control::Json)),
                    ),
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
                        ..labeled(
                            "Banned tokens/strings",
                            short("Banned", control(Control::BannedTokens)),
                        )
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
                sampler("mirostat_tau", short("Tau", range(real(0.0), real(20.0)))),
                sampler("mirostat_eta", short("Eta", unit())),
            ],
        ),
        (
            "Repetition",
            Some(9),
            vec![
                sampler(
                    "repetition_penalty",
                    short("Penalty", range(real(1.0), real(3.0))),
                ),
                sampler(
                    "repetition_penalty_range",
                    short("Range", range(int(0), int(8192))),
                ),
                sampler(
                    "repetition_penalty_slope",
                    short("Slope", range(real(0.0), real(10.0))),
                ),
                sampler("repetition_penalty_decay", short("Decay", unit())),
                sampler(
                    "repetition_penalty_size",
                    short("Size", range(int(0), int(8192))),
                ),
            ],
        ),
        (
            "Penalties",
            Some(9),
            vec![
                sampler(
                    "frequency_penalty",
                    short("Frequency", range(real(-2.0), real(2.0))),
                ),
                sampler(
                    "presence_penalty",
                    short("Presence", range(real(-2.0), real(2.0))),
                ),
            ],
        ),
        (
            "Smoothing",
            Some(9),
            vec![
                sampler(
                    "smoothing_factor",
                    short("Factor", range(real(0.0), real(10.0))),
                ),
                sampler(
                    "smoothing_curve",
                    short("Curve", range(real(0.0), real(10.0))),
                ),
            ],
        ),
        (
            "Tail filtering",
            Some(8),
            vec![
                sampler(
                    "epsilon_cutoff",
                    short("Epsilon", range(real(0.0), real(9.0))),
                ),
                sampler("eta_cutoff", short("Eta", range(real(0.0), real(20.0)))),
                sampler("min_keep", range(int(0), int(50))),
                sampler("skew", range(real(-5.0), real(5.0))),
                sampler(
                    "top_n_sigma",
                    labeled("Top N sigma", range(real(0.0), real(5.0))),
                ),
            ],
        ),
        (
            "Adaptive",
            Some(8),
            vec![
                sampler(
                    "adaptive_target",
                    short("Target", range(real(-0.01), real(1.0))),
                ),
                sampler("adaptive_decay", short("Decay", unit())),
            ],
        ),
        (
            "Dynamic temperature",
            Some(8),
            vec![
                sampler(
                    "dynamic_temperature",
                    short("DynaTemp", control(Control::Boolean)),
                ),
                sampler(
                    "dynamic_temperature_min",
                    short("Min", range(real(0.0), real(5.0))),
                ),
                sampler(
                    "dynamic_temperature_max",
                    short("Max", range(real(0.0), real(5.0))),
                ),
                sampler(
                    "dynamic_temperature_exponent",
                    short("Exponent", range(real(0.001), real(10.0))),
                ),
            ],
        ),
        (
            "Special tokens / sampling",
            Some(10),
            vec![
                sampler("do_sample", labeled("Sample", control(Control::Boolean))),
                sampler(
                    "ban_eos_token",
                    labeled("Ban EOS token", control(Control::Boolean)),
                ),
                sampler(
                    "ignore_eos_token",
                    labeled("Ignore EOS token", control(Control::Boolean)),
                ),
            ],
        ),
        (
            "Grammar",
            None,
            vec![
                sampler(
                    "grammar_string",
                    labeled("Grammar", control(Control::TextArea)),
                ),
                sampler(
                    "grammar_retain_state",
                    short("Retain grammar", control(Control::Boolean)),
                ),
            ],
        ),
        (
            "Sampler order",
            None,
            vec![sampler(
                "sampler_order",
                Draft {
                    order: &[
                        "Top K",
                        "Top A",
                        "Top P",
                        "TFS",
                        "Typical P",
                        "Temperature",
                        "Repetition penalty",
                    ],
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

/// The sampler `key` of `protocol`'s spec.
pub(crate) fn sampler_field(protocol: Protocol, key: &str) -> Option<SamplerField<()>> {
    spec(protocol)
        .into_iter()
        .flat_map(|(_, _, fields)| fields)
        .find(|field| field.key == key)
}

impl SamplerField<()> {
    /// The field with `value`.
    fn with_value<V>(self, value: V) -> SamplerField<V> {
        SamplerField {
            key: self.key,
            label: self.label,
            short_label: self.short_label,
            control: self.control,
            integer: self.integer,
            nullable: self.nullable,
            min: self.min,
            max: self.max,
            step: self.step,
            options: self.options,
            order: self.order,
            related: self.related,
            value,
        }
    }
}

/// `protocol`'s samplers, in their groups, each with its value from `value`.
pub(super) fn sampler_fields<V>(
    protocol: Protocol,
    mut value: impl FnMut(&SamplerField<()>) -> Result<V>,
) -> Result<SamplerFields<V>> {
    let mut sampler_groups = Vec::new();
    let mut sampler_fields = Vec::new();
    for (title, compact_size, fields) in spec(protocol) {
        sampler_groups.push(Group {
            title,
            compact_size,
            keys: fields.iter().map(|field| field.key).collect(),
        });
        for field in fields {
            let value = value(&field)?;
            sampler_fields.push(field.with_value(value));
        }
    }
    Ok(SamplerFields {
        sampler_groups,
        sampler_fields,
    })
}

/// `value` of an orderable `field` as the entries it orders: each index in range once, in its
/// order, then each index it leaves out, ascending. Any other value is itself.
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

/// The value `state`, a chat's or the chat defaults, reads for the sampler `field` of
/// `protocol`, a real keeping its fractional part, beside `defaults`, the samplers' defaults.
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
    let overridden = state
        .overrides(kind)
        .and_then(|overrides| overrides.get(field.key));
    Ok(SamplerChatValue {
        value: resolve_order(field, exact(&setting.value)),
        default_value: exact(defaults.get(field.key).unwrap_or(&Value::Null)),
        override_value: overridden.map_or(Value::Null, exact),
        overridden: overridden.is_some(),
        related: field.related.into_iter().collect(),
    })
}

/// The value of the sampler `field` of `protocol` in a preset's `fields`, a real keeping its
/// fractional part.
pub(super) fn library_value(
    protocol: Protocol,
    fields: &Map<String, Value>,
    field: &SamplerField<()>,
) -> SamplerLibraryValue {
    let value = fields.get(field.key).unwrap_or(&Value::Null);
    let value = resolve_order(field, request_sampler_value(protocol, field.key, value));
    SamplerLibraryValue {
        display: display(&value, Some(field.control), &[]),
        value,
    }
}

/// Why `value` was refused for the sampler `field`, in its label's terms.
pub(crate) fn check_sampler_value(field: &SamplerField<()>, value: &Value) -> String {
    let label = &field.label;
    if value.is_null() {
        return format!("{label} is required.");
    }
    if !field.options.is_empty() {
        return format!("{label} must be one of: {}.", field.options.join(", "));
    }
    if field.control == Control::Boolean {
        return format!("{label} must be true or false.");
    }
    if field.control != Control::Number && field.min.is_none() && field.max.is_none() {
        return format!("Invalid value for {label}.");
    }
    if field.integer && !value.is_i64() {
        return format!("{label} must be an integer.");
    }
    if !value.is_number() {
        return format!("{label} must be a number.");
    }
    match (field.min, field.max) {
        (Some(min), Some(max)) => format!("{label} must be between {min} and {max}."),
        (Some(min), None) => format!("{label} must be {min} or higher."),
        (None, Some(max)) => format!("{label} must be {max} or lower."),
        (None, None) => format!("Invalid value for {label}."),
    }
}
