
use std::fmt;

use serde::Serialize;
use serde_json::Value;

/// How a frontend edits a field.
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

/// A numeric limit or step: an integer, or a real written with its fractional part.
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

/// An option named by `name`: a provider, a protocol, or a vocabulary entry.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NamedOption<T> {
    pub value: T,
    pub name: &'static str,
}

/// An option of an enum field, shown as `label`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LabeledOption {
    pub value: &'static str,
    pub label: &'static str,
}

/// A group of a grouped spec: its title, how many columns it takes when shown compactly, and
/// the keys of its fields, which follow in the same order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Group {
    pub title: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compact_size: Option<u32>,
    pub keys: Vec<&'static str>,
}

/// A grouped spec: each group's title and compact size, and its fields.
pub(super) type Spec<F> = Vec<(&'static str, Option<u32>, Vec<F>)>;

pub(super) fn is_false(value: &bool) -> bool {
    !value
}

/// Whether `text` is empty once spaces, tabs, line feeds, carriage returns, and form feeds are
/// trimmed from both ends.
pub(super) fn is_blank(text: &str) -> bool {
    text.trim_matches([' ', '\t', '\n', '\r', '\x0c'])
        .is_empty()
}

/// Whether `value` is a string holding more than whitespace.
pub(super) fn secret_present(value: &Value) -> bool {
    value.as_str().is_some_and(|text| !is_blank(text))
}

/// A value as its own text: a string as itself, anything else as its JSON.
fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// `value` as a library row shows it, edited by `control` with `options`: an enum's option
/// label; `Yes` or `No` for a boolean; `Saved key` or `No key` for a secret; the entry count of
/// a text list; `None` for null and for an empty string, list, or text list; a string escaped as
/// JSON writes it, without its quotes; a list's elements joined by commas; anything else as its
/// JSON.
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
