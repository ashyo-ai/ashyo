use ashyo::provider::{Model, Price};
use ratatui::text::{Line, Span};

use super::commands::{COMMANDS, Command, RENAME, description, lookup};
use super::format::{truncate, width};
use super::scroll::{drag_row, follow_row, moved};
use super::search::no_matches;
use super::theme::{P, fg};

pub const LIMIT: usize = 10;

pub const MODEL_ROWS: usize = 100;

pub const LOADING_MODELS: &str = "Loading models…";

pub const CURRENT_MODEL: &str = " •";

const NAME_FLOOR: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice<V> {
    pub value: V,
    pub label: String,
    pub description: String,
    pub tail: Vec<String>,
}

impl<V> Choice<V> {
    pub fn new(value: V, label: impl Into<String>) -> Choice<V> {
        Choice { value, label: label.into(), description: String::new(), tail: Vec::new() }
    }

    pub fn map<W>(self, value: impl FnOnce(V) -> W) -> Choice<W> {
        Choice { value: value(self.value), label: self.label, description: self.description, tail: self.tail }
    }

    pub fn tail_within(&self, columns: usize) -> String {
        let whole = self.tail.join("  ");
        let fits = width(&whole) + 2 + NAME_FLOOR <= columns;
        let tail = if fits { whole } else { self.tail.first().cloned().unwrap_or_default() };
        tail.trim_start().to_owned()
    }

    pub fn line(&self, columns: usize) -> Line<'static> {
        let text = self.tail_within(columns);
        let tail = width(&text);
        let room = columns.saturating_sub(if tail > 0 { tail + 2 } else { 0 });
        let label = truncate(&self.label, room);
        let mut taken = width(&label);
        let mut spans = vec![Span::raw(label)];
        if !self.description.is_empty() && room > taken + 2 {
            let description = truncate(&self.description, room - taken - 2);
            taken += 2 + width(&description);
            spans.push(Span::raw("  "));
            spans.push(Span::styled(description, fg(P.muted)));
        }
        if tail > 0 && columns >= taken + tail {
            spans.push(Span::raw(" ".repeat(columns - taken - tail)));
            spans.push(Span::styled(text, fg(P.muted)));
        }
        Line::from(spans)
    }
}

fn price(model: &Model) -> String {
    let dollars = |per_token: f64| {
        let text = format!("{:.6}", per_token * 1e6);
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    };
    match model.price {
        None => String::new(),
        Some(Price { input: 0.0, output: 0.0 }) => "free".to_owned(),
        Some(Price { input, output }) => format!("${}/${} per M", dollars(input), dollars(output)),
    }
}

fn context(model: &Model) -> String {
    (model.context_length).map(|length| format!("{length} context")).unwrap_or_default()
}

impl Choice<String> {
    pub fn models<'a>(models: impl IntoIterator<Item = &'a Model>, current: &str) -> Vec<Choice<String>> {
        let models: Vec<&Model> = models.into_iter().collect();
        let widest = |cell: fn(&Model) -> String| models.iter().map(|model| cell(model).len()).max().unwrap_or(0);
        let (prices, contexts) = (widest(price), widest(context));
        (models.iter())
            .map(|model| Choice {
                value: model.id.clone(),
                label: format!("{}{}", model.name, if model.id == current { CURRENT_MODEL } else { "" }),
                description: if model.name == model.id { String::new() } else { model.id.clone() },
                tail: [(prices, price(model)), (contexts, context(model))]
                    .into_iter()
                    .filter(|(column, _)| *column > 0)
                    .map(|(column, cell)| format!("{cell:>column$}"))
                    .collect(),
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    Commands,
    Models(Vec<Model>, Option<String>),
    Loading(u64),
}

#[derive(Debug, Clone)]
pub struct Dock {
    pub source: Source,
    pub rows: Vec<Choice<String>>,
    pub cursor: usize,
    pub offset: usize,
}

pub fn no_models(typed: &str) -> String {
    if typed.trim().is_empty() { "No models.".to_owned() } else { no_matches(typed) }
}

impl Dock {
    fn open(source: Source, rows: Vec<Choice<String>>) -> Dock {
        Dock { source, rows, cursor: 0, offset: 0 }
    }

    pub fn models(models: Vec<Model>, current: Option<String>, filter: &str) -> Dock {
        let filter = filter.trim().to_lowercase();
        let matching = (models.iter())
            .filter(|model| model.id.to_lowercase().contains(&filter) || model.name.to_lowercase().contains(&filter))
            .take(MODEL_ROWS);
        let rows = Choice::models(matching, current.as_deref().unwrap_or_default());
        Dock::open(Source::Models(models, current), rows)
    }

    pub fn loading(request: u64) -> Dock {
        Dock::open(Source::Loading(request), Vec::new())
    }

    pub fn awaits(&self, request: u64) -> bool {
        self.source == Source::Loading(request)
    }

    pub fn height(&self) -> usize {
        self.rows.len().max(1)
    }

    pub fn is_models(&self) -> bool {
        matches!(self.source, Source::Models(..) | Source::Loading(..))
    }

    pub fn derive(text: &str, temporary: bool, inspector: bool) -> Option<Dock> {
        let name = text.trim_start();
        if !name.starts_with('/') || name.contains(['\n', ' ']) {
            return None;
        }
        let mut commands: Vec<&'static Command> = COMMANDS
            .iter()
            .filter(|command| command.name.starts_with(name))
            .filter(|command| !(temporary && command.name == RENAME))
            .collect();
        commands.sort_by_key(|command| command.name);
        let rows: Vec<Choice<String>> = commands
            .into_iter()
            .map(|command| Choice {
                description: description(command, inspector).to_owned(),
                ..Choice::new(command.name.to_owned(), &command.name[1..])
            })
            .collect();
        (!rows.is_empty()).then(|| Dock::open(Source::Commands, rows))
    }

    pub fn step(&mut self, delta: isize, visible: usize) {
        if self.rows.is_empty() {
            return;
        }
        self.cursor = self.cursor.saturating_add_signed(delta).min(self.rows.len() - 1);
        self.offset = follow_row(self.offset, self.cursor, visible, self.rows.len());
    }

    pub fn scroll(&mut self, rows: isize, visible: usize) {
        if self.rows.is_empty() {
            return;
        }
        self.offset = moved(self.offset, rows, visible, self.rows.len());
        self.cursor = drag_row(self.cursor, self.offset, visible, self.rows.len());
    }

    pub fn accepted(&self) -> String {
        let row = &self.rows[self.cursor];
        match lookup(COMMANDS, &row.value) {
            Some(command) if command.takes_argument() => format!("{} ", row.value),
            _ => row.value.clone(),
        }
    }
}
