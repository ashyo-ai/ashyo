use std::borrow::Cow;
use std::path::Path;

use ashyo::chat::collapse_extra_whitespace;
use ashyo::config::{ChatSortBy, Ui};
use ashyo::runtime::{CatalogEntry, Runtime};
use ashyo::transcript::{Format, Include, Part};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use serde_json::{Value, json};
use strum::VariantArray;

use super::app::{Action, Command};
use super::field::Target;
use super::files::ChatExport;
use super::format::{self, truncate, width, wrap_words};
use super::frame::Footer;
use super::popup::{self, Outcome, Popup};
use super::scroll::{
    MARKER_WIDTH, box_columns, drag_row, draw_empty, draw_list, draw_rows, fitted, follow_row, moved, nearest_row,
};
use super::search::Search;
use super::surface::Pane;
use super::theme::{P, band, bold, fg};

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: String,
    pub label: String,
    pub catalog: Option<CatalogEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Row<'a> {
    Chat(&'a Entry),
    Rule,
}

const DETAILS: &str = "Details";
const RENAME: &str = "Rename";
pub const IMPORT: &str = "Import…";
pub const EXPORT: &str = "Export…";
const DELETE: &str = "Delete";

pub const EXPORT_AS: &str = "Export as";
pub const INCLUDE: &str = "Include";
pub const CONTINUE: &str = "Continue";

const SAVING: &str = "Saving…";

const SORT_BY: &str = "chat_sort_by";
const ASCENDING: &str = "chat_sort_ascending";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Menu,
    Rename,
    Delete,
    Format(Include),
    Include(Format, Include),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    Rows,
    Popup(Box<Popup>, Step),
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
    sort_by: ChatSortBy,
    ascending: bool,
    name: String,
}

fn on(mut popup: Popup, item: &str, step: Step) -> Mode {
    popup.cursor = popup.items.iter().position(|shown| shown == item).unwrap_or(0);
    Mode::Popup(Box::new(popup), step)
}

fn formats(format: Format, include: Include) -> Mode {
    let labels = Format::VARIANTS.iter().map(|format| format.label().to_owned()).collect();
    on(Popup::choice(EXPORT_AS, None, labels), format.label(), Step::Format(include))
}

fn includes(format: Format, include: Include, cursor: usize) -> Mode {
    let checked = |part: Part| format!("{} {}", if include.has(part) { "[x]" } else { "[ ]" }, part.label());
    let mut items: Vec<String> = format.parts().iter().map(|&part| checked(part)).collect();
    items.push(CONTINUE.to_owned());
    Mode::Popup(Box::new(Popup { cursor, ..Popup::choice(INCLUDE, None, items) }), Step::Include(format, include))
}

fn noted(label: &str, note: &str, columns: usize) -> Line<'static> {
    let label = truncate(label, columns.saturating_sub(width(note) + 1));
    let gap = columns.saturating_sub(width(&label) + width(note));
    Line::from(vec![Span::raw(label), Span::raw(" ".repeat(gap)), Span::styled(note.to_owned(), fg(P.muted))])
}

