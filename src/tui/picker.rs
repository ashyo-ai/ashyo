
use ashyo::runtime::CatalogEntry;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::app::{Action, Command};
use super::format::{self, truncate, wrap_words};
use super::scroll::{drag_row, follow_row, moved, nearest_row, scrollbar};
use super::theme::{P, band, bold, fg};

/// The chevron before the chosen row, and the columns it takes on every row.
const MARKER: &str = "❯ ";
const MARKER_WIDTH: u16 = 2;

/// A chat the picker lists: its id, the name its row shows, and what the catalog knows of it,
/// none for a chat never saved.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: String,
    pub label: String,
    pub entry: Option<CatalogEntry>,
}

/// A row: a chat, or the rule between the open chats and the rest.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Row<'a> {
    Chat(&'a Entry),
    Rule,
}

/// What Tab offers on the highlighted chat, in the order it cycles them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Details,
    Delete,
}

/// What the box is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Listing the rows.
    Rows,
    /// Showing an action of the highlighted chat in the title row.
    Act(Act),
    /// Asking whether to delete the highlighted chat.
    Delete,
    /// Showing the highlighted chat's details in place of the rows, scrolled this far.
    Details(usize),
}

pub struct Picker {
    /// The open chats, and the chats on disk that are not open, in the order they are listed.
    pub open: Vec<Entry>,
    pub disk: Vec<Entry>,
    /// What was typed.
    pub text: String,
    pub cursor: usize,
    /// The first row in the window.
    pub offset: usize,
    pub mode: Mode,
}

/// The rows `text` leaves of `open` and `disk`: the open chats whose name holds it, ignoring
/// case, then the rule when both groups have rows, then the chats on disk that do.
fn listed<'a>(open: &'a [Entry], disk: &'a [Entry], text: &str) -> Vec<Row<'a>> {
    let needle = text.to_lowercase();
    let matching = |entries: &'a [Entry]| -> Vec<Row<'a>> {
        (entries.iter())
            .filter(|entry| entry.label.to_lowercase().contains(&needle))
            .map(Row::Chat)
            .collect()
    };
    let (open, disk) = (matching(open), matching(disk));
    let rule = (!open.is_empty() && !disk.is_empty()).then_some(Row::Rule);
    open.into_iter().chain(rule).chain(disk).collect()
}

fn fitting(width: usize, candidates: &[String]) -> String {
    (candidates.iter())
        .find(|candidate| format::width(candidate) <= width)
        .unwrap_or(&candidates[candidates.len() - 1])
        .clone()
}

impl Picker {
    pub fn new(open: Vec<Entry>, disk: Vec<Entry>) -> Picker {
        let mut picker = Picker {
            open: Vec::new(),
            disk: Vec::new(),
            text: String::new(),
            cursor: 0,
            offset: 0,
            mode: Mode::Rows,
        };
        picker.refresh(open, disk);
        picker
    }

    /// List `open` and `disk` in place of what was listed, the highlight kept on its chat while
    /// that is still listed.
    pub fn refresh(&mut self, open: Vec<Entry>, disk: Vec<Entry>) {
        self.narrow(|picker| {
            picker.open = open;
            picker.disk = disk;
        });
        if self.chosen().is_none() && self.mode != Mode::Rows {
            self.mode = Mode::Rows;
        }
    }

