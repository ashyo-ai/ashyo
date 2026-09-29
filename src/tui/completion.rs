
use ashyo::provider::Model;
use ashyo::runtime::HistoryEntry;
use jiff::Timestamp;

use super::commands::{COMMANDS, Command, Kind, RENAME, description, lookup};
use super::scroll::{drag_row, follow_row, moved};

pub const LIMIT: usize = 10;

pub const MODEL_ROWS: usize = 100;

pub const NO_MODELS: &str = "no model matches";

pub const LOADING_MODELS: &str = "Loading models...";

pub const CURRENT_MODEL: &str = " •";

/// A row of the dock: what taking it writes, what it shows, the description beside that, and
/// the short word right-aligned at its end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub value: String,
    pub label: String,
    pub description: String,
    pub tail: String,
}

/// The list a dock shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Commands,
    History,
    /// The listing, and the model the chat has.
    Models(Vec<Model>, Option<String>),
    /// The model picker waiting for the listing the runtime numbered so, and the model the chat
    /// has.
    Loading(u64, Option<String>),
}

/// The dock: its list, the rows offered, the highlighted one, and the first in the window; the
/// command whose argument is offered, none while its name is, and the argument typed so far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dock {
    pub source: Source,
    pub rows: Vec<Row>,
    pub cursor: usize,
    pub offset: usize,
    pub command: Option<&'static Command>,
    pub prefix: String,
}

/// `text` on one line, each line break the space between the two lines.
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

    /// The history dock over `entries` narrowed to those holding `filter`, ignoring case, each
    /// row its text on one line and its age at `now`; none when nothing holds it.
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

    pub fn loading(request: u64, current: Option<String>) -> Dock {
        Dock::open(Source::Loading(request, current), Vec::new())
    }

    /// The rows the dock takes: its rows, or the one saying the model picker lists nothing or
    /// is loading.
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

    /// Move the highlight by `delta`, stopping at either end, and bring the window to it.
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

    /// Scroll the window by `rows`, bringing the highlight along.
    pub fn scroll(&mut self, rows: isize, visible: usize) {
        if self.rows.is_empty() {
            return;
        }
        self.offset = moved(self.offset, rows, visible, self.rows.len());
        self.cursor = drag_row(self.cursor, self.offset, visible, self.rows.len());
    }

    /// Whether the dock lists an argument's values untouched, nothing typed and the highlight
    /// where it opened: a list offered rather than a choice made, so Enter sends the command as
    /// typed.
    pub fn untouched(&self) -> bool {
        self.command.is_some() && self.prefix.is_empty() && self.cursor == 0
    }

    /// The composer's text once the highlighted row is taken: a command's name, and a space when
    /// it takes an argument; or the command's name and the value.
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
