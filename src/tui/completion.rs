use ashyo::provider::Model;
use ashyo::runtime::HistoryEntry;
use jiff::Timestamp;

use super::commands::{COMMANDS, Command, Kind, RENAME, description, lookup};
use super::scroll::{drag_row, follow_row, moved};
use super::search::no_matches;

pub const LIMIT: usize = 10;

pub const MODEL_ROWS: usize = 100;

pub const LOADING_MODELS: &str = "Loading models...";

pub const CURRENT_MODEL: &str = " •";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice<V> {
    pub value: V,
    pub label: String,
    pub description: String,
    pub tail: String,
}

impl<V> Choice<V> {
    pub fn new(value: V, label: impl Into<String>) -> Choice<V> {
        Choice { value, label: label.into(), description: String::new(), tail: String::new() }
    }

    pub fn map<W>(self, value: impl FnOnce(V) -> W) -> Choice<W> {
        Choice { value: value(self.value), label: self.label, description: self.description, tail: self.tail }
    }
}

impl Choice<String> {
    pub fn model(model: &Model, current: &str) -> Choice<String> {
        let mark = if model.id == current { CURRENT_MODEL } else { "" };
        Choice {
            value: model.id.clone(),
            label: format!("{}{mark}", model.name),
            description: if model.name == model.id { String::new() } else { model.id.clone() },
            tail: (model.context_length).map(|length| format!("{length} context")).unwrap_or_default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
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
    pub command: Option<&'static Command>,
    pub prefix: String,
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
        Dock { source, rows, cursor: 0, offset: 0, command: None, prefix: String::new() }
    }

    pub fn history(entries: &[HistoryEntry], filter: &str, now: Timestamp) -> Option<Dock> {
        let filter = filter.to_lowercase();
        let rows: Vec<Choice<String>> = (entries.iter())
            .filter(|entry| entry.text.to_lowercase().contains(&filter))
            .map(|entry| Choice {
                tail: entry_age(entry.at, now),
                ..Choice::new(entry.text.clone(), history_line(&entry.text))
            })
            .collect();
        (!rows.is_empty()).then(|| Dock::open(Source::History, rows))
    }

    pub fn models(models: Vec<Model>, current: Option<String>, filter: &str) -> Dock {
        let filter = filter.trim().to_lowercase();
        let rows = (models.iter())
            .filter(|model| model.id.to_lowercase().contains(&filter) || model.name.to_lowercase().contains(&filter))
            .take(MODEL_ROWS)
            .map(|model| Choice::model(model, current.as_deref().unwrap_or_default()))
            .collect();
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
        let text = text.trim_start();
        if !text.starts_with('/') || text.contains('\n') {
            return None;
        }
        let parts: Vec<&str> = text.split(' ').collect();
        let (rows, command, prefix): (Vec<Choice<String>>, _, _) = if let [name] = parts[..] {
            let mut commands: Vec<&'static Command> = COMMANDS
                .iter()
                .filter(|command| command.name.starts_with(name))
                .filter(|command| !(temporary && command.name == RENAME))
                .collect();
            commands.sort_by_key(|command| command.name);
            let rows = commands
                .into_iter()
                .map(|command| Choice {
                    description: description(command, inspector).to_owned(),
                    ..Choice::new(command.name.to_owned(), &command.name[1..])
                })
                .collect();
            (rows, None, name)
        } else {
            let command = lookup(COMMANDS, parts[0])?;
            let prefix = parts[parts.len() - 1];
            let values: &[&str] = match command.kind {
                Kind::Values(values) if parts.len() == 2 => values,
                _ => &[],
            };
            let mut values = values.to_vec();
            values.sort_unstable();
            let rows = values
                .into_iter()
                .filter(|value| value.to_lowercase().contains(&prefix.to_lowercase()))
                .map(|value| Choice::new(value.to_owned(), value))
                .collect();
            (rows, Some(command), prefix)
        };
        (!rows.is_empty()).then(|| Dock { command, prefix: prefix.to_owned(), ..Dock::open(Source::Commands, rows) })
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

    pub fn untouched(&self) -> bool {
        self.command.is_some() && self.prefix.is_empty() && self.cursor == 0
    }

    pub fn accepted(&self) -> String {
        let row = &self.rows[self.cursor];
        match self.command {
            Some(command) => format!("{} {}", command.name, row.value),
            None => match lookup(COMMANDS, &row.value) {
                Some(command) if command.takes_argument() => format!("{} ", row.value),
                _ => row.value.clone(),
            },
        }
    }
}
