//! The chat picker; temporary chats never list.

use ashyo::runtime::CatalogEntry;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::app::{Action, Command};
use super::board::{DELETE_KEYS, delete_answer};
use super::format::{self, fitting, truncate, wrap_words};
use super::scroll::{
    MARKER_WIDTH, box_columns, drag_row, draw_empty, draw_lines, draw_list, fitted, follow_row, moved, nearest_row,
};
use super::theme::{P, band, bold, fg};

/// The catalog entry is none for a chat never saved.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: String,
    pub label: String,
    pub entry: Option<CatalogEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Row<'a> {
    Chat(&'a Entry),
    Rule,
}

/// In the order Tab cycles them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Details,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Rows,
    /// Shown in the title row.
    Act(Act),
    /// Asking whether to delete, the answer shown deleting if true.
    Delete(bool),
    /// Scrolled this far, in place of the rows.
    Details(usize),
}

pub struct Picker {
    pub open: Vec<Entry>,
    pub disk: Vec<Entry>,
    pub text: String,
    pub cursor: usize,
    pub offset: usize,
    pub mode: Mode,
}

/// Open chats whose name holds `text` case-insensitively, the rule if both have rows, then disk.
fn listed<'a>(open: &'a [Entry], disk: &'a [Entry], text: &str) -> Vec<Row<'a>> {
    let needle = text.to_lowercase();
    let matching = |entries: &'a [Entry]| -> Vec<Row<'a>> {
        (entries.iter()).filter(|entry| entry.label.to_lowercase().contains(&needle)).map(Row::Chat).collect()
    };
    let (open, disk) = (matching(open), matching(disk));
    let rule = (!open.is_empty() && !disk.is_empty()).then_some(Row::Rule);
    open.into_iter().chain(rule).chain(disk).collect()
}

impl Picker {
    pub fn new(open: Vec<Entry>, disk: Vec<Entry>) -> Picker {
        let mut picker =
            Picker { open: Vec::new(), disk: Vec::new(), text: String::new(), cursor: 0, offset: 0, mode: Mode::Rows };
        picker.refresh(open, disk);
        picker
    }

    /// Keeps the highlight on its chat while that is still listed.
    pub fn refresh(&mut self, open: Vec<Entry>, disk: Vec<Entry>) {
        self.narrow(|picker| {
            picker.open = open;
            picker.disk = disk;
        });
        if self.chosen().is_none() && self.mode != Mode::Rows {
            self.mode = Mode::Rows;
        }
    }

