use std::ops::Deref;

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

crate::labels!(EntryAction);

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

#[derive(Debug, Clone, PartialEq)]
pub struct ChatValue {
    pub value: Value,
    pub display: String,
    pub base_display: String,
    pub overridden: bool,
}

#[derive(Debug, Clone)]
pub struct ViewField<V, X = ()> {
    pub(super) field: Field,
    pub label: String,
    pub step: Option<Number>,
    pub options: Vec<LabeledOption>,
    pub extra: X,
    pub value: V,
}

impl<X> ViewField<(), X> {
    pub(super) fn new(field: &Field, extra: X) -> Self {
        let step = if field.integer { Number::Integer(1) } else { Number::Real(0.01) };
        let step = (field.control == Control::Number).then_some(step);
        ViewField { field: *field, label: field.label(), step, options: field.options(), extra, value: () }
    }

    pub(super) fn with<V>(self, value: V) -> ViewField<V, X> {
        let ViewField { field, label, step, options, extra, value: () } = self;
        ViewField { field, label, step, options, extra, value }
    }
}

impl<V, X> Deref for ViewField<V, X> {
    type Target = Field;

    fn deref(&self) -> &Field {
        &self.field
    }
}

impl<V: PartialEq, X: PartialEq> PartialEq for ViewField<V, X> {
    fn eq(&self, other: &Self) -> bool {
        let field = |f: &Field| (f.key, f.description, f.control, f.min, f.max, f.nullable, f.integer);
        field(&self.field) == field(&other.field)
            && (&self.label, self.step, &self.options, &self.extra, &self.value)
                == (&other.label, other.step, &other.options, &other.extra, &other.value)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Group<V, X = ()> {
    pub title: &'static str,
    pub fields: Vec<ViewField<V, X>>,
}

pub fn ungrouped<V, X>(groups: &[Group<V, X>]) -> impl Iterator<Item = &ViewField<V, X>> {
    groups.iter().flat_map(|group| &group.fields)
}

pub(super) fn grouped<V, X>(
    fields: &[Field],
    view: impl Fn(&Field) -> Option<ViewField<(), X>>,
    mut value: impl FnMut(&ViewField<(), X>) -> Result<V>,
) -> Result<Vec<Group<V, X>>> {
    let mut groups = Vec::new();
    for chunk in fields.chunk_by(|a, b| a.category == b.category) {
        let Some(title) = chunk[0].category else {
            continue;
        };
        let views = chunk.iter().filter_map(&view);
        let fields = views.map(|field| value(&field).map(|value| field.with(value))).collect::<Result<Vec<_>>>()?;
        if !fields.is_empty() {
            groups.push(Group { title, fields });
        }
    }
    Ok(groups)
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
