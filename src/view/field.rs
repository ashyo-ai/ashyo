//! Field specs, fields, and library values' display form.

use std::fmt;

use serde::Serialize;
use serde_json::Value;

use crate::chat::Result;
use crate::json::plain;
use crate::text::is_blank;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Control {
    /// One of the connection's provider's accounts, listed from `auth.json` when chosen.
    Account,
    BannedTokens,
    Boolean,
    ContextRows,
    Enum,
    Json,
    /// An account's login, logged into or out of from a list of what it can do.
    Login,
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

pub(super) trait Valued {
    type With<V>;

    fn key(&self) -> &'static str;

    fn with_value<V>(self, value: V) -> Self::With<V>;
}

/// `$part`s are every part besides `value`.
macro_rules! valued {
    ($field:ident { $($part:ident),+ $(,)? }) => {
        impl super::field::Valued for $field<()> {
            type With<V> = $field<V>;

            fn key(&self) -> &'static str {
                self.key
            }

            fn with_value<V>(self, value: V) -> $field<V> {
                $field {
                    $($part: self.$part,)+
                    value,
                }
            }
        }
    };
}
pub(super) use valued;

pub(super) type Grouped<F, V> = (Vec<Group>, Vec<<F as Valued>::With<V>>);

/// A group left without fields is left out.
pub(super) fn grouped<F: Valued, V>(
    spec: Spec<F>,
    keep: impl Fn(&F) -> bool,
    mut value: impl FnMut(&F) -> Result<V>,
) -> Result<Grouped<F, V>> {
    let mut groups = Vec::new();
    let mut valued = Vec::new();
    for (title, compact_size, fields) in spec {
        let kept: Vec<F> = fields.into_iter().filter(|field| keep(field)).collect();
        if kept.is_empty() {
            continue;
        }
        groups.push(Group {
            title,
            compact_size,
            keys: kept.iter().map(Valued::key).collect(),
        });
        for field in kept {
            let value = value(&field)?;
            valued.push(field.with_value(value));
        }
    }
    Ok((groups, valued))
}

pub(super) fn is_false(value: &bool) -> bool {
    !value
}

pub(super) fn secret_present(value: &Value) -> bool {
    value.as_str().is_some_and(|text| !is_blank(text))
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
