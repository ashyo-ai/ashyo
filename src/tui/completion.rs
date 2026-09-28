
use super::commands::{COMMANDS, Command};
use super::scroll::{drag_row, follow_row, moved};

pub const LIMIT: usize = 10;

/// The dock: the commands offered, the highlighted one, and the first in the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dock {
    pub rows: Vec<&'static Command>,
    pub cursor: usize,
    pub offset: usize,
}

impl Dock {
    /// The dock `text` calls for: the commands whose name it begins, while it is a single word
    /// starting with `/` on one line, leading blanks dropped; none when nothing matches.
    pub fn derive(text: &str) -> Option<Dock> {
        let text = text.trim_start();
        if !text.starts_with('/') || text.contains('\n') || text.contains(' ') {
            return None;
        }
        let mut rows: Vec<&'static Command> = COMMANDS
            .iter()
            .filter(|command| command.name.starts_with(text))
            .collect();
        rows.sort_by_key(|command| command.name);
        (!rows.is_empty()).then_some(Dock {
            rows,
            cursor: 0,
            offset: 0,
        })
    }

    /// The highlighted command.
    pub fn chosen(&self) -> &'static Command {
        self.rows[self.cursor]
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

    /// The composer's text once the highlighted command is taken: its name, and a space when it
    /// takes an argument.
    pub fn accepted(&self) -> String {
        let command = self.chosen();
        match command.argument {
            Some(_) => format!("{} ", command.name),
            None => command.name.to_owned(),
        }
    }
}
