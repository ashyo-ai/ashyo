//! A text editor for the composer, the prompts, and the field values: the text and a cursor,
//! edited by key, drawn with the cursor as a reversed cell.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};

use super::format::wrap;

/// Text being edited, and the byte offset of the cursor in it, always on a character boundary.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Editor {
    text: String,
    cursor: usize,
}

impl Editor {
    /// An editor holding `text`, the cursor at its end.
    pub fn new(text: impl Into<String>) -> Editor {
        let text = text.into();
        Editor {
            cursor: text.len(),
            text,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Take the text, leaving the editor empty.
    pub fn take(&mut self) -> String {
        self.cursor = 0;
        std::mem::take(&mut self.text)
    }

    fn previous_boundary(&self) -> Option<usize> {
        self.text[..self.cursor]
            .char_indices()
            .last()
            .map(|(i, _)| i)
    }

    fn next_boundary(&self) -> Option<usize> {
        let mut chars = self.text[self.cursor..].chars();
        chars.next().map(|c| self.cursor + c.len_utf8())
    }

    fn insert(&mut self, c: char) {
        self.text.insert(self.cursor, c);
        self.cursor += c.len_utf8();
    }

    /// Apply `key`: a character is typed, Alt+Enter or Ctrl+J breaks the line, and Backspace,
    /// Delete, Left, Right, Home, End, Ctrl+U, and Ctrl+K edit as a line editor does. Returns
    /// whether the key edited or moved.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::ALT) => self.insert('\n'),
            KeyCode::Char('j') if control => self.insert('\n'),
            KeyCode::Char('u') if control => {
                let start = self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
                self.text.replace_range(start..self.cursor, "");
                self.cursor = start;
            }
            KeyCode::Char('k') if control => {
                let end = self.text[self.cursor..]
                    .find('\n')
                    .map_or(self.text.len(), |i| self.cursor + i);
                self.text.replace_range(self.cursor..end, "");
            }
            KeyCode::Char(c) if !control => self.insert(c),
            KeyCode::Backspace => {
                if let Some(start) = self.previous_boundary() {
                    self.text.replace_range(start..self.cursor, "");
                    self.cursor = start;
                }
            }
            KeyCode::Delete => {
                if let Some(end) = self.next_boundary() {
                    self.text.replace_range(self.cursor..end, "");
                }
            }
            KeyCode::Left => self.cursor = self.previous_boundary().unwrap_or(self.cursor),
            KeyCode::Right => self.cursor = self.next_boundary().unwrap_or(self.cursor),
            KeyCode::Home => {
                self.cursor = self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
            }
            KeyCode::End => {
                self.cursor = self.text[self.cursor..]
                    .find('\n')
                    .map_or(self.text.len(), |i| self.cursor + i);
            }
            _ => return false,
        }
        true
    }

    /// How many rows the text takes once wrapped to `width` columns.
    pub fn rows(&self, width: usize) -> usize {
        self.text
            .split('\n')
            .map(|line| wrap(line, width).len())
            .sum()
    }

    /// The row the cursor is on once the text is wrapped to `width` columns, from 0.
    pub fn cursor_row(&self, width: usize) -> usize {
        let mut lines: Vec<&str> = self.text[..self.cursor].split('\n').collect();
        let current = lines.pop().unwrap_or_default();
        let above: usize = lines.iter().map(|line| wrap(line, width).len()).sum();
        above + wrap(current, width).len() - 1
    }

    /// The text as lines, the cell under the cursor reversed: its character, or a space at the
    /// end of a line; each character a bullet if `masked`.
    pub fn view(&self, masked: bool) -> Text<'static> {
        if masked {
            let bullets = Editor {
                cursor: self.text[..self.cursor].chars().count() * '•'.len_utf8(),
                text: "•".repeat(self.text.chars().count()),
            };
            return bullets.view(false);
        }
        let cursor_style = Style::new().add_modifier(Modifier::REVERSED);
        let mut lines = Vec::new();
        let mut start = 0;
        for line in self.text.split('\n') {
            let end = start + line.len();
            if (start..=end).contains(&self.cursor) {
                let at = self.cursor - start;
                let under = line[at..].chars().next();
                let after = at + under.map_or(0, char::len_utf8);
                let under = under.map_or_else(|| " ".to_owned(), String::from);
                lines.push(Line::from(vec![
                    Span::raw(line[..at].to_owned()),
                    Span::styled(under, cursor_style),
                    Span::raw(line[after..].to_owned()),
                ]));
            } else {
                lines.push(Line::raw(line.to_owned()));
            }
            start = end + 1;
        }
        Text::from(lines)
    }
}
