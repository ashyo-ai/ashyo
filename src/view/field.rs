//! Field specs, fields, and library values' display form.

use std::fmt;

use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Control {
    BannedTokens,
    Boolean,
    ContextRows,
    Enum,
    Json,
    ModelPicker,
    ModelProviderPicker,
    MultiSelect,
    Number,
    Orderable,
    Secret,
    Text,
    TextArea,
    TextList,
}

/// A real is written with its fractional part.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Number {
    Integer(i64),
    Real(f64),
}

impl Number {
    pub fn is_integer(self) -> bool {
        matches!(self, Number::Integer(_))
    }
}

impl fmt::Display for Number {
    /// As JSON writes it: `1`, `0.0`, `0.01`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Number::Integer(value) => write!(f, "{value}"),
            Number::Real(value) => write!(f, "{}", Value::from(value)),
        }
    }
}

/// A provider, a protocol, or a vocabulary entry.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NamedOption<T> {
    pub value: T,
    pub name: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LabeledOption {
    pub value: &'static str,
    pub label: &'static str,
}

/// The size is the columns taken when shown compactly; the keys follow in field order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Group {
    pub title: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compact_size: Option<u32>,
    pub keys: Vec<&'static str>,
}

pub(super) type Spec<F> = Vec<(&'static str, Option<u32>, Vec<F>)>;

pub(super) fn is_false(value: &bool) -> bool {
    !value
}

/// Trims only spaces, tabs, line feeds, carriage returns, and form feeds.
pub(super) fn is_blank(text: &str) -> bool {
    text.trim_matches([' ', '\t', '\n', '\r', '\x0c'])
        .is_empty()
}

pub(super) fn secret_present(value: &Value) -> bool {
    value.as_str().is_some_and(|text| !is_blank(text))
}

/// A string as itself, anything else as its JSON.
fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Enum label, Yes/No, Saved key/No key, text-list count, `None` if empty, else JSON-ish text.
pub(super) fn display(
    value: &Value,
    control: Option<Control>,
    options: &[LabeledOption],
) -> String {
    if control == Some(Control::Enum) && !options.is_empty() {
        return options
            .iter()
            .find(|option| value.as_str() == Some(option.value))
            .map_or_else(|| plain(value), |option| option.label.to_owned());
    }
    if value.is_boolean() || control == Some(Control::Boolean) {
        return if *value == Value::Bool(false) {
            "No"
        } else {
            "Yes"
        }
        .to_owned();
    }
    if control == Some(Control::Secret) {
        return if secret_present(value) {
            "Saved key"
        } else {
            "No key"
        }
        .to_owned();
    }
    if control == Some(Control::TextList) {
        return match value.as_array().map_or(0, Vec::len) {
            0 => "None".to_owned(),
            1 => "1 entry".to_owned(),
            count => format!("{count} entries"),
        };
    }
    match value {
        Value::Null => "None".to_owned(),
        Value::String(text) if text.is_empty() => "None".to_owned(),
        Value::String(_) => {
            let json = value.to_string();
            json[1..json.len() - 1].to_owned()
        }
        Value::Array(items) if items.is_empty() => "None".to_owned(),
        Value::Array(items) => items
            .iter()
            .map(|item| display(item, None, &[]))
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    }
}
