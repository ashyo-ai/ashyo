//! Field specs, fields, and library values' display form.

use serde_json::Value;

use crate::chat::Result;
use crate::json::plain;
use crate::text::is_blank;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

/// A provider, a protocol, or a vocabulary entry.
#[derive(Debug, Clone, PartialEq)]
pub struct NamedOption<T> {
    pub value: T,
    pub name: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LabeledOption {
    pub value: &'static str,
    pub label: &'static str,
}

/// The size is the columns taken when shown compactly; the keys follow in field order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub title: &'static str,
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
        groups.push(Group { title, compact_size, keys: kept.iter().map(Valued::key).collect() });
        for field in kept {
            let value = value(&field)?;
            valued.push(field.with_value(value));
        }
    }
    Ok((groups, valued))
}

pub(super) fn secret_present(value: &Value) -> bool {
    value.as_str().is_some_and(|text| !is_blank(text))
}

/// The one text a row shows for a value of `control`, `order` naming an orderable's indices: an enum's
/// label, Yes/No, Saved key/No key, a text list's count, a text area's text, the context rows enabled,
/// an order's labels, `Any provider` for no model providers, `None` if empty, else JSON-ish text.
pub fn display(value: &Value, control: Control, options: &[LabeledOption], order: &[&str]) -> String {
    let labels = || -> Vec<&str> {
        let indices = value.as_array().into_iter().flatten();
        indices.filter_map(|index| order.get(usize::try_from(index.as_u64()?).ok()?)).copied().collect()
    };
    match (control, value) {
        (Control::Enum, _) if !options.is_empty() => options
            .iter()
            .find(|option| value.as_str() == Some(option.value))
            .map_or_else(|| plain(value), |option| option.label.to_owned()),
        (Control::Boolean, _) => if *value == Value::Bool(false) { "No" } else { "Yes" }.to_owned(),
        (Control::Secret, _) => if secret_present(value) { "Saved key" } else { "No key" }.to_owned(),
        (Control::TextList, _) => match value.as_array().map_or(0, Vec::len) {
            0 => "None".to_owned(),
            1 => "1 entry".to_owned(),
            count => format!("{count} entries"),
        },
        (Control::ContextRows, Value::Array(rows)) => {
            let enabled = rows.iter().filter(|row| row["enabled"] == Value::Bool(true)).count();
            format!("{enabled} of {} enabled", rows.len())
        }
        (Control::Orderable, _) if !labels().is_empty() => labels().join(" > "),
        (Control::ModelProviderPicker, _) if value.as_array().is_none_or(Vec::is_empty) => "Any provider".to_owned(),
        (Control::TextArea, Value::String(text)) if !text.is_empty() => text.clone(),
        _ => scalar(value),
    }
}

/// `None` if empty, a string JSON-escaped, a list's items joined by `, `.
fn scalar(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::Bool(flag) => if *flag { "Yes" } else { "No" }.to_owned(),
        Value::String(text) if text.is_empty() => "None".to_owned(),
        Value::String(_) => {
            let json = value.to_string();
            json[1..json.len() - 1].to_owned()
        }
        Value::Array(items) if items.is_empty() => "None".to_owned(),
        Value::Array(items) => items.iter().map(scalar).collect::<Vec<_>>().join(", "),
        other => other.to_string(),
    }
}
