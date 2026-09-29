//! A field list as the settings and the library lay it out in their box: rows built from the
//! view specs, each a heading or a field with its label, value, and the note on it, and what
//! editing a field sets.

use ashyo::config::Kind;
use ashyo::view::{Control, LabeledOption, NamedOption, Number, SamplerField};
use ratatui::style::Color;
use serde::Serialize;
use serde_json::{Value, json};

/// Where an edited value goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// The chat's selection of an item of the kind; null selects none.
    Select(Kind),
    /// The chat's connection provider; null selects none.
    Provider,
    Protocol,
    /// A connection field the chat overrides.
    Connection(&'static str),
    /// A sampler the chat overrides.
    Sampler(&'static str),
    /// The banned tokens applied under every text-completions sampler preset.
    GlobalBans,
    /// The chat's override of the system prompt's content.
    SystemPrompt,
    /// The chat's override of a persona or character field.
    Participant(Kind, &'static str),
    /// A field of the config item of the kind with the name, saved through the library.
    Item(Kind, String, String),
    /// The library's item of the kind shown, by name.
    Shown(Kind),
    /// Whether the sampler group with the title is hidden for the chat.
    HiddenGroup(&'static str),
    /// The appearance preference with the key.
    Ui(&'static str),
}

/// A field as a row edits it: where its value goes, how, and the value it holds.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub target: Target,
    pub control: Control,
    pub value: Value,
    pub integer: bool,
    /// The values to choose from, each with its label.
    pub options: Vec<(Value, String)>,
}

impl Field {
    pub fn new(target: Target, control: Control, value: Value) -> Field {
        Field {
            target,
            control,
            value,
            integer: false,
            options: Vec::new(),
        }
    }

    /// The field choosing its value from `options`, each with its label.
    pub fn options(self, options: Vec<(Value, String)>) -> Field {
        Field { options, ..self }
    }

    /// The field taking only whole numbers, if `integer`.
    pub fn integer(self, integer: bool) -> Field {
        Field { integer, ..self }
    }

    /// Whether the value is chosen from its options rather than typed.
    pub fn picks(&self) -> bool {
        !self.options.is_empty() && self.control != Control::MultiSelect
    }

    /// The value as the editor starts with it: a string as itself, a list of strings one per
    /// line, nothing for null, a secret empty, and anything else as its JSON.
    pub fn text(&self) -> String {
        if self.control == Control::Secret {
            return String::new();
        }
        match &self.value {
            Value::Null => String::new(),
            Value::String(text) => text.clone(),
            Value::Array(items) if lines(self.control) => items
                .iter()
                .map(|item| match item {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                })
                .collect::<Vec<_>>()
                .join("\n"),
            other => serde_json::to_string_pretty(other).unwrap_or_default(),
        }
    }

    /// The value `text` edits the field to: a number, null when blank; the non-blank lines of a
    /// list; the JSON of a structured value; a string otherwise.
    pub fn parse(&self, text: &str) -> Result<Value, String> {
        match self.control {
            Control::Number => {
                let text = text.trim();
                if text.is_empty() {
                    return Ok(Value::Null);
                }
                let number = if self.integer {
                    text.parse::<i64>().ok().map(Value::from)
                } else {
                    text.parse::<f64>().ok().map(Value::from)
                };
                number.ok_or_else(|| format!("{text:?} is not a number."))
            }
            control if lines(control) => Ok(Value::from(
                text.lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .collect::<Vec<_>>(),
            )),
            Control::Json | Control::Orderable | Control::ContextRows => {
                serde_json::from_str(text).map_err(|error| format!("Invalid JSON: {error}."))
            }
            _ => Ok(Value::String(text.to_owned())),
        }
    }
}

/// Whether a value of `control` is a list of text edited one entry per line.
fn lines(control: Control) -> bool {
    matches!(
        control,
        Control::TextList
            | Control::BannedTokens
            | Control::MultiSelect
            | Control::ModelProviderPicker
    )
}

/// A row of a field list.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub label: String,
    /// The value as the row shows it; none for a heading.
    pub value: Option<String>,
    /// What the row notes beside the value: limits, the value inherited, an option list.
    pub note: Option<String>,
    /// Whether the chat overrides the value.
    pub overridden: bool,
    /// The kind of item whose actions the row offers.
    pub kind: Option<Kind>,
    pub field: Option<Field>,
    pub color: Option<Color>,
}

impl Row {
    pub fn heading(label: impl Into<String>) -> Row {
        Row {
            label: label.into(),
            value: None,
            note: None,
            overridden: false,
            kind: None,
            field: None,
            color: None,
        }
    }

    /// A row showing `value`, not edited.
    pub fn info(label: impl Into<String>, value: impl Into<String>) -> Row {
        Row {
            value: Some(value.into()),
            ..Row::heading(label)
        }
    }

    /// A row editing `field`, showing `value`.
    pub fn field(label: impl Into<String>, value: impl Into<String>, field: Field) -> Row {
        Row {
            field: Some(field),
            ..Row::info(label, value)
        }
    }

    pub fn note(self, note: impl Into<String>) -> Row {
        Row {
            note: Some(note.into()),
            ..self
        }
    }

    /// The row noted `note`, if there is one.
    pub fn note_if(self, note: Option<String>) -> Row {
        match note {
            Some(note) => self.note(note),
            None => self,
        }
    }

    pub fn kind(self, kind: Kind) -> Row {
        Row {
            kind: Some(kind),
            ..self
        }
    }

    pub fn overridden(self, overridden: bool) -> Row {
        Row { overridden, ..self }
    }

    pub fn color(self, color: Color) -> Row {
        Row {
            color: Some(color),
            ..self
        }
    }

    pub fn is_heading(&self) -> bool {
        self.value.is_none()
    }
}

/// `value` as a row shows it, in full: a string as itself, null as `None`, a list of strings one
/// per line, anything else as its JSON.
pub fn show(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::String(text) if text.is_empty() => "None".to_owned(),
        Value::String(text) => text.clone(),
        Value::Bool(true) => "Enabled".to_owned(),
        Value::Bool(false) => "Disabled".to_owned(),
        Value::Array(items) if items.is_empty() => "None".to_owned(),
        Value::Array(items) if items.iter().all(Value::is_string) => items
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    }
}

pub fn show_field(control: Control, value: &Value) -> String {
    let empty = value.as_array().is_none_or(Vec::is_empty);
    if control == Control::ModelProviderPicker && empty {
        return ANY_PROVIDER.to_owned();
    }
    show(value)
}

/// What an empty list of model providers routes to.
pub const ANY_PROVIDER: &str = "Any provider";

/// `text` cut to 80 characters, as a summary line shows a value.
pub fn truncate(text: &str) -> String {
    let flat = text.replace('\n', " ");
    match flat.char_indices().nth(80) {
        Some((end, _)) => format!("{}…", &flat[..end]),
        None => flat,
    }
}

/// A numeric field's limits and step, as `min 1 · max 100 · step 1`.
pub fn limits(min: Option<Number>, max: Option<Number>, step: Option<Number>) -> Option<String> {
    let parts: Vec<String> = [("min", min), ("max", max), ("step", step)]
        .into_iter()
        .filter_map(|(name, number)| number.map(|number| format!("{name} {number}")))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// Join the notes present with ` · `.
pub fn notes<const N: usize>(parts: [Option<String>; N]) -> Option<String> {
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// Options named by `labels`, each its own value.
pub fn named_options<'a>(labels: impl IntoIterator<Item = &'a str>) -> Vec<(Value, String)> {
    labels
        .into_iter()
        .map(|label| (Value::from(label), label.to_owned()))
        .collect()
}

/// An option of a view's enum field, as a field's value and its label.
pub trait Choice {
    fn choice(&self) -> (Value, String);
}

impl<T: Serialize> Choice for NamedOption<T> {
    fn choice(&self) -> (Value, String) {
        (json!(self.value), self.name.to_owned())
    }
}

impl Choice for LabeledOption {
    fn choice(&self) -> (Value, String) {
        (json!(self.value), self.label.to_owned())
    }
}

/// The `options` of a view's enum field as a field's options.
pub fn choices<'a, C: Choice + 'a>(
    options: impl IntoIterator<Item = &'a C>,
) -> Vec<(Value, String)> {
    options.into_iter().map(Choice::choice).collect()
}

/// A sampler field's options, led by `Unset` when it is nullable; none when it has none.
pub fn sampler_options<V>(field: &SamplerField<V>) -> Vec<(Value, String)> {
    if field.options.is_empty() {
        return Vec::new();
    }
    let unset = field.nullable.then(|| (Value::Null, "Unset".to_owned()));
    unset
        .into_iter()
        .chain(named_options(field.options.iter().copied()))
        .collect()
}

/// The row after `cursor` in `direction` that is not a heading, if any.
pub fn step(rows: &[Row], cursor: usize, forward: bool) -> usize {
    let found = if forward {
        (cursor + 1..rows.len()).find(|&index| !rows[index].is_heading())
    } else {
        (0..cursor).rev().find(|&index| !rows[index].is_heading())
    };
    found.unwrap_or(cursor)
}

/// The first row that is not a heading, or 0.
pub fn first(rows: &[Row]) -> usize {
    rows.iter().position(|row| !row.is_heading()).unwrap_or(0)
}