    pub fn rows(&self) -> Vec<Row<'_>> {
        listed(&self.open, &self.disk, &self.text)
    }

    pub fn chosen(&self) -> Option<&Entry> {
        match self.rows().get(self.cursor) {
            Some(Row::Chat(entry)) => Some(entry),
            _ => None,
        }
    }

    /// The highlight stays on its chat if still a row, else the first.
    fn narrow(&mut self, change: impl FnOnce(&mut Picker)) {
        let was = self.chosen().map(|entry| entry.id.clone());
        change(self);
        let rows = self.rows();
        let at = rows.iter().position(|row| matches!(row, Row::Chat(entry) if Some(&entry.id) == was.as_ref()));
        let chat = |i: usize| matches!(rows[i], Row::Chat(_));
        self.cursor = at.unwrap_or_else(|| nearest_row(0, 1, rows.len(), chat));
    }

    /// Steps over the rule and stops at either end.
    fn step(&mut self, delta: isize) {
        let rows = self.rows();
        let chat = |i: usize| matches!(rows[i], Row::Chat(_));
        let target = self.cursor.saturating_add_signed(delta);
        self.cursor = if delta < 0 && self.cursor == 0 { 0 } else { nearest_row(target, delta, rows.len(), chat) };
    }

    /// Scrolls the details, or the rows with the highlight brought along, never onto the rule.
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

    /// The box owns every key.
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
                        Act::Delete => Mode::Delete(false),
                    };
                }
                KeyCode::Esc => self.mode = Mode::Rows,
                _ => {}
            },
            Mode::Delete(yes) => match key.code {
                KeyCode::Tab if plain => self.mode = Mode::Delete(!yes),
                KeyCode::Char('y') if plain => return self.delete(),
                KeyCode::Enter if plain && yes => return self.delete(),
                KeyCode::Char('n') | KeyCode::Enter if plain => self.mode = Mode::Rows,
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

    fn delete(&mut self) -> Command {
        self.mode = Mode::Rows;
        match self.chosen() {
            Some(entry) => Command::Do(Action::DeleteChat(entry.id.clone())),
            None => Command::None,
        }
    }

    /// Esc clears the text, else closes; Enter with no row creates a chat named by the text.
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

    pub fn title(&self, columns: usize) -> String {
        let label = self.chosen().map_or("", |entry| entry.label.as_str());
        let candidates = match self.mode {
            Mode::Rows if self.text.is_empty() => vec![
                "chats — enter: open, tab: actions, esc: close".to_owned(),
                "enter: open, tab: actions, esc: close".to_owned(),
            ],
            Mode::Rows => {
                let enter = if self.chosen().is_some() { "open" } else { "create" };
                let text = &self.text;
                vec![
                    format!("chats — search: {text} — enter: {enter}, esc: clear"),
                    format!("search: {text} — enter: {enter}, esc: clear"),
                ]
            }
            Mode::Act(Act::Details) => vec![
                format!("chats — {label}: details — enter: show, tab: delete, esc: back"),
                format!("{label}: details — enter: show, tab: delete, esc: back"),
                "details — enter: show, tab: delete, esc: back".to_owned(),
            ],
            Mode::Act(Act::Delete) => vec![
                format!("chats — {label}: delete — enter: delete, tab: details, esc: back"),
                format!("{label}: delete — enter: delete, tab: details, esc: back"),
                "delete — enter: delete, tab: details, esc: back".to_owned(),
            ],
            Mode::Delete(yes) => {
                let answer = delete_answer(yes);
                vec![
                    format!("chats — {label} — Delete? [y/N]: {answer} — {DELETE_KEYS}"),
                    format!("{label} — Delete? [y/N]: {answer} — {DELETE_KEYS}"),
                    format!("Delete? [y/N]: {answer} — {DELETE_KEYS}"),
                ]
            }
            Mode::Details(_) => vec![
                format!("chats — {label}: details — esc: back"),
                format!("{label}: details — esc: back"),
                "details — esc: back".to_owned(),
            ],
        };
        fitting(columns, &candidates)
    }

    /// The excerpt cut to one line.
    fn details(&self, columns: usize) -> Vec<Line<'static>> {
        let Some(entry) = self.chosen().and_then(|entry| entry.entry.as_ref()) else {
            return Vec::new();
        };
        let meta = &entry.meta;
        let mut lines: Vec<Line> =
            wrap_words(&entry.display_name, columns).into_iter().map(|line| Line::styled(line, bold(P.text))).collect();
        let excerpt = if meta.last_message_excerpt.is_empty() {
            "No message excerpt."
        } else {
            meta.last_message_excerpt.as_str()
        };
        lines.push(Line::styled(truncate(excerpt, columns), fg(P.muted)));
        lines.push(Line::default());
        let none = |name: &str| {
            if name.is_empty() { "None".to_owned() } else { name.to_owned() }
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
            lines.push(Line::from(vec![Span::styled(format!("{label}: "), fg(P.muted)), Span::raw(value)]));
        }
        lines
    }

    /// The last column is the scrollbar's; with no row, says why not.
    pub fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        let visible = usize::from(window.height);
        if let Mode::Details(offset) = self.mode {
            let lines = fitted(window, |columns| self.details(columns), Vec::len);
            self.mode = Mode::Details(draw_lines(buffer, window, &lines, offset));
            return;
        }
        let rows = listed(&self.open, &self.disk, &self.text);
        let text = usize::from(box_columns(window, rows.len()).saturating_sub(MARKER_WIDTH));
        if rows.is_empty() {
            let why = if self.text.is_empty() {
                "(no known chats)".to_owned()
            } else {
                format!("(nothing here says \"{}\" — enter creates it, esc clears it)", self.text)
            };
            draw_empty(buffer, window, &why);
            return;
        }
        self.offset = follow_row(self.offset, self.cursor, visible, rows.len());
        let lines: Vec<Line> = (rows.iter())
            .map(|row| match row {
                Row::Rule => Line::styled("─".repeat(text), fg(P.border)),
                Row::Chat(entry) => Line::raw(truncate(&entry.label, text)),
            })
            .collect();
        let chosen = matches!(rows.get(self.cursor), Some(Row::Chat(_))).then_some(self.cursor);
        draw_list(buffer, window, &lines, self.offset, chosen, Some(band()), true);
    }
}