    /// The rows the text leaves.
    pub fn rows(&self) -> Vec<Row<'_>> {
        listed(&self.open, &self.disk, &self.text)
    }

    /// The highlighted chat.
    pub fn chosen(&self) -> Option<&Entry> {
        match self.rows().get(self.cursor) {
            Some(Row::Chat(entry)) => Some(entry),
            _ => None,
        }
    }

    fn narrow(&mut self, change: impl FnOnce(&mut Picker)) {
        let was = self.chosen().map(|entry| entry.id.clone());
        change(self);
        let rows = self.rows();
        let at = rows
            .iter()
            .position(|row| matches!(row, Row::Chat(entry) if Some(&entry.id) == was.as_ref()));
        let chat = |i: usize| matches!(rows[i], Row::Chat(_));
        self.cursor = at.unwrap_or_else(|| nearest_row(0, 1, rows.len(), chat));
    }

    /// Move the highlight by `delta`, stepping over the rule and stopping at either end.
    fn step(&mut self, delta: isize) {
        let rows = self.rows();
        let chat = |i: usize| matches!(rows[i], Row::Chat(_));
        let target = self.cursor.saturating_add_signed(delta);
        self.cursor = if delta < 0 && self.cursor == 0 {
            0
        } else {
            nearest_row(target, delta, rows.len(), chat)
        };
    }

    /// Scroll the window of `visible` rows by `rows`: the details, or the rows with the
    /// highlight brought along, never onto the rule.
    pub fn scroll(&mut self, rows: isize, visible: usize) {
        if let Mode::Details(offset) = &mut self.mode {
            *offset = offset.saturating_add_signed(rows);
            return;
        }
        let listed = listed(&self.open, &self.disk, &self.text);
        let total = listed.len();
        let chat = |i: usize| matches!(listed[i], Row::Chat(_));
        self.offset = moved(self.offset, rows, visible, total);
        let dragged = drag_row(self.cursor, self.offset, visible, total);
        self.cursor = nearest_row(dragged, rows, total, chat);
    }

    /// A key, with a window of `visible` rows. The box owns every key.
    pub fn handle_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        let plain = key.modifiers.is_empty();
        let toggle = key.code == KeyCode::Char('s') && key.modifiers == KeyModifiers::CONTROL;
        match self.mode {
            Mode::Rows | Mode::Details(_) if toggle => return Command::Back,
            Mode::Rows => return self.rows_key(key, visible),
            Mode::Act(act) => match key.code {
                KeyCode::Tab if plain => {
                    self.mode = Mode::Act(match act {
                        Act::Details => Act::Delete,
                        Act::Delete => Act::Details,
                    });
                }
                KeyCode::Enter if plain => {
                    self.mode = match act {
                        Act::Details => Mode::Details(0),
                        Act::Delete => Mode::Delete,
                    };
                }
                KeyCode::Esc => self.mode = Mode::Rows,
                _ => {}
            },
            Mode::Delete => match key.code {
                KeyCode::Char('y') if plain => {
                    self.mode = Mode::Rows;
                    if let Some(entry) = self.chosen() {
                        return Command::Do(Action::DeleteChat(entry.id.clone()));
                    }
                }
                KeyCode::Char('n') if plain => self.mode = Mode::Rows,
                KeyCode::Esc => self.mode = Mode::Rows,
                _ => {}
            },
            Mode::Details(_) => match key.code {
                KeyCode::Esc => self.mode = Mode::Rows,
                KeyCode::Up => self.scroll(-1, visible),
                KeyCode::Down => self.scroll(1, visible),
                KeyCode::PageUp => self.scroll(-(visible.max(1) as isize), visible),
                KeyCode::PageDown => self.scroll(visible.max(1) as isize, visible),
                _ => {}
            },
        }
        Command::None
    }

    /// A key while the rows are listed: Esc clears the text, else closes; the arrows step and the
    /// pages scroll; Enter opens the highlighted chat, or with no row creates one named by the
    /// text; Tab shows the highlighted chat's first action; Backspace widens, and every printable
    /// key narrows.
    fn rows_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        match key.code {
            KeyCode::Esc if self.text.is_empty() => return Command::Back,
            KeyCode::Esc => self.narrow(|picker| picker.text.clear()),
            KeyCode::Up => self.step(-1),
            KeyCode::Down => self.step(1),
            KeyCode::PageUp => self.scroll(-(visible.max(1) as isize), visible),
            KeyCode::PageDown => self.scroll(visible.max(1) as isize, visible),
            KeyCode::Enter => {
                if let Some(entry) = self.chosen() {
                    return Command::Do(Action::OpenChat(entry.id.clone()));
                }
                let name = self.text.split_whitespace().collect::<Vec<_>>().join(" ");
                if !name.is_empty() {
                    return Command::Do(Action::CreateChat(Some(name)));
                }
            }
            KeyCode::Tab if key.modifiers.is_empty() => {
                if self.chosen().is_some_and(|entry| entry.entry.is_some()) {
                    self.mode = Mode::Act(Act::Details);
                }
            }
            KeyCode::Backspace => self.narrow(|picker| {
                picker.text.pop();
            }),
            KeyCode::Char(c) if (key.modifiers - KeyModifiers::SHIFT).is_empty() => {
                self.narrow(|picker| picker.text.push(c));
            }
            _ => {}
        }
        Command::None
    }

    /// The title row at `columns` wide: what the box lists and its keys, the text typed, the
    /// action shown, or the question asked.
    pub fn title(&self, columns: usize) -> String {
        let label = self.chosen().map_or("", |entry| entry.label.as_str());
        let candidates = match self.mode {
            Mode::Rows if self.text.is_empty() => vec![
                "chats — enter: open, tab: actions, esc: close".to_owned(),
                "enter: open, tab: actions, esc: close".to_owned(),
            ],
            Mode::Rows => {
                let enter = if self.chosen().is_some() {
                    "open"
                } else {
                    "create"
                };
                let text = &self.text;
                vec![
                    format!("chats — search: {text} — enter: {enter}, esc: clear"),
                    format!("search: {text} — enter: {enter}, esc: clear"),
                ]
            }
            Mode::Act(Act::Details) => vec![
                format!("chats — {label}: details — enter: show, tab: delete, esc: back"),
                "details — enter: show, tab: delete, esc: back".to_owned(),
            ],
            Mode::Act(Act::Delete) => vec![
                format!("chats — {label}: delete — enter: delete, tab: details, esc: back"),
                "delete — enter: delete, tab: details, esc: back".to_owned(),
            ],
            Mode::Delete => vec![
                format!("chats — {label} — Delete? [y/N] y: delete, n / esc: keep"),
                "Delete? [y/N] y: delete, n / esc: keep".to_owned(),
            ],
            Mode::Details(_) => vec![
                format!("chats — {label}: details — esc: back"),
                "details — esc: back".to_owned(),
            ],
        };
        fitting(columns, &candidates)
    }

    fn details(&self, columns: usize) -> Vec<Line<'static>> {
        let Some(entry) = self.chosen().and_then(|entry| entry.entry.as_ref()) else {
            return Vec::new();
        };
        let meta = &entry.meta;
        let mut lines: Vec<Line> = wrap_words(&entry.display_name, columns)
            .into_iter()
            .map(|line| Line::styled(line, bold(P.text)))
            .collect();
        let excerpt = if meta.last_message_excerpt.is_empty() {
            "No message excerpt."
        } else {
            meta.last_message_excerpt.as_str()
        };
        lines.push(Line::styled(truncate(excerpt, columns), fg(P.muted)));
        lines.push(Line::default());
        let none = |name: &str| {
            if name.is_empty() {
                "None".to_owned()
            } else {
                name.to_owned()
            }
        };
        for (label, value) in [
            ("Persona", none(&meta.persona)),
            ("Character", none(&meta.character)),
            ("Turns", meta.turn_count.to_string()),
            ("Size", format::size(entry.file_size)),
            ("Created", format::time(meta.time_created)),
            ("Modified", format::maybe_time(meta.time_modified)),
            ("Duration", format::duration(meta.duration)),
        ] {
            lines.push(Line::from(vec![
                Span::styled(format!("{label}: "), fg(P.muted)),
                Span::raw(value),
            ]));
        }
        lines
    }

    /// Draw the box's window, `window`, its last column the bar's: the details, or the rows with
    /// the chevron and the band on the chosen one and the rule in the border color; or with no
    /// row, why not.
    pub fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        let visible = usize::from(window.height);
        let columns = usize::from(window.width.saturating_sub(2));
        if let Mode::Details(offset) = self.mode {
            let lines = self.details(columns);
            let offset = offset.min(lines.len().saturating_sub(visible));
            self.mode = Mode::Details(offset);
            for (i, line) in lines.iter().skip(offset).take(visible).enumerate() {
                buffer.set_line(window.x, window.y + i as u16, line, columns as u16);
            }
            scrollbar(buffer, window, offset, lines.len());
            return;
        }
        let rows = listed(&self.open, &self.disk, &self.text);
        let text = columns.saturating_sub(usize::from(MARKER_WIDTH));
        if rows.is_empty() {
            let why = if self.text.is_empty() {
                "(no known chats)".to_owned()
            } else {
                format!(
                    "(nothing here says \"{}\" — enter creates it, esc clears it)",
                    self.text
                )
            };
            for (i, line) in wrap_words(&why, text).iter().take(visible).enumerate() {
                let line = Line::styled(line.clone(), fg(P.muted));
                buffer.set_line(
                    window.x + MARKER_WIDTH,
                    window.y + i as u16,
                    &line,
                    text as u16,
                );
            }
            return;
        }
        self.offset = follow_row(self.offset, self.cursor, visible, rows.len());
        for (i, row) in rows.iter().enumerate().skip(self.offset).take(visible) {
            let y = window.y + (i - self.offset) as u16;
            let x = window.x + MARKER_WIDTH;
            match row {
                Row::Rule => {
                    let rule = Line::styled("─".repeat(text), fg(P.border));
                    buffer.set_line(x, y, &rule, text as u16);
                }
                Row::Chat(entry) => {
                    let name = truncate(&entry.label, text);
                    if i == self.cursor {
                        let row = Rect::new(window.x, y, window.width - 1, 1);
                        buffer.set_style(row, band());
                        let marker = Line::styled(MARKER, bold(P.accent));
                        buffer.set_line(window.x, y, &marker, MARKER_WIDTH);
                    }
                    buffer.set_line(x, y, &Line::raw(name), text as u16);
                }
            }
        }
        scrollbar(buffer, window, self.offset, rows.len());
    }
}
