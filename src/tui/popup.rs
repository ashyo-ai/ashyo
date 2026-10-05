use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::symbols::border;
use ratatui::text::Line;
use ratatui::widgets::{Block, Clear, Widget};

use super::composer::Composer;
use super::editor::{EditKind, Editor, inserted};
use super::format::{truncate, width, wrap_words};
use super::scroll::{MARKER_WIDTH, box_columns, draw_list, follow_row, scrollbar};
use super::theme::{self, P, band, bold, fg};

pub const KEEP: usize = 0;
pub const DELETE: usize = 1;

const BORDER: u16 = 2;
const PADDING: u16 = 1;
const BAR: usize = 2;
const DETAIL_ROWS: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    None,
    Chose(usize),
    Gave(String),
    Back,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Popup {
    pub title: Option<String>,
    pub detail: Option<String>,
    pub items: Vec<String>,
    pub cursor: usize,
    pub offset: usize,
    pub field: Option<Composer>,
    pub error: Option<String>,
    pub columns: Option<usize>,
}

impl Popup {
    pub fn menu(items: Vec<String>) -> Popup {
        Popup { title: None, detail: None, items, cursor: 0, offset: 0, field: None, error: None, columns: None }
    }

    pub fn choice(title: impl Into<String>, detail: Option<String>, items: Vec<String>) -> Popup {
        Popup { title: Some(title.into()), detail, ..Popup::menu(items) }
    }

    pub fn confirm(title: impl Into<String>, detail: Option<String>) -> Popup {
        let items = vec!["Keep".to_owned(), "Delete".to_owned()];
        Popup { cursor: KEEP, ..Popup::choice(title, detail, items) }
    }

    pub fn field(title: impl Into<String>, detail: Option<String>, text: impl Into<String>) -> Popup {
        let mut field = Composer::default();
        field.editor = Editor::new(text);
        Popup { field: Some(field), ..Popup::choice(title, detail, Vec::new()) }
    }

    pub fn takes_text(&self) -> bool {
        self.field.is_some()
    }