fn shown_path(path: &Path) -> String {
    let home = super::files::home();
    match path.strip_prefix(&home) {
        Ok(rest) if home.parent().is_some() => format!("~/{}", rest.display()),
        _ => path.display().to_string(),
    }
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
    pub fn new(open: Vec<Entry>, disk: Vec<Entry>, ui: &Ui) -> Picker {
        let mut picker = Picker {
            open: Vec::new(),
            disk: Vec::new(),
            saving: Vec::new(),
            search: Search::default(),
            cursor: 0,
            offset: 0,
            mode: Mode::Rows,
            sort_by: ui.chat_sort_by,
            ascending: ui.chat_sort_ascending,
            name: String::new(),
        };
        picker.refresh(open, disk, ui);
        picker
    }

    pub fn refresh(&mut self, open: Vec<Entry>, disk: Vec<Entry>, ui: &Ui) {
        let was = self.chosen().map(|entry| entry.id.clone());
        (self.open, self.disk) = (open, disk);
        (self.sort_by, self.ascending) = (ui.chat_sort_by, ui.chat_sort_ascending);
        let arrow = if self.ascending { '↑' } else { '↓' };
        self.name = format!("Chats — {} {arrow}", <&str>::from(self.sort_by));
        self.place(was.as_deref());
        if self.chosen().map(|entry| &entry.id) != was.as_ref() {
            self.mode = Mode::Rows;
        }
    }

    pub fn highlight(&mut self, id: &str) {
        self.search.clear();
        self.place(Some(id));
    }

    pub fn ask_format(&mut self, include: Include, loading: &[String]) {
        if !self.chosen().is_some_and(|entry| loading.contains(&entry.id)) {
            self.mode = formats(Format::PlainText, include);
        }
    }

    fn menu(&self) -> Popup {
        let saved = self.chosen().is_some_and(|entry| entry.catalog.is_some());
        let items: &[&str] = if saved { &[DETAILS, RENAME, IMPORT, EXPORT, DELETE] } else { &[IMPORT] };
        Popup::menu(items.iter().map(|&item| item.to_owned()).collect())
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
        self.place(was.as_deref());
    }

    fn place(&mut self, was: Option<&str>) {
        let rows = self.rows();
        let at = rows.iter().position(|row| matches!(row, Row::Chat(entry) if Some(entry.id.as_str()) == was));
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
            Mode::Popup(popup, _) => Some(popup),
            Mode::Rows | Mode::Details(_) => None,
        }
    }

    pub fn renamed(&mut self, name: &str) {
        self.mode = Mode::Rows;
        if !name.to_lowercase().contains(&self.search.text().to_lowercase()) {
            self.narrow(|picker| picker.search.clear());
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

    fn back(&mut self, step: Step) {
        self.mode = match step {
            Step::Menu => Mode::Rows,
            Step::Rename => on(self.menu(), RENAME, Step::Menu),
            Step::Delete => on(self.menu(), DELETE, Step::Menu),
            Step::Format(_) => on(self.menu(), EXPORT, Step::Menu),
            Step::Include(format, include) => formats(format, include),
        };
    }

    fn chose(&mut self, at: usize, step: Step) -> Command {
        let Mode::Popup(popup, _) = std::mem::replace(&mut self.mode, Mode::Rows) else {
            return Command::None;
        };
        match step {
            Step::Menu => match popup.items[at].as_str() {
                DETAILS => self.mode = Mode::Details(0),
                RENAME => {
                    let label = self.chosen().map_or_else(String::new, |entry| entry.label.clone());
                    self.mode = Mode::Popup(Box::new(Popup::field(RENAME, label)), Step::Rename);
                }
                IMPORT => return Command::Do(Action::ImportTranscript),
                EXPORT => return Command::Do(Action::StartExport),
                _ => {
                    let label = self.chosen().map_or("", |entry| entry.label.as_str());
                    let question = Popup::confirm(format!("Delete {label}?"), None);
                    self.mode = Mode::Popup(Box::new(question), Step::Delete);
                }
            },
            Step::Delete if at == popup::DELETE => {
                if let Some(entry) = self.chosen() {
                    return Command::Do(Action::DeleteChat(entry.id.clone()));
                }
            }
            Step::Delete | Step::Rename => {}
            Step::Format(include) => {
                let format = Format::VARIANTS[at];
                if format.parts().is_empty() {
                    return self.export(format, Include::default());
                }
                self.mode = includes(format, include, 0);
            }
            Step::Include(format, mut include) => match format.parts().get(at) {
                Some(&part) => {
                    include.set(part, !include.has(part));
                    self.mode = includes(format, include, at);
                }
                None => return self.export(format, include),
            },
        }
        Command::None
    }

    fn rename(&mut self, text: &str) -> Command {
        let chosen = self.chosen().map(|entry| (entry.id.clone(), collapse_extra_whitespace(&entry.label)));
        match chosen {
            Some((id, label)) if collapse_extra_whitespace(text) != label => {
                Command::Do(Action::RenameListedChat(id, text.to_owned()))
            }
            _ => {
                self.mode = Mode::Rows;
                Command::None
            }
        }
    }

    fn export(&self, format: Format, include: Include) -> Command {
        match self.chosen() {
            Some(entry) => Command::Do(Action::ExportTranscript(ChatExport {
                chat: entry.id.clone(),
                label: entry.label.clone(),
                format,
                include,
            })),
            None => Command::None,
        }
    }

    fn rows_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        let page = self.search.listed(visible).max(1) as isize;
        let chord = key.modifiers == KeyModifiers::CONTROL;
        match key.code {
            KeyCode::Char('o') if chord => {
                return Command::Do(Action::Set(Target::Ui(SORT_BY), json!(self.sort_by.next())));
            }
            KeyCode::Char('t') if chord => {
                return Command::Do(Action::Set(Target::Ui(ASCENDING), Value::Bool(!self.ascending)));
            }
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
            KeyCode::Tab if key.modifiers.is_empty() => self.mode = Mode::Popup(Box::new(self.menu()), Step::Menu),
            _ => {
                let was = self.chosen().map(|entry| entry.id.clone());
                if self.search.handle_key(key) == Some(true) {
                    self.place(was.as_deref());
                }
            }
        }
        Command::None
    }

    fn details(&self, columns: usize) -> Vec<Line<'static>> {
        let Some(entry) = self.chosen().and_then(|entry| entry.catalog.as_ref()) else {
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
            ("Path", shown_path(&entry.path)),
            ("Created", format::time(meta.time_created)),
            ("Modified", format::maybe_time(meta.time_modified)),
            ("Duration", format::duration(meta.duration)),
        ] {
            lines.push(Line::from(vec![Span::styled(format!("{label}: "), fg(P.muted)), Span::raw(value)]));
        }
        lines
    }
}

