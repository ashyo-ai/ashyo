use ashyo::chat::Input;
use ashyo::provider::{Model, Price};
use jiff::Timestamp;

use super::commands::{COMMANDS, Command, RENAME, description, lookup};
use super::format::width;
use super::scroll::{drag_row, follow_row, moved};
use super::search::no_matches;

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
    History,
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

fn history_line(text: &str) -> String {
    text.replace("\r\n", " ").replace(['\n', '\r'], " ")
}

pub fn entry_age(at: Timestamp, now: Timestamp) -> String {
    let seconds = now.duration_since(at).as_secs();
    let (minute, hour, day) = (60, 3600, 86_400);
    let year = 365 * day;
    match seconds {
        ..10 => "now".to_owned(),
        10..60 => format!("{seconds}s"),
        _ if seconds < hour => format!("{}m", seconds / minute),
        _ if seconds < day => format!("{}h", seconds / hour),
        _ if seconds < year => format!("{}d", seconds / day),
        _ => format!("{}y", seconds / year),
    }
}

impl Dock {
    fn open(source: Source, rows: Vec<Choice<String>>) -> Dock {
        Dock { source, rows, cursor: 0, offset: 0 }
    }

    pub fn history(inputs: &[Input], filter: &str, now: Timestamp) -> Option<Dock> {
        let filter = filter.to_lowercase();
        let rows: Vec<Choice<String>> = (inputs.iter())
            .filter(|input| input.text.to_lowercase().contains(&filter))
            .map(|input| Choice {
                tail: vec![entry_age(input.at.jiff(), now)],
                ..Choice::new(input.text.clone(), history_line(&input.text))
            })
            .collect();
        (!rows.is_empty()).then(|| Dock::open(Source::History, rows))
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

    pub fn is_history(&self) -> bool {
        self.source == Source::History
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