    pub fn keys(&self) -> &'static str {
        if self.field.is_some() { "enter: save, esc: back" } else { "↑↓: move, enter: choose, esc: back" }
    }

    pub fn paste(&mut self, text: &str) {
        if let Some(field) = &mut self.field {
            paste_line(field, text);
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Outcome {
        if let Some(field) = &mut self.field {
            if key.modifiers.is_empty() && matches!(key.code, KeyCode::Enter | KeyCode::Esc) {
                self.error = None;
            }
            return field_key(field, key);
        }
        let count = self.items.len();
        if !key.modifiers.is_empty() {
            return Outcome::None;
        }
        match key.code {
            KeyCode::Tab | KeyCode::Down if count > 0 => self.cursor = (self.cursor + 1) % count,
            KeyCode::Up if count > 0 => self.cursor = (self.cursor + count - 1) % count,
            KeyCode::Enter if self.cursor < count => return Outcome::Chose(self.cursor),
            KeyCode::Esc => return Outcome::Back,
            _ => {}
        }
        Outcome::None
    }

    pub fn draw(&mut self, buffer: &mut Buffer, container: Rect, (column, row): (u16, u16)) {
        let chrome = BORDER + 2 * PADDING;
        let cap = usize::from((container.width / 2).saturating_sub(chrome)).max(1);
        let widest = [
            self.title.as_deref().map(|title| width(title) + 2),
            self.items.iter().map(|item| width(item) + usize::from(MARKER_WIDTH)).max(),
            self.detail.as_deref().map(width),
        ];
        let mut inner = match &self.field {
            Some(_) => self
                .columns
                .map_or(cap, |columns| columns.min(usize::from(container.width.saturating_sub(chrome))).max(1)),
            None => widest.into_iter().flatten().max().unwrap_or(0).clamp(1, cap),
        };
        let count = self.field.as_ref().map_or(self.items.len(), |field| field.editor.rows(inner));
        let wrapped = self.detail.as_deref().map(|detail| wrap_words(detail, inner)).unwrap_or_default();
        let error = self.error.as_deref().map(|error| wrap_words(error, inner)).unwrap_or_default();
        let full = usize::from(BORDER) + wrapped.len().min(DETAIL_ROWS) + count.max(1) + error.len();
        let below = usize::from(container.bottom().saturating_sub(row + 1));
        let above = usize::from(row.saturating_sub(container.y));
        let least = usize::from(BORDER) + 1;
        let (top, height) = if full <= below {
            (usize::from(row) + 1, full)
        } else if full <= above {
            (usize::from(row) - full, full)
        } else if below.max(above) >= least {
            if below >= above { (usize::from(row) + 1, below) } else { (usize::from(container.y), above) }
        } else if below >= above {
            (usize::from(row), full.min(below + 1))
        } else {
            let height = full.min(above + 1);
            (usize::from(row) + 1 - height, height)
        };
        let body = height.saturating_sub(usize::from(BORDER));
        if body == 0 {
            return;
        }
        let shown = count.min(body);
        let errors = error.len().min(body - shown);
        let detail = wrapped.len().min(DETAIL_ROWS).min(body - shown - errors);
        if shown < count && self.field.is_none() {
            inner = (inner + BAR).min(cap);
        }
        let outer = inner as u16 + chrome;
        let x = column.min(container.right().saturating_sub(outer)).max(container.x);
        let area = Rect::new(x, top as u16, outer, height as u16).intersection(container);
        Clear.render(area, buffer);
        buffer.set_style(area, theme::screen());
        Block::bordered().border_set(border::ROUNDED).border_style(fg(P.border_accent)).render(area, buffer);
        let left = area.x + BORDER / 2 + PADDING;
        if let Some(title) = &self.title {
            let title = Line::styled(format!(" {} ", truncate(title, inner.saturating_sub(2))), bold(P.text));
            buffer.set_line(area.x + 2, area.y, &title, inner as u16);
        }
        let mut lines = |rows: Vec<String>, kept: usize, y: u16, color| {
            for (i, line) in cut(rows, kept, inner).into_iter().enumerate() {
                buffer.set_line(left, y + i as u16, &Line::styled(line, fg(color)), inner as u16);
            }
        };
        lines(wrapped, detail, area.y + 1, P.muted);
        let list = Rect::new(left, area.y + 1 + detail as u16, inner as u16, shown as u16);
        lines(error, errors, list.bottom(), P.error);
        if let Some(field) = &mut self.field {
            self.offset = draw_field(buffer, list, field, self.offset);
            return;
        }
        let text = usize::from(box_columns(list, count).saturating_sub(MARKER_WIDTH));
        let lines: Vec<Line> = self.items.iter().map(|item| Line::raw(truncate(item, text))).collect();
        self.offset = follow_row(self.offset, self.cursor, shown, count);
        draw_list(buffer, list, &lines, self.offset, Some(self.cursor), Some(band()), true);
    }
}

fn cut(mut rows: Vec<String>, kept: usize, columns: usize) -> Vec<String> {
    if rows.len() > kept && kept > 0 {
        let rest = rows.split_off(kept - 1).join(" ");
        rows.push(truncate(&rest, columns));
    }
    rows.truncate(kept);
    rows
}

pub fn paste_line(field: &mut Composer, text: &str) {
    field.edit(EditKind::Other, |editor| editor.insert_str(&text.replace(['\r', '\n'], " ")));
}

pub fn field_key(field: &mut Composer, key: KeyEvent) -> Outcome {
    let plain = key.modifiers.is_empty();
    match key.code {
        KeyCode::Enter if plain => Outcome::Gave(field.text().to_owned()),
        KeyCode::Esc if plain => Outcome::Back,
        _ => {
            field_edit(field, key);
            Outcome::None
        }
    }
}

pub fn field_edit(field: &mut Composer, key: KeyEvent) -> bool {
    let control = key.modifiers == KeyModifiers::CONTROL;
    match key.code {
        KeyCode::Tab | KeyCode::BackTab => false,
        KeyCode::Char('u') if control => {
            field.undo();
            true
        }
        KeyCode::Char('r') if control => {
            field.redo();
            true
        }
        _ if inserted(&key) == Some('\n') => false,
        _ => field.handle_key(key),
    }
}

fn draw_field(buffer: &mut Buffer, area: Rect, field: &mut Composer, offset: usize) -> usize {
    let visible = usize::from(area.height);
    let total = field.editor.rows(usize::from(area.width));
    let columns = usize::from(box_columns(area, total)).max(1);
    let editor = &mut field.editor;
    editor.set_width(columns);
    let rows = editor.layout(columns);
    let offset = follow_row(offset, editor.cursor_row(columns), visible, rows.len());
    for (i, range) in rows.iter().skip(offset).take(visible).enumerate() {
        buffer.set_line(area.x, area.y + i as u16, &editor.row(range.clone(), true), columns as u16 + 1);
    }
    scrollbar(buffer, area, offset, rows.len());
    offset
}
