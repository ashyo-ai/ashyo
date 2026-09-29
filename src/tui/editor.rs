//! The composer's keys and word wrap; readline's chords bound to nothing.

use std::ops::Range;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::format::{char_width, width, wrap_ranges};
use super::theme::P;

/// As the composer's undo coalesces it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditKind {
    Word,
    /// A typed space or a newline, which belongs to the word before it.
    Space,
    Delete,
    /// Anything else: a move, a selection, a paste, a cut, a reset.
    Other,
}

/// The cursor is a byte offset always on a character boundary.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Editor {
    text: String,
    cursor: usize,
    anchor: Option<usize>,
    /// The up and down keys move through wrapped rows; none moves by line.
    width: Option<usize>,
}

fn space(c: char) -> bool {
    c.is_whitespace()
}

impl Editor {
    /// The cursor at its end.
    pub fn new(text: impl Into<String>) -> Editor {
        let text = text.into();
        Editor {
            cursor: text.len(),
            text,
            ..Editor::default()
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn take(&mut self) -> String {
        self.cursor = 0;
        self.anchor = None;
        std::mem::take(&mut self.text)
    }

    pub fn set(&mut self, text: String, cursor: usize) {
        self.cursor = cursor.min(text.len());
        self.text = text;
        self.anchor = None;
    }

    pub fn set_width(&mut self, width: usize) {
        self.width = Some(width.max(1));
    }

    pub fn selection(&self) -> Option<Range<usize>> {
        let anchor = self.anchor.filter(|&anchor| anchor != self.cursor)?;
        Some(anchor.min(self.cursor)..anchor.max(self.cursor))
    }

    pub fn selected_text(&self) -> Option<&str> {
        self.selection().map(|range| &self.text[range])
    }

    pub fn clear_selection(&mut self) {
        self.anchor = None;
    }

    pub fn delete_selection(&mut self) -> bool {
        let Some(range) = self.selection() else {
            return false;
        };
        self.text.replace_range(range.clone(), "");
        self.cursor = range.start;
        self.anchor = None;
        true
    }

    /// In place of the selection.
    pub fn insert_str(&mut self, text: &str) {
        self.delete_selection();
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
        self.anchor = None;
    }

    pub fn begin_selection(&mut self, at: usize) {
        self.cursor = at.min(self.text.len());
        self.anchor = Some(self.cursor);
    }

    pub fn extend_selection(&mut self, at: usize) {
        if self.anchor.is_none() {
            self.anchor = Some(self.cursor);
        }
        self.cursor = at.min(self.text.len());
    }

    fn previous_boundary(&self, at: usize) -> usize {
        self.text[..at].char_indices().last().map_or(at, |(i, _)| i)
    }

    fn next_boundary(&self, at: usize) -> usize {
        self.text[at..]
            .chars()
            .next()
            .map_or(at, |c| at + c.len_utf8())
    }

    /// Past the spaces, then past the word.
    fn word_forward(&self, at: usize) -> usize {
        let rest = &self.text[at..];
        let word = rest.find(|c| !space(c)).unwrap_or(rest.len());
        let end = rest[word..]
            .find(space)
            .map_or(rest.len(), |end| word + end);
        at + end
    }

    /// Before the spaces, then to the word's start.
    fn word_backward(&self, at: usize) -> usize {
        let before = &self.text[..at];
        let word = before.trim_end_matches(space);
        word.rfind(space).map_or(0, |i| {
            i + word[i..].chars().next().map_or(1, char::len_utf8)
        })
    }

    pub fn layout(&self, width: usize) -> Vec<Range<usize>> {
        wrap_ranges(&self.text, width)
    }

    pub fn rows(&self, width: usize) -> usize {
        self.layout(width).len()
    }

    pub fn place(&self, width: usize, at: usize) -> (usize, usize) {
        let rows = self.layout(width);
        let row = rows
            .iter()
            .rposition(|range| range.start <= at)
            .unwrap_or(0);
        let range = &rows[row];
        let end = at.clamp(range.start, range.end);
        (row, self::width(&self.text[range.start..end]))
    }

    /// From 0.
    pub fn cursor_row(&self, width: usize) -> usize {
        self.place(width, self.cursor).0
    }

    /// The row's end past its last character, and the text's past its last row.
    pub fn position(&self, width: usize, row: usize, column: usize) -> usize {
        let rows = self.layout(width);
        let Some(range) = rows.get(row) else {
            return self.text.len();
        };
        let mut at = range.start;
        let mut taken = 0;
        for c in self.text[range.clone()].chars() {
            let c_width = char_width(c);
            if taken + c_width > column {
                break;
            }
            taken += c_width;
            at += c.len_utf8();
        }
        at
    }

    /// Keeping its column.
    fn vertical(&self, down: bool) -> usize {
        let width = self.width.unwrap_or(usize::MAX);
        let (row, column) = self.place(width, self.cursor);
        let rows = self.rows(width);
        match (down, row) {
            (false, 0) => 0,
            (false, row) => self.position(width, row - 1, column),
            (true, row) if row + 1 >= rows => self.text.len(),
            (true, row) => self.position(width, row + 1, column),
        }
    }

    fn line_bounds(&self) -> (usize, usize) {
        let start = self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
        let end = self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |i| self.cursor + i);
        (start, end)
    }

    /// Extending the selection if `select`, else taking it down.
    fn go(&mut self, to: usize, select: bool) {
        if select {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = to;
    }

    /// The selection instead when there is one.
    fn delete_to(&mut self, to: usize) {
        if self.delete_selection() {
            return;
        }
        let range = self.cursor.min(to)..self.cursor.max(to);
        self.text.replace_range(range.clone(), "");
        self.cursor = range.start;
        self.anchor = None;
    }

    /// The composer's edit for `key`; none for a key bound to nothing.
    pub fn handle_key(&mut self, key: KeyEvent) -> Option<EditKind> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let word = control || alt;
        match key.code {
            KeyCode::Enter if shift || alt => {
                self.insert_str("\n");
                return Some(EditKind::Space);
            }
            KeyCode::Char('j') if control && !alt => {
                self.insert_str("\n");
                return Some(EditKind::Space);
            }
            KeyCode::Char('a') if control && !alt && !shift => {
                self.anchor = Some(0);
                self.cursor = self.text.len();
            }
            KeyCode::Char('h') if control && !alt => {
                let to = self.previous_boundary(self.cursor);
                self.delete_to(to);
                return Some(EditKind::Delete);
            }
            KeyCode::Char(c) if !control && !alt => {
                self.insert_str(c.encode_utf8(&mut [0; 4]));
                return Some(if space(c) {
                    EditKind::Space
                } else {
                    EditKind::Word
                });
            }
            KeyCode::Backspace => {
                let to = if word {
                    self.word_backward(self.cursor)
                } else {
                    self.previous_boundary(self.cursor)
                };
                self.delete_to(to);
                return Some(EditKind::Delete);
            }
            KeyCode::Delete => {
                let to = if word {
                    self.word_forward(self.cursor)
                } else {
                    self.next_boundary(self.cursor)
                };
                self.delete_to(to);
                return Some(EditKind::Delete);
            }
            KeyCode::Left => {
                let to = if word {
                    self.word_backward(self.cursor)
                } else {
                    self.previous_boundary(self.cursor)
                };
                self.go(to, shift);
            }
            KeyCode::Right => {
                let to = if word {
                    self.word_forward(self.cursor)
                } else {
                    self.next_boundary(self.cursor)
                };
                self.go(to, shift);
            }
            KeyCode::Up if !word => self.go(self.vertical(false), shift),
            KeyCode::Down if !word => self.go(self.vertical(true), shift),
            KeyCode::Home if !word && !shift => self.go(self.line_bounds().0, false),
            KeyCode::End if !word && !shift => self.go(self.line_bounds().1, false),
            _ => return None,
        }
        Some(EditKind::Other)
    }

    /// Each character a bullet, the cursor and the selection on the same characters.
    pub fn masked(&self) -> Editor {
        let bullets = |at: usize| self.text[..at].chars().count() * '•'.len_utf8();
        Editor {
            text: "•".repeat(self.text.chars().count()),
            cursor: bullets(self.cursor),
            anchor: self.anchor.map(bullets),
            width: self.width,
        }
    }

    /// The cell under the cursor reversed if `cursor` and it is in the row.
    pub fn row(&self, range: Range<usize>, cursor: bool) -> Line<'static> {
        let selection = self.selection().unwrap_or(0..0);
        let reversed = Style::new().add_modifier(Modifier::REVERSED);
        let selected = Style::new().bg(P.selection);
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut at = range.start;
        for c in self.text[range.clone()].chars() {
            let style = if cursor && at == self.cursor {
                reversed
            } else if selection.contains(&at) {
                selected
            } else {
                Style::new()
            };
            spans.push(Span::styled(c.to_string(), style));
            at += c.len_utf8();
        }
        if cursor && self.cursor == range.end && !self.cursor_starts_next(range.end) {
            spans.push(Span::styled(" ", reversed));
        }
        Line::from(spans)
    }

    /// So the cursor there is drawn on the next row.
    fn cursor_starts_next(&self, at: usize) -> bool {
        let width = self.width.unwrap_or(usize::MAX);
        let rows = self.layout(width);
        rows.windows(2)
            .any(|pair| pair[0].end == at && pair[1].start == at)
    }
}
