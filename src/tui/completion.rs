//! The dock above the composer: commands, history, and models; the composer is its filter.

use ashyo::provider::Model;
use ashyo::runtime::HistoryEntry;
use jiff::Timestamp;

use super::commands::{COMMANDS, Command, Kind, RENAME, description, lookup};
use super::scroll::{drag_row, follow_row, moved};

/// The most rows a command or history dock shows.
pub const LIMIT: usize = 10;

/// The most rows the model dock shows.
pub const MODEL_ROWS: usize = 100;

pub const NO_MODELS: &str = "no model matches";

pub const LOADING_MODELS: &str = "Loading models...";

/// Marks the current model.
pub const CURRENT_MODEL: &str = " •";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub value: String,
    pub label: String,
    pub description: String,
    pub tail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Commands,
    History,
    /// The listing, and the model the chat has.
    Models(Vec<Model>, Option<String>),
    /// Waits for the listing the runtime numbered so; also holds the model the chat has.
    Loading(u64, Option<String>),
}

/// `command` is none while its name is being offered, rather than its argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dock {
    pub source: Source,
    pub rows: Vec<Row>,
    pub cursor: usize,
    pub offset: usize,
    pub command: Option<&'static Command>,
    pub prefix: String,
}

fn history_line(text: &str) -> String {
    text.replace("\r\n", " ").replace(['\n', '\r'], " ")
}

/// Coarsest unit that still says something, for an entry's age: `42s`, `3m`, `2y`.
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
    fn open(source: Source, rows: Vec<Row>) -> Dock {
        Dock {
            source,
            rows,
            cursor: 0,
            offset: 0,
            command: None,
            prefix: String::new(),
        }
    }

    /// Case-insensitive; none when nothing matches.
    pub fn history(entries: &[HistoryEntry], filter: &str, now: Timestamp) -> Option<Dock> {
        let filter = filter.to_lowercase();
        let rows: Vec<Row> = (entries.iter())
            .filter(|entry| entry.text.to_lowercase().contains(&filter))
            .map(|entry| Row {
                value: entry.text.clone(),
                label: history_line(&entry.text),
                description: String::new(),
                tail: entry_age(entry.at, now),
            })
            .collect();
        (!rows.is_empty()).then(|| Dock::open(Source::History, rows))
    }

    /// Matches id or name case-insensitively, at most [`MODEL_ROWS`]; stays up with no row.
    pub fn models(models: Vec<Model>, current: Option<String>, filter: &str) -> Dock {
        let filter = filter.trim().to_lowercase();
        let rows = (models.iter())
            .filter(|model| {
                model.id.to_lowercase().contains(&filter)
                    || model.name.to_lowercase().contains(&filter)
            })
            .take(MODEL_ROWS)
            .map(|model| {
                let mark = if current.as_ref() == Some(&model.id) {
                    CURRENT_MODEL
                } else {
                    ""
                };
                Row {
                    value: model.id.clone(),
                    label: format!("{}{mark}", model.name),
                    description: model.id.clone(),
                    tail: (model.context_length)
                        .map(|length| format!("{length} context"))
                        .unwrap_or_default(),
                }
            })
            .collect();
        Dock::open(Source::Models(models, current), rows)
    }

    /// No row; the loading row is drawn in their place.
    pub fn loading(request: u64, current: Option<String>) -> Dock {
        Dock::open(Source::Loading(request, current), Vec::new())
    }

    /// Counts the single row saying the model picker lists nothing or is loading.
    pub fn height(&self) -> usize {
        self.rows.len().max(1)
    }

    pub fn is_history(&self) -> bool {
        self.source == Source::History
    }

    pub fn is_models(&self) -> bool {
        matches!(self.source, Source::Models(..) | Source::Loading(..))
    }

    /// `/rename` is left out while the shown chat is `temporary`.
    pub fn derive(text: &str, temporary: bool, inspector: bool) -> Option<Dock> {
        let text = text.trim_start();
        if !text.starts_with('/') || text.contains('\n') {
            return None;
        }
        let parts: Vec<&str> = text.split(' ').collect();
        let (rows, command, prefix): (Vec<Row>, _, _) = if let [name] = parts[..] {
            let mut commands: Vec<&'static Command> = COMMANDS
                .iter()
                .filter(|command| command.name.starts_with(name))
                .filter(|command| !(temporary && command.name == RENAME))
                .collect();
            commands.sort_by_key(|command| command.name);
            let rows = commands
                .into_iter()
                .map(|command| Row {
                    value: command.name.to_owned(),
                    label: command.name[1..].to_owned(),
                    description: description(command, inspector).to_owned(),
                    tail: String::new(),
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
                .map(|value| Row {
                    value: value.to_owned(),
                    label: value.to_owned(),
                    description: String::new(),
                    tail: String::new(),
                })
                .collect();
            (rows, Some(command), prefix)
        };
        (!rows.is_empty()).then(|| Dock {
            command,
            prefix: prefix.to_owned(),
            ..Dock::open(Source::Commands, rows)
        })
    }

    pub fn step(&mut self, delta: isize, visible: usize) {
        if self.rows.is_empty() {
            return;
        }
        self.cursor = self
            .cursor
            .saturating_add_signed(delta)
            .min(self.rows.len() - 1);
        self.offset = follow_row(self.offset, self.cursor, visible, self.rows.len());
    }

    pub fn scroll(&mut self, rows: isize, visible: usize) {
        if self.rows.is_empty() {
            return;
        }
        self.offset = moved(self.offset, rows, visible, self.rows.len());
        self.cursor = drag_row(self.cursor, self.offset, visible, self.rows.len());
    }

    /// Nothing typed and the highlight where it opened, so Enter sends the command as typed.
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
