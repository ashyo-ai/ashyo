use ashyo::config::{Kind, ProviderKey, join_keys, split_keys};
use ashyo::view::{Control, LabeledOption, ListEntry, NamedOption, Number, SamplerField, UNSET, ViewField};
use ratatui::style::Color;
use serde::Serialize;
use serde_json::{Value, json};

use super::app::Action;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Select(Kind),
    Provider,
    Protocol,
    Connection(&'static str),
    Sampler(&'static str),
    GlobalBans,
    SystemPrompt,
    Participant(Kind, &'static str),
    Item(Kind, String, String),
    LoreEntry(String, usize, &'static str),
    LoreBooks,
    LoreSetting(&'static str),
    Shown(Kind),
    Ui(&'static str),
    Credential(ProviderKey, String),
    Login(ProviderKey, String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub target: Target,
    pub control: Control,
    pub value: Value,
    pub integer: bool,
    pub signed: bool,
    pub min: Option<Number>,
    pub max: Option<Number>,
    pub step: Option<Number>,
    pub options: Vec<(Value, String)>,
}

impl Field {
    pub fn new(target: Target, control: Control, value: Value) -> Field {
        Field {
            target,
            control,
            value,
            integer: false,
            signed: false,
            min: None,
            max: None,
            step: None,
            options: Vec::new(),
        }
    }

    pub fn options(self, options: Vec<(Value, String)>) -> Field {
        Field { options, ..self }
    }

    pub fn integer(self, integer: bool, min: Option<Number>, max: Option<Number>, step: Option<Number>) -> Field {
        let signed = integer && min.is_none_or(Number::is_negative);
        Field { integer, signed, min, max, step, ..self }
    }

    pub fn stepped(&self, text: &str, up: bool) -> Option<String> {
        let step = self.step?;
        let Ok(Value::Number(number)) = self.parse(text) else {
            return None;
        };
        let (min, max) = (self.min.map(Number::as_f64), self.max.map(Number::as_f64));
        if let (Number::Integer(step), Some(value)) = (step, number.as_i64()) {
            let next = if up {
                value.div_euclid(step).saturating_add(1).saturating_mul(step)
            } else {
                value.saturating_add(step - 1).div_euclid(step).saturating_sub(1).saturating_mul(step)
            };
            let next = min.map_or(next, |min| next.max(min as i64));
            return Some(max.map_or(next, |max| next.min(max as i64)).to_string());
        }
        let (step, value) = (step.as_f64(), number.as_f64()?);
        let grid = value / step;
        let on = (grid - grid.round()).abs() < 1e-9;
        let next = match (up, on) {
            (true, true) => grid.round() + 1.0,
            (true, false) => grid.ceil(),
            (false, true) => grid.round() - 1.0,
            (false, false) => grid.floor(),
        } * step;
        let next = min.map_or(next, |min| next.max(min));
        let next = max.map_or(next, |max| next.min(max)) + 0.0;
        let places = step.to_string().split_once('.').map_or(0, |(_, places)| places.len());
        Some(format!("{next:.places$}"))
    }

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

    pub fn pastes(&self) -> bool {
        self.control != Control::Number
    }

    pub fn picks(&self) -> bool {
        !self.options.is_empty() && self.control != Control::MultiSelect
    }

    pub fn text(&self) -> String {
        if self.control == Control::Secret {
            return String::new();
        }
        match &self.value {
            Value::Null => String::new(),
            Value::String(text) => text.clone(),
            Value::Array(keys) if self.control == Control::Keys => join_keys(keys.iter().filter_map(Value::as_str)),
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
            Control::Keys => Ok(Value::from(split_keys(text))),
            Control::Json if text.trim().is_empty() => Ok(Value::Null),
            Control::Json | Control::Orderable => {
                serde_json::from_str(text).map_err(|error| format!("Invalid JSON: {error}."))
            }
            _ => Ok(Value::String(text.to_owned())),
        }
    }
}

fn lines(control: Control) -> bool {
    matches!(control, Control::BannedTokens | Control::MultiSelect | Control::ModelProviderPicker)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub label: String,
    pub value: Option<String>,
    pub note: Option<String>,
    pub overridden: bool,
    pub kind: Option<Kind>,
    pub field: Option<Field>,
    pub color: Option<Color>,
    pub entry: Option<ListEntry>,
    pub runs: Option<Action>,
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
            runs: None,
        }
    }

    pub fn info(label: impl Into<String>, value: impl Into<String>) -> Row {
        Row { value: Some(value.into()), ..Row::heading(label) }
    }

    pub fn field(label: impl Into<String>, value: impl Into<String>, field: Field) -> Row {
        Row { field: Some(field), ..Row::info(label, value) }
    }

    pub fn of<V, X>(
        target: Target,
        field: &ViewField<V, X>,
        value: &Value,
        display: &str,
        options: Vec<(Value, String)>,
    ) -> Row {
        let edit = Field::new(target, field.control, value.clone()).options(options);
        Row::field(field.label.clone(), display, edit.integer(field.integer, field.min, field.max, field.step))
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

    pub fn runs(self, action: Option<Action>) -> Row {
        Row { runs: action, ..self }
    }

    pub fn is_heading(&self) -> bool {
        self.value.is_none()
    }

    pub fn with_entries(mut self, entries: &[ListEntry]) -> Vec<Row> {
        let field = self.field.take();
        let sub = |entry: &ListEntry| Row { value: Some(String::new()), entry: Some(entry.clone()), ..self.clone() };
        let subs: Vec<Row> = entries.iter().map(sub).collect();
        [vec![Row { field, ..self }], subs].concat()
    }
}

#[derive(Debug, Clone)]
pub struct Section {
    pub heading: Option<String>,
    pub rows: Vec<Row>,
}

impl Section {
    pub fn new(heading: impl Into<String>, rows: Vec<Row>) -> Section {
        Section { heading: Some(heading.into()), rows }
    }

    pub fn top(rows: Vec<Row>) -> Section {
        Section { heading: None, rows }
    }
}

pub fn truncate(text: &str) -> String {
    let flat = text.replace('\n', " ");
    let cut = super::format::clusters(&flat).nth(80).map(|(cluster, _)| cluster.start);
    match cut {
        Some(end) => format!("{}…", &flat[..end]),
        None => flat,
    }
}

pub fn limits<V, X>(field: &ViewField<V, X>) -> Option<String> {
    let parts: Vec<String> = [("min", field.min), ("max", field.max), ("step", field.step)]
        .into_iter()
        .filter_map(|(name, number)| number.map(|number| format!("{name} {number}")))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

pub fn notes<const N: usize>(parts: [Option<String>; N]) -> Option<String> {
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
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

pub fn sampler_options<V>(field: &SamplerField<V>) -> Vec<(Value, String)> {
    let unset = (field.nullable && !field.options.is_empty()).then(|| (Value::Null, UNSET.to_owned()));
    unset.into_iter().chain(choices(&field.options)).collect()
}

pub fn step(rows: &[Row], cursor: usize, forward: bool) -> usize {
    let found = if forward {
        (cursor + 1..rows.len()).find(|&index| !rows[index].is_heading())
    } else {
        (0..cursor).rev().find(|&index| !rows[index].is_heading())
    };
    found.unwrap_or(cursor)
}

pub fn first(rows: &[Row]) -> usize {
    rows.iter().position(|row| !row.is_heading()).unwrap_or(0)
}
