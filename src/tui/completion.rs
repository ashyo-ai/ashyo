
use super::commands::{COMMANDS, Command, Kind, RENAME, lookup};
use super::scroll::{drag_row, follow_row, moved};

pub const LIMIT: usize = 10;

/// A row of the dock: what taking it writes, what it shows, and the description beside that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub value: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

/// The dock: the rows offered, the highlighted one, and the first in the window; the command
/// whose argument is offered, none while its name is, and the argument typed so far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dock {
    pub rows: Vec<Row>,
    pub cursor: usize,
    pub offset: usize,
    pub command: Option<&'static Command>,
    pub prefix: String,
}

impl Dock {
    pub fn derive(text: &str, temporary: bool) -> Option<Dock> {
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
                    value: command.name,
                    label: &command.name[1..],
                    description: command.description,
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
                    value,
                    label: value,
                    description: "",
                })
                .collect();
            (rows, Some(command), prefix)
        };
        (!rows.is_empty()).then(|| Dock {
            rows,
            cursor: 0,
            offset: 0,
            command,
            prefix: prefix.to_owned(),
        })
    }

    /// Move the highlight by `delta`, stopping at either end, and bring the window to it.
    pub fn step(&mut self, delta: isize, visible: usize) {
        self.cursor = self
            .cursor
            .saturating_add_signed(delta)
            .min(self.rows.len() - 1);
        self.offset = follow_row(self.offset, self.cursor, visible, self.rows.len());
    }

    /// Scroll the window by `rows`, bringing the highlight along.
    pub fn scroll(&mut self, rows: isize, visible: usize) {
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
            None => match lookup(COMMANDS, row.value) {
                Some(command) if command.takes_argument() => format!("{} ", row.value),
                _ => row.value.to_owned(),
            },
        }
    }
}
