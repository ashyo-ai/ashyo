//! A field list as the settings box and the library lay it out: rows built from the view specs,
//! each a heading or a field with its label, value, and the note on it, and what editing a field
//! sets.

use ashyo::config::Kind;
use ashyo::view::{Control, Number};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use serde_json::Value;

use super::theme::P;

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
    /// The kind of item whose preset actions the row offers.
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

    /// The row as lines: a heading bold; a field's label, its value, and its note dimmed under
    /// it, an overridden value marked `*` and highlighted; `selected` reversed.
    pub fn lines(&self, selected: bool) -> Vec<Line<'_>> {
        let style = if selected {
            Style::new().add_modifier(Modifier::REVERSED)
        } else {
            Style::new()
        };
        let Some(value) = &self.value else {
            return vec![Line::from(Span::styled(self.label.as_str(), style.bold()))];
        };
        let marker = if self.overridden { "* " } else { "  " };
        let value_style = if self.overridden {
            Style::new().fg(P.warning)
        } else {
            Style::new()
        };
        let mut first = value.lines();
        let mut lines = vec![Line::from(vec![
            Span::styled(format!("{marker}{}: ", self.label), style),
            Span::styled(first.next().unwrap_or_default().to_owned(), value_style),
        ])];
        lines.extend(first.map(|line| Line::from(format!("    {line}")).style(value_style)));
        if let Some(note) = &self.note {
            lines.push(Line::from(format!("    {note}")).fg(P.muted));
        }
        lines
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

/// The note of a model-provider field: `m` adds a listed provider, the typed edit reorders and
/// removes them.
pub const MODEL_PROVIDER_HINT: &str = "m Add provider · Enter edits one per line";

/// What the key picking a value for `field` from its connection's provider asks for: a model
/// for a model field, a provider to add for a model-provider field; nothing for another field.
pub fn pick(field: &Field) -> super::app::Command {
    use super::app::{Action, Command};
    match field.control {
        Control::ModelPicker => Command::Do(Action::PickModel(field.target.clone())),
        Control::ModelProviderPicker => Command::Do(Action::PickModelProvider(field.clone())),
        _ => Command::None,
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

/// Draw `rows` in `area` inside `block`, `cursor`'s row selected and scrolled into view.
pub fn render_rows(
    frame: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    rows: &[Row],
    cursor: Option<usize>,
    block: ratatui::widgets::Block,
) {
    let entries = (rows.iter().enumerate())
        .map(|(index, row)| row.lines(cursor == Some(index)))
        .collect();
    render_entries(frame, area, entries, cursor, block);
}

/// Draw `entries`, each some lines, in `area` inside `block`, scrolled so that `cursor`'s entry
/// is in view.
pub fn render_entries(
    frame: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    entries: Vec<Vec<Line>>,
    cursor: Option<usize>,
    block: ratatui::widgets::Block,
) {
    let height = block.inner(area).height as usize;
    let mut lines = Vec::new();
    let mut selected = (0, 0);
    for (index, entry) in entries.into_iter().enumerate() {
        let start = lines.len();
        lines.extend(entry);
        if cursor == Some(index) {
            selected = (start, lines.len());
        }
    }
    let (start, end) = selected;
    let scroll = if end - start > height {
        start
    } else {
        end.saturating_sub(height).min(start)
    };
    frame.render_widget(
        ratatui::widgets::Paragraph::new(lines)
            .block(block)
            .scroll((scroll as u16, 0)),
        area,
    );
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

/// What the key editing `field` asks for: a boolean flips, a value with options is picked, and
/// anything else is typed.
pub fn edit(label: &str, field: &Field) -> super::app::Command {
    use super::app::{Action, Command, Modal, Submit};
    if field.control == Control::Boolean {
        let flipped = !field.value.as_bool().unwrap_or(false);
        return Command::Do(Action::Set(field.target.clone(), Value::Bool(flipped)));
    }
    if field.picks() {
        let mut modal = Modal::pick(label, field.options.clone(), field.target.clone());
        if let Modal::Pick { cursor, .. } = &mut modal {
            *cursor = (field.options.iter())
                .position(|(value, _)| *value == field.value)
                .unwrap_or(0);
        }
        return Command::Modal(modal);
    }
    Command::Modal(Modal::prompt(
        label,
        field.text(),
        Submit::Field(field.clone()),
    ))
}
