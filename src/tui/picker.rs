use ashyo::runtime::CatalogEntry;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use super::app::{Action, Command};
use super::format::{self, truncate, width, wrap_words};
use super::frame::Footer;
use super::popup::{self, Outcome, Popup};
use super::scroll::{
    MARKER_WIDTH, box_columns, drag_row, draw_empty, draw_lines, draw_list, fitted, follow_row, moved, nearest_row,
};
use super::search::Search;
use super::theme::{P, band, bold, fg};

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

const DETAILS: usize = 0;
const DELETE: usize = 1;

const ACTIONS: [&str; 2] = ["Details", "Delete"];

const SAVING: &str = "Saving…";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    Rows,
    Popup(Box<Popup>),
    Details(usize),
}

pub struct Picker {
    pub open: Vec<Entry>,
    pub disk: Vec<Entry>,
    pub saving: Vec<String>,
    pub search: Search,
    pub cursor: usize,
    pub offset: usize,
    pub mode: Mode,
}

fn actions() -> Popup {
    Popup::menu(ACTIONS.map(str::to_owned).to_vec())
}

fn noted(label: &str, note: &str, columns: usize) -> Line<'static> {
    let label = truncate(label, columns.saturating_sub(width(note) + 1));
    let gap = columns.saturating_sub(width(&label) + width(note));
    Line::from(vec![Span::raw(label), Span::raw(" ".repeat(gap)), Span::styled(note.to_owned(), fg(P.muted))])
}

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
        let mut picker = Picker {
            open: Vec::new(),
            disk: Vec::new(),
            saving: Vec::new(),
            search: Search::default(),
            cursor: 0,
            offset: 0,
            mode: Mode::Rows,
        };
        picker.refresh(open, disk);
        picker
    }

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
        listed(&self.open, &self.disk, self.search.text())
    }

    pub fn chosen(&self) -> Option<&Entry> {
        match self.rows().get(self.cursor) {
            Some(Row::Chat(entry)) => Some(entry),
            _ => None,
        }
    }

    fn narrow(&mut self, change: impl FnOnce(&mut Picker)) {
        let was = self.chosen().map(|entry| entry.id.clone());
        change(self);
        self.place(was);
    }

    fn place(&mut self, was: Option<String>) {
        let rows = self.rows();
        let at = rows.iter().position(|row| matches!(row, Row::Chat(entry) if Some(&entry.id) == was.as_ref()));
        let chat = |i: usize| matches!(rows[i], Row::Chat(_));
        self.cursor = at.unwrap_or_else(|| nearest_row(0, 1, rows.len(), chat));
    }

    fn step(&mut self, delta: isize) {
        let rows = self.rows();
        let chat = |i: usize| matches!(rows[i], Row::Chat(_));
        let target = self.cursor.saturating_add_signed(delta);
        self.cursor = if delta < 0 && self.cursor == 0 { 0 } else { nearest_row(target, delta, rows.len(), chat) };
    }

    pub fn popup(&self) -> Option<&Popup> {
        match &self.mode {
            Mode::Popup(popup) => Some(popup.as_ref()),
            _ => None,
        }
    }

    pub fn takes_text(&self) -> bool {
        self.mode == Mode::Rows
    }

    pub fn paste(&mut self, text: &str) {
        if self.takes_text() {
            self.narrow(|picker| picker.search.paste(text));
        }
    }

    pub fn scroll(&mut self, rows: isize, visible: usize) {
        if self.popup().is_some() {
            return;
        }
        if let Mode::Details(offset) = &mut self.mode {
            *offset = offset.saturating_add_signed(rows);
            return;
        }
        let visible = self.search.listed(visible);
        let listed = listed(&self.open, &self.disk, self.search.text());
        let total = listed.len();
        let chat = |i: usize| matches!(listed[i], Row::Chat(_));
        self.offset = moved(self.offset, rows, visible, total);
        let dragged = drag_row(self.cursor, self.offset, visible, total);
        self.cursor = nearest_row(dragged, rows, total, chat);
    }

    pub fn handle_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        let toggle = key.code == KeyCode::Char('s') && key.modifiers == KeyModifiers::CONTROL;
        match &mut self.mode {
            Mode::Rows | Mode::Details(_) if toggle => return Command::Back,
            Mode::Rows => return self.rows_key(key, visible),
            Mode::Popup(popup) => {
                let menu = popup.title.is_none();
                match (popup.handle_key(key), menu) {
                    (Outcome::Chose(DETAILS), true) => self.mode = Mode::Details(0),
                    (Outcome::Chose(_), true) => {
                        let label = self.chosen().map_or("", |entry| entry.label.as_str());
                        self.mode = Mode::Popup(Box::new(Popup::confirm(format!("Delete {label}?"), None)));
                    }
                    (Outcome::Chose(popup::DELETE), false) => return self.delete(),
                    (Outcome::Back, false) => self.mode = Mode::Popup(Box::new(Popup { cursor: DELETE, ..actions() })),
                    (Outcome::Chose(_) | Outcome::Back, _) => self.mode = Mode::Rows,
                    (Outcome::None | Outcome::Gave(_), _) => {}
                }
            }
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

    fn rows_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        let page = self.search.listed(visible).max(1) as isize;
        match key.code {
            KeyCode::Esc if self.search.is_empty() => return Command::Back,
            KeyCode::Esc => self.narrow(|picker| picker.search.clear()),
            KeyCode::Up => self.step(-1),
            KeyCode::Down => self.step(1),
            KeyCode::PageUp => self.scroll(-page, visible),
            KeyCode::PageDown => self.scroll(page, visible),
            KeyCode::Enter => {
                if let Some(entry) = self.chosen() {
                    return Command::Do(Action::OpenChat(entry.id.clone()));
                }
                let name = self.search.text().split_whitespace().collect::<Vec<_>>().join(" ");
                if !name.is_empty() {
                    return Command::Do(Action::CreateChat(Some(name)));
                }
            }
            KeyCode::Tab if key.modifiers.is_empty() => {
                if self.chosen().is_some_and(|entry| entry.entry.is_some()) {
                    self.mode = Mode::Popup(Box::new(actions()));
                }
            }
            _ => {
                let was = self.chosen().map(|entry| entry.id.clone());
                if self.search.handle_key(key) == Some(true) {
                    self.place(was);
                }
            }
        }
        Command::None
    }

    pub fn name(&self) -> &'static str {
        "Chats"
    }

    pub fn footer(&self) -> Footer {
        Footer::keys(match &self.mode {
            Mode::Rows if self.search.is_empty() => "enter: open, tab: actions, esc: close".to_owned(),
            Mode::Rows => {
                let enter = if self.chosen().is_some() { "open" } else { "create" };
                format!("enter: {enter}, esc: clear")
            }
            Mode::Popup(popup) => popup.keys().to_owned(),
            Mode::Details(_) => "esc: back".to_owned(),
        })
    }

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

    pub fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        if let Mode::Details(offset) = self.mode {
            let lines = fitted(window, |columns| self.details(columns), Vec::len);
            self.mode = Mode::Details(draw_lines(buffer, window, &lines, offset));
            return;
        }
        let list = self.search.draw(buffer, window);
        let visible = usize::from(list.height);
        let rows = listed(&self.open, &self.disk, self.search.text());
        let text = usize::from(box_columns(list, rows.len()).saturating_sub(MARKER_WIDTH));
        if rows.is_empty() {
            let why = if self.search.is_empty() {
                "(no known chats)".to_owned()
            } else {
                format!("(nothing here says \"{}\" — enter creates it, esc clears it)", self.search.text())
            };
            draw_empty(buffer, list, &why);
            return;
        }
        self.offset = follow_row(self.offset, self.cursor, visible, rows.len());
        let lines: Vec<Line> = (rows.iter())
            .map(|row| match row {
                Row::Rule => Line::styled("─".repeat(text), fg(P.border)),
                Row::Chat(entry) if self.saving.contains(&entry.id) => noted(&entry.label, SAVING, text),
                Row::Chat(entry) => Line::raw(truncate(&entry.label, text)),
            })
            .collect();
        let chosen = matches!(rows.get(self.cursor), Some(Row::Chat(_))).then_some(self.cursor);
        draw_list(buffer, list, &lines, self.offset, chosen, Some(band()), true);
        let row = self.cursor.checked_sub(self.offset).filter(|&row| row < visible);
        if let (Mode::Popup(popup), Some(row)) = (&mut self.mode, row) {
            popup.draw(buffer, window, (list.x + MARKER_WIDTH, list.y + row as u16));
        }
    }
}
