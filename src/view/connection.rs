
use serde::Serialize;
use serde_json::{Map, Value};

use super::field::{Control, Group, NamedOption, Number, Spec, display, is_false, secret_present};
use crate::chat::{Result, State};
use crate::config::{Config, ConnectionPreset, Kind, Provider};
use crate::provider::MODEL_QUANTIZATIONS;

/// A connection-preset field and, as `V`, its value.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConnectionField<V> {
    pub key: &'static str,
    pub label: &'static str,
    pub control: Control,
    pub nullable: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub integer: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<Number>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<Number>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<Number>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<NamedOption<&'static str>>,
    #[serde(flatten)]
    pub value: V,
}

/// A connection field's value as a chat reads it. A secret shows only whether it is set.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChatValue {
    /// The chat's override, else the preset's value.
    pub value: Value,
    /// The preset's value.
    pub inherited_value: Value,
    /// The chat's override, null when there is none.
    pub override_value: Value,
    pub overridden: bool,
    pub secret_present: bool,
    pub inherited_secret_present: bool,
}

/// A connection field's value as a library preset holds it. A secret shows only whether it is
/// set.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LibraryValue {
    pub value: Value,
    pub secret_present: bool,
    pub display: String,
}

/// The connection fields a provider takes, in their groups.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConnectionFields<V> {
    pub connection_groups: Vec<Group>,
    pub connection_fields: Vec<ConnectionField<V>>,
}

fn field(key: &'static str, label: &'static str, control: Control) -> ConnectionField<()> {
    ConnectionField {
        key,
        label,
        control,
        nullable: false,
        integer: false,
        min: None,
        max: None,
        step: None,
        options: Vec::new(),
        value: (),
    }
}

/// A nullable integer field between `min` and, if given, `max`.
fn integer(
    key: &'static str,
    label: &'static str,
    min: i64,
    max: Option<i64>,
) -> ConnectionField<()> {
    ConnectionField {
        nullable: true,
        integer: true,
        min: Some(Number::Integer(min)),
        max: max.map(Number::Integer),
        step: Some(Number::Integer(1)),
        ..field(key, label, Control::Number)
    }
}

/// The spec.
fn spec() -> Spec<ConnectionField<()>> {
    let quantizations = MODEL_QUANTIZATIONS
        .iter()
        .map(|&quantization| NamedOption {
            value: quantization,
            name: quantization,
        })
        .collect();
    vec![
        (
            "Endpoint",
            Some(8),
            vec![
                field("address", "Address", Control::Text),
                integer("port", "Port", 1, Some(65535)),
            ],
        ),
        (
            "Authentication",
            None,
            vec![field("api_key", "API key", Control::Secret)],
        ),
        (
            "Model",
            None,
            vec![field("model", "Model", Control::ModelPicker)],
        ),
        (
            "Routing",
            None,
            vec![
                field(
                    "model_providers",
                    "Model providers",
                    Control::ModelProviderPicker,
                ),
                ConnectionField {
                    options: quantizations,
                    ..field(
                        "model_quantizations",
                        "Model quantizations",
                        Control::MultiSelect,
                    )
                },
                field(
                    "allow_fallback_providers",
                    "Allow fallback providers",
                    Control::Boolean,
                ),
            ],
        ),
        (
            "Context",
            Some(8),
            vec![
                integer("context_size", "Context size", 1, None),
                field(
                    "context_size_auto_update",
                    "Auto-update on connect",
                    Control::Boolean,
                ),
            ],
        ),
    ]
}

/// The connection fields `provider` takes, in their groups, each with its value from `value`;
/// none without a provider. A group left without fields is left out.
pub(super) fn connection_fields<V>(
    provider: Option<&Provider>,
    mut value: impl FnMut(&ConnectionField<()>) -> Result<V>,
) -> Result<ConnectionFields<V>> {
    let mut connection_groups = Vec::new();
    let mut connection_fields = Vec::new();
    for (title, compact_size, fields) in spec() {
        let active: Vec<_> = fields
            .into_iter()
            .filter(|field| {
                provider.is_some_and(|provider| ConnectionPreset::persists(field.key, provider))
            })
            .collect();
        if active.is_empty() {
            continue;
        }
        connection_groups.push(Group {
            title,
            compact_size,
            keys: active.iter().map(|field| field.key).collect(),
        });
        for field in active {
            let value = value(&field)?;
            connection_fields.push(field.with_value(value));
        }
    }
    Ok(ConnectionFields {
        connection_groups,
        connection_fields,
    })
}

impl ConnectionField<()> {
    /// The field with `value`.
    fn with_value<V>(self, value: V) -> ConnectionField<V> {
        ConnectionField {
            key: self.key,
            label: self.label,
            control: self.control,
            nullable: self.nullable,
            integer: self.integer,
            min: self.min,
            max: self.max,
            step: self.step,
            options: self.options,
            value,
        }
    }
}

/// The value `state`, a chat's or the chat defaults, reads for `field` of its connection.
pub(super) fn chat_value(
    state: &State,
    config: &Config,
    field: &ConnectionField<()>,
) -> Result<ChatValue> {
    let setting = state.setting(config, Kind::Connection, field.key)?;
    let overridden = state
        .overrides(Kind::Connection)
        .and_then(|overrides| overrides.get(field.key));
    if field.control == Control::Secret {
        return Ok(ChatValue {
            value: Value::Null,
            inherited_value: Value::Null,
            override_value: Value::Null,
            overridden: overridden.is_some(),
            secret_present: secret_present(&setting.value),
            inherited_secret_present: secret_present(&setting.base),
        });
    }
    Ok(ChatValue {
        value: setting.value,
        inherited_value: setting.base,
        override_value: overridden.cloned().unwrap_or(Value::Null),
        overridden: overridden.is_some(),
        secret_present: false,
        inherited_secret_present: false,
    })
}

/// The value of `field` in a preset's `fields`, a null address or port taking the value of
/// `provider`, the preset's own.
pub(super) fn library_value(
    fields: &Map<String, Value>,
    provider: Option<&Provider>,
    field: &ConnectionField<()>,
) -> LibraryValue {
    let mut value = fields.get(field.key).cloned().unwrap_or(Value::Null);
    if value.is_null()
        && let Some(provider) = provider
    {
        value = provider.field(field.key);
    }
    let secret = field.control == Control::Secret;
    LibraryValue {
        display: display(&value, Some(field.control), &[]),
        secret_present: secret && secret_present(&value),
        value: if secret { Value::Null } else { value },
    }
}
