use serde_json::Value;
use strum::IntoStaticStr;

use crate::chat::Result;
use crate::config::Number;
use crate::config::registry::Field;
pub use crate::config::registry::{Control, LabeledOption};
use crate::json::plain;

#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoStaticStr)]
pub enum EntryAction {
    Edit,
    Duplicate,
    #[strum(serialize = "Move up")]
    MoveUp,
    #[strum(serialize = "Move down")]
    MoveDown,
    #[strum(serialize = "Move to book")]
    MoveToBook,
    #[strum(serialize = "Copy to book")]
    CopyToBook,
    #[strum(serialize = "Edit prefix")]
    EditPrefix,
    #[strum(serialize = "Edit text")]
    EditText,
    Delete,
    Remove,
}

impl EntryAction {
    pub fn label(self) -> &'static str {
        self.into()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListEntry {
    pub index: Option<usize>,
    pub checkbox: String,
    pub text: String,
    pub title: String,
    pub locked: bool,
    pub actions: Vec<EntryAction>,
}

impl ListEntry {
    pub(super) fn new(index: Option<usize>, text: String, title: String, actions: Vec<EntryAction>) -> ListEntry {
        ListEntry { index, checkbox: String::new(), text, title, locked: false, actions }
    }

    pub(super) fn checked(self, enabled: bool) -> ListEntry {
        ListEntry { checkbox: display(&Value::Bool(enabled), Control::Boolean, &[], &[]), ..self }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NamedOption<T> {
    pub value: T,
    pub name: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub title: &'static str,
    pub keys: Vec<&'static str>,
}

pub(super) type Spec<F> = Vec<(&'static str, Vec<F>)>;

pub(super) fn sections<F>(fields: &[Field], each: impl Fn(&Field) -> F) -> Spec<F> {
    (fields.chunk_by(|a, b| a.category == b.category))
        .filter_map(|group| Some((group.first()?.category?, group.iter().map(&each).collect())))
        .collect()
}

pub(super) fn step(field: &Field) -> Option<Number> {
    let step = if field.integer { Number::Integer(1) } else { Number::Real(0.01) };
    (field.control == Control::Number).then_some(step)
}

pub(super) trait Valued {
    type With<V>;

    fn key(&self) -> &'static str;

    fn with_value<V>(self, value: V) -> Self::With<V>;
}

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

pub(super) fn grouped<F: Valued, V>(
    spec: Spec<F>,
    keep: impl Fn(&F) -> bool,
    mut value: impl FnMut(&F) -> Result<V>,
) -> Result<Grouped<F, V>> {
    let mut groups = Vec::new();
    let mut valued = Vec::new();
    for (title, fields) in spec {
        let kept: Vec<F> = fields.into_iter().filter(|field| keep(field)).collect();
        if kept.is_empty() {
            continue;
        }
        groups.push(Group { title, keys: kept.iter().map(Valued::key).collect() });
        for field in kept {
            let value = value(&field)?;
            valued.push(field.with_value(value));
        }
    }
    Ok((groups, valued))
}

pub(super) const DEFAULT: &str = "Default";

const ALL_CHARACTERS: &str = "All characters";

pub(super) const ALL_GENERATION_TYPES: &str = "All";

pub fn tristate_options() -> [(Value, &'static str); 3] {
    [(Value::Null, DEFAULT), (Value::Bool(true), "Yes"), (Value::Bool(false), "No")]
}

fn counted(value: &Value, none: &str, one: &str, many: &str) -> String {
    match value.as_array().map_or(0, Vec::len) {
        0 => none.to_owned(),
        1 => format!("1 {one}"),
        count => format!("{count} {many}"),
    }
}

pub fn display(value: &Value, control: Control, options: &[LabeledOption], order: &[&str]) -> String {
    let labels = || -> Vec<&str> {
        let indices = value.as_array().into_iter().flatten();
        indices.filter_map(|index| order.get(usize::try_from(index.as_u64()?).ok()?)).copied().collect()
    };
    match (control, value) {
        (Control::Enum, _) if !options.is_empty() => options
            .iter()
            .find(|option| value.as_str() == Some(option.value.as_str()))
            .map_or_else(|| plain(value), |option| option.label.to_owned()),
        (Control::TextList, _) => counted(value, "None", "entry", "entries"),
        (Control::LoreBooks, _) => counted(value, "None", "book", "books"),
        (Control::RegexScripts, _) => counted(value, "None", "script", "scripts"),
        (Control::Tristate, _) => (tristate_options().into_iter())
            .find(|(option, _)| option == value)
            .map_or_else(|| plain(value), |(_, label)| label.to_owned()),
        (Control::Characters, _) => counted(value, ALL_CHARACTERS, "character", "characters"),
        (Control::Checkboxes, _) => {
            let listed = value.as_array().map_or(&[][..], Vec::as_slice);
            let checked =
                options.iter().filter(|option| listed.iter().any(|item| item.as_str() == Some(&option.value)));
            match checked.map(|option| option.label).collect::<Vec<_>>() {
                labels if labels.is_empty() => "None".to_owned(),
                labels => labels.join(", "),
            }
        }
        (Control::CheckboxList, Value::Array(entries)) => {
            let enabled = entries.iter().filter(|entry| entry["enabled"] == Value::Bool(true)).count();
            format!("{enabled} of {} enabled", entries.len())
        }
        (Control::Orderable, _) if !labels().is_empty() => labels().join(" > "),
        (Control::ModelProviderPicker, _) if value.as_array().is_none_or(Vec::is_empty) => "Any provider".to_owned(),
        (Control::Text, Value::String(text)) if !text.is_empty() => text.replace('\n', "↵"),
        _ => scalar(value),
    }
}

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