impl Pane for Picker {
    fn name(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.name)
    }

    fn footer(&self) -> Footer {
        Footer::keys(match &self.mode {
            Mode::Rows if self.search.is_empty() => "enter: open, tab: actions, esc: close".to_owned(),
            Mode::Rows => {
                let enter = if self.chosen().is_some() { "open" } else { "create" };
                format!("enter: {enter}, esc: clear")
            }
            Mode::Details(_) => "esc: back".to_owned(),
            Mode::Popup(popup, _) => popup.keys().to_owned(),
        })
    }

    fn render(&mut self, buffer: &mut Buffer, window: Rect) {
        if let Mode::Details(offset) = self.mode {
            let lines = fitted(window, |columns| self.details(columns), Vec::len);
            self.mode = Mode::Details(draw_rows(buffer, window, lines.len(), offset, |row| lines[row].clone()));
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
            if let Mode::Popup(popup, _) = &mut self.mode {
                popup.draw(buffer, window, (list.x + MARKER_WIDTH, list.y));
            }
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
        if let (Mode::Popup(popup, _), Some(row)) = (&mut self.mode, row) {
            popup.draw(buffer, window, (list.x + MARKER_WIDTH, list.y + row as u16));
        }
    }

    fn handle_key(&mut self, key: KeyEvent, visible: usize) -> Command {
        let toggle = key.code == KeyCode::Char('s') && key.modifiers == KeyModifiers::CONTROL;
        match &mut self.mode {
            Mode::Rows | Mode::Details(_) if toggle => Command::Back,
            Mode::Rows => self.rows_key(key, visible),
            Mode::Popup(popup, step) => {
                let step = *step;
                match popup.handle_key(key) {
                    Outcome::Chose(at) => return self.chose(at, step),
                    Outcome::Gave(text) => return self.rename(&text),
                    Outcome::Back => self.back(step),
                    Outcome::None => {}
                }
                Command::None
            }
            Mode::Details(_) => {
                match key.code {
                    KeyCode::Esc => self.mode = Mode::Rows,
                    KeyCode::Up => self.scroll(-1, visible),
                    KeyCode::Down => self.scroll(1, visible),
                    KeyCode::PageUp => self.scroll(-(visible.max(1) as isize), visible),
                    KeyCode::PageDown => self.scroll(visible.max(1) as isize, visible),
                    _ => {}
                }
                Command::None
            }
        }
    }

    fn takes_text(&self) -> bool {
        match &self.mode {
            Mode::Rows => true,
            Mode::Popup(popup, _) => popup.takes_text(),
            Mode::Details(_) => false,
        }
    }

    fn takes_input(&self) -> bool {
        matches!(self.mode, Mode::Popup(_, Step::Rename))
    }

    fn paste(&mut self, text: &str) -> bool {
        match &mut self.mode {
            Mode::Rows => self.narrow(|picker| picker.search.paste(text)),
            Mode::Popup(popup, _) => popup.paste(text),
            Mode::Details(_) => {}
        }
        false
    }

    fn wheel(&mut self, _x: u16, _y: u16, rows: isize, window: Rect) -> Option<KeyEvent> {
        self.scroll(rows, usize::from(window.height));
        None
    }

    fn refuse(&mut self, text: &str) -> bool {
        let Mode::Popup(popup, Step::Rename) = &mut self.mode else {
            return false;
        };
        popup.error = Some(text.to_owned());
        true
    }

    fn tick(&mut self, runtime: &Runtime) {
        self.saving = runtime.saving();
    }
}
