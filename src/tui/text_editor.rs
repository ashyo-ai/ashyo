use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};

use super::composer::Composer;
use super::editor::{EditKind, Editor, line_breaks};
use super::popup::{Outcome, Popup, draw_field};
use super::scroll::moved;
use super::settings::UNSAVED_CHANGES;

pub const KEYS: &str = "ctrl+s: save, ctrl+u: undo, ctrl+r: redo, esc: close";

pub const SELECTED_KEYS: &str = "ctrl+c: copy, ctrl+x: cut, esc: clear";

pub const CLOSING: &str = "Closing will discard the current changes unless you save them first.";

pub const ANSWERS: [&str; 3] = ["Discard and close", "Save then close", "Cancel"];

const DISCARD: usize = 0;

const SAVE: usize = 1;

pub enum Typed {
    None,
    Save,
    Close,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextEditor {
    pub title: String,
    pub key: Option<&'static str>,
    pub composer: Composer,
    original: String,
    pub asking: Option<Popup>,
    pub offset: usize,
    area: Rect,
    columns: usize,
}

impl TextEditor {
    pub fn new(title: String, key: Option<&'static str>, text: String) -> TextEditor {
        let mut composer = Composer::default();
        composer.editor = Editor::new(text.clone());
        TextEditor {
            title,
            key,
            composer,
            original: text,
            asking: None,
            offset: 0,
            area: Rect::default(),
            columns: usize::MAX,
        }
    }

    pub fn text(&self) -> &str {
        self.composer.text()
    }

    pub fn selected_text(&self) -> Option<&str> {
        self.composer.editor.selected_text()
    }

    pub fn clear_selection(&mut self) {
        self.composer.editor.clear_selection();
    }

    pub fn cut(&mut self) -> Option<String> {
        let text = self.selected_text()?.to_owned();
        self.composer.edit(EditKind::Other, |editor| {
            editor.delete_selection();
        });
        Some(text)
    }

    pub fn paste(&mut self, text: &str) {
        let text = line_breaks(text);
        self.composer.edit(EditKind::Other, |editor| editor.insert_str(&text));
    }

    pub fn keys(&self) -> &'static str {
        match &self.asking {
            Some(popup) => popup.keys(),
            None if self.selected_text().is_some() => SELECTED_KEYS,
            None => KEYS,
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent, visible: usize) -> Typed {
        if let Some(mut popup) = self.asking.take() {
            return match popup.handle_key(key) {
                Outcome::Chose(DISCARD) => Typed::Close,
                Outcome::Chose(SAVE) => Typed::Save,
                Outcome::Chose(_) | Outcome::Back => Typed::None,
                Outcome::None | Outcome::Gave(_) => {
                    self.asking = Some(popup);
                    Typed::None
                }
            };
        }
        let chord = key.modifiers == KeyModifiers::CONTROL;
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Char('s') if chord => return Typed::Save,
            KeyCode::Esc if key.modifiers.is_empty() => {
                if self.text() == self.original {
                    return Typed::Close;
                }
                let answers = ANSWERS.map(str::to_owned).to_vec();
                self.asking = Some(Popup::choice(UNSAVED_CHANGES, Some(CLOSING.to_owned()), answers));
            }
            KeyCode::Enter if key.modifiers.is_empty() => {
                self.composer.edit(EditKind::Space, |editor| editor.insert_str("\n"));
            }
            KeyCode::Char('u') if chord => self.composer.undo(),
            KeyCode::Char('r') if chord => self.composer.redo(),
            KeyCode::Home | KeyCode::End if !alt => {
                let editor = &self.composer.editor;
                let (start, end) = editor.line_bounds();
                let to = match (key.code == KeyCode::Home, control) {
                    (true, true) => 0,
                    (false, true) => editor.text().len(),
                    (true, false) => start,
                    (false, false) => end,
                };
                self.composer.edit(EditKind::Other, |editor| editor.go(to, shift));
            }
            KeyCode::PageUp | KeyCode::PageDown if !control && !alt => {
                self.page(key.code == KeyCode::PageDown, shift, visible);
            }
            _ => {
                self.composer.handle_key(key);
            }
        }
        Typed::None
    }

    fn page(&mut self, down: bool, select: bool, visible: usize) {
        let editor = &self.composer.editor;
        let to = editor.vertical(down, visible);
        let rows = if down { visible as isize } else { -(visible as isize) };
        self.offset = moved(self.offset, rows, visible, editor.rows(self.columns));
        self.composer.edit(EditKind::Other, |editor| editor.go(to, select));
    }

    fn byte_at(&self, x: u16, y: u16) -> usize {
        let row = self.offset + usize::from(y.saturating_sub(self.area.y));
        let column = usize::from(x.saturating_sub(self.area.x));
        self.composer.editor.position(self.columns, row, column)
    }

    pub fn click(&mut self, x: u16, y: u16) -> bool {
        if self.asking.is_some() || !self.area.contains(Position::new(x, y)) {
            return false;
        }
        let at = self.byte_at(x, y);
        self.composer.edit(EditKind::Other, |editor| editor.begin_selection(at));
        true
    }

    pub fn drag(&mut self, x: u16, y: u16) {
        if self.asking.is_none() {
            let at = self.byte_at(x, y);
            self.composer.edit(EditKind::Other, |editor| editor.extend_selection(at));
        }
    }

    pub fn scroll(&mut self, rows: isize) {
        self.offset = self.composer.scroll(self.offset, rows, usize::from(self.area.height), self.columns);
    }

    pub fn render(&mut self, buffer: &mut Buffer, area: Rect) {
        self.area = area;
        (self.offset, self.columns) = draw_field(buffer, area, &mut self.composer, self.offset);
        if let Some(popup) = &mut self.asking {
            let row = self.composer.editor.cursor_row(self.columns).saturating_sub(self.offset);
            let row = row.min(usize::from(area.height).saturating_sub(1));
            popup.draw(buffer, area, (area.x, area.y + row as u16));
        }
    }
}
