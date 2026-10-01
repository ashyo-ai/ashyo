use ashyo::config::{Kind, ProviderKey};
use ashyo::view::{Control, LabeledOption, ListEntry, NamedOption, Number, SamplerField};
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
    /// The credential of the provider's account with the name, saved to `auth.json`.
    Credential(ProviderKey, String),
    /// The login of the provider's account with the name, whose list logs it in or out.
    Login(ProviderKey, String),
}

/// A field as a row edits it: where its value goes, how, and the value it holds.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub target: Target,
    pub control: Control,
    pub value: Value,
    pub integer: bool,
    /// Whether an integer's edit takes a leading `-`: its minimum is below zero.
    pub signed: bool,
    pub options: Vec<(Value, String)>,
}

impl Field {
    pub fn new(target: Target, control: Control, value: Value) -> Field {
        Field { target, control, value, integer: false, signed: false, options: Vec::new() }
    }

    pub fn options(self, options: Vec<(Value, String)>) -> Field {
        Field { options, ..self }
    }

    /// Signed unless `min` is zero or above.
    pub fn integer(self, integer: bool, min: Option<Number>) -> Field {
        let signed = integer && min.is_none_or(Number::is_negative);
        Field { integer, signed, ..self }
    }

    /// Whether `c` typed at byte `at`, before `after`, registers: in an integer only a digit, not
    /// before its sign, and a sign when signed, leading, and the only one; anything elsewhere.
    pub fn admits(&self, c: char, at: usize, after: &str) -> bool {
        if !(self.integer && self.control == Control::Number) {
            return true;
        }
        let before_sign = at == 0 && after.starts_with('-');
        match c {
            '0'..='9' => !before_sign,
            '-' => self.signed && at == 0 && !before_sign,
            _ => false,
        }
    }

    /// Whether a paste lands in its edit: a textual field's, not a number's.
    pub fn pastes(&self) -> bool {
        self.control != Control::Number
    }

    /// Whether the value is chosen from its options rather than typed.
    pub fn picks(&self) -> bool {
        !self.options.is_empty() && self.control != Control::MultiSelect
    }

    /// A list of strings one per line, null as nothing, a secret empty, anything else as JSON.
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

    /// A number (null when blank), a list's non-blank lines, structured JSON, else a string.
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
            control if lines(control) => {
                Ok(Value::from(text.lines().map(str::trim).filter(|line| !line.is_empty()).collect::<Vec<_>>()))
            }
            Control::Json | Control::Orderable => {
                serde_json::from_str(text).map_err(|error| format!("Invalid JSON: {error}."))
            }
            _ => Ok(Value::String(text.to_owned())),
        }
    }
}

/// Whether a value of `control` is a list of text edited one entry per line.
fn lines(control: Control) -> bool {
    matches!(control, Control::TextList | Control::BannedTokens | Control::MultiSelect | Control::ModelProviderPicker)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub label: String,
    /// The value as the row shows it; none for a heading.
    pub value: Option<String>,
    /// What the row notes beside the value: limits, the value inherited, an option list.
    pub note: Option<String>,
    pub overridden: bool,
    /// The kind of item whose actions the row offers.
    pub kind: Option<Kind>,
    pub field: Option<Field>,
    /// The value's role, such as a status's, or a heading's; none for the text's or bold.
    pub color: Option<Color>,
    /// The entry of its field's checkbox list the sub-row shows; none for any other row.
    pub entry: Option<ListEntry>,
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
            entry: None,
        }
    }

    /// A row showing `value`, not edited.
    pub fn info(label: impl Into<String>, value: impl Into<String>) -> Row {
        Row { value: Some(value.into()), ..Row::heading(label) }
    }

    pub fn field(label: impl Into<String>, value: impl Into<String>, field: Field) -> Row {
        Row { field: Some(field), ..Row::info(label, value) }
    }

    pub fn note(self, note: impl Into<String>) -> Row {
        Row { note: Some(note.into()), ..self }
    }

    pub fn note_if(self, note: Option<String>) -> Row {
        match note {
            Some(note) => self.note(note),
            None => self,
        }
    }

    pub fn kind(self, kind: Kind) -> Row {
        Row { kind: Some(kind), ..self }
    }

    pub fn overridden(self, overridden: bool) -> Row {
        Row { overridden, ..self }
    }

    pub fn color(self, color: Color) -> Row {
        Row { color: Some(color), ..self }
    }

    pub fn is_heading(&self) -> bool {
        self.value.is_none()
    }

    /// The row, then one sub-row per entry of its checkbox list, each with the row's field.
    pub fn with_entries(self, entries: &[ListEntry]) -> Vec<Row> {
        let sub = |entry: &ListEntry| Row { value: Some(String::new()), entry: Some(entry.clone()), ..self.clone() };
        let subs: Vec<Row> = entries.iter().map(sub).collect();
        [vec![self], subs].concat()
    }
}

/// A tab's rows under their heading, if any, as the board lays them out.
#[derive(Debug, Clone)]
pub struct Section {
    pub heading: Option<String>,
    pub rows: Vec<Row>,
}

impl Section {
    pub fn new(heading: impl Into<String>, rows: Vec<Row>) -> Section {
        Section { heading: Some(heading.into()), rows }
    }

    /// Rows in the heading column.
    pub fn top(rows: Vec<Row>) -> Section {
        Section { heading: None, rows }
    }
}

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

pub fn notes<const N: usize>(parts: [Option<String>; N]) -> Option<String> {
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// Options named by `labels`, each its own value.
pub fn named_options<'a>(labels: impl IntoIterator<Item = &'a str>) -> Vec<(Value, String)> {
    labels.into_iter().map(|label| (Value::from(label), label.to_owned())).collect()
}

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

pub fn choices<'a, C: Choice + 'a>(options: impl IntoIterator<Item = &'a C>) -> Vec<(Value, String)> {
    options.into_iter().map(Choice::choice).collect()
}

/// Led by `Unset` when the field is nullable.
pub fn sampler_options<V>(field: &SamplerField<V>) -> Vec<(Value, String)> {
    if field.options.is_empty() {
        return Vec::new();
    }
    let unset = field.nullable.then(|| (Value::Null, "Unset".to_owned()));
    unset.into_iter().chain(named_options(field.options.iter().copied())).collect()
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
