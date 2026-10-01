//! Field specs, fields, and library values' display form.

use serde_json::Value;
use strum::IntoStaticStr;

use crate::chat::Result;
use crate::json::plain;
use crate::text::is_blank;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// One of the connection's provider's accounts, listed from `auth.json` when chosen.
    Account,
    BannedTokens,
    Boolean,
    /// A list of entries each with an `enabled` flag, its row followed by one sub-row per entry.
    CheckboxList,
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

/// What Tab offers on a checkbox list's entry, in the order it cycles them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoStaticStr)]
pub enum EntryAction {
    #[strum(serialize = "Move up")]
    MoveUp,
    #[strum(serialize = "Move down")]
    MoveDown,
    #[strum(serialize = "Edit prefix")]
    EditPrefix,
    #[strum(serialize = "Edit text")]
    EditText,
    Delete,
}

impl EntryAction {
    pub fn label(self) -> &'static str {
        self.into()
    }
}

/// One entry of a checkbox list as its sub-row shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListEntry {
    /// In the list; none for the blank last sub-row, whose Enter adds an entry.
    pub index: Option<usize>,
    pub enabled: bool,
    /// The flag as a checkbox, `[x]` or `[ ]`.
    pub checkbox: String,
    pub text: String,
    /// Whether its flag cannot be toggled.
    pub locked: bool,
    pub actions: Vec<EntryAction>,
}

impl ListEntry {
    pub(super) fn new(index: Option<usize>, enabled: bool, text: String, actions: Vec<EntryAction>) -> ListEntry {
        let checkbox = display(&Value::Bool(enabled), Control::Boolean, &[], &[]);
        ListEntry { index, enabled, checkbox, text, locked: false, actions }
    }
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
/// label, a checkbox, Saved key/No key, a text list's count, a checkbox list's entries enabled, an order's labels,
/// `Any provider` for no model providers, `None` if empty, a string as its text, else JSON-ish text.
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
        (Control::Boolean, _) => if *value == Value::Bool(false) { "[ ]" } else { "[x]" }.to_owned(),
        (Control::Secret, _) => if secret_present(value) { "Saved key" } else { "No key" }.to_owned(),
        (Control::TextList, _) => match value.as_array().map_or(0, Vec::len) {
            0 => "None".to_owned(),
            1 => "1 entry".to_owned(),
            count => format!("{count} entries"),
        },
        (Control::CheckboxList, Value::Array(entries)) => {
            let enabled = entries.iter().filter(|entry| entry["enabled"] == Value::Bool(true)).count();
            format!("{enabled} of {} enabled", entries.len())
        }
        (Control::Orderable, _) if !labels().is_empty() => labels().join(" > "),
        (Control::ModelProviderPicker, _) if value.as_array().is_none_or(Vec::is_empty) => "Any provider".to_owned(),
        _ => scalar(value),
    }
}

/// `None` if empty, a string as its text, a list's items joined by `, `.
fn scalar(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::Bool(flag) => if *flag { "[x]" } else { "[ ]" }.to_owned(),
        Value::String(text) if text.is_empty() => "None".to_owned(),
        Value::String(text) => text.clone(),
        Value::Array(items) if items.is_empty() => "None".to_owned(),
        Value::Array(items) => items.iter().map(scalar).collect::<Vec<_>>().join(", "),
        other => other.to_string(),
    }
}
