use std::cell::RefCell;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::format::{clusters, width, wrap_ranges};
use super::theme::P;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditKind {
    Word,
    Space,
    Delete,
    Other,
}

static CHANGES: AtomicU64 = AtomicU64::new(0);

fn change() -> u64 {
    CHANGES.fetch_add(1, Ordering::Relaxed) + 1
}

type Laid = (u64, usize, Vec<Range<usize>>);

#[cfg(test)]
thread_local! {
    pub static LAID_TEXTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Debug, Clone, Default)]
pub struct Editor {
    text: String,
    cursor: usize,
    anchor: Option<usize>,
    width: Option<usize>,
    changed: u64,
    laid: RefCell<Vec<Laid>>,
}

impl PartialEq for Editor {
    fn eq(&self, other: &Editor) -> bool {
        (&self.text, self.cursor, self.anchor, self.width) == (&other.text, other.cursor, other.anchor, other.width)
    }
}

impl Eq for Editor {}

fn space(c: char) -> bool {
    c.is_whitespace()
}

pub fn line_breaks(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

pub fn inserted(key: &KeyEvent) -> Option<char> {
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        KeyCode::Enter if alt || key.modifiers.contains(KeyModifiers::SHIFT) => Some('\n'),
        KeyCode::Char('j') if control && !alt => Some('\n'),
        KeyCode::Char(c) if !control && !alt => Some(c),
        _ => None,
    }
}

impl Editor {
    pub fn new(text: impl Into<String>) -> Editor {
        let text = text.into();
        Editor { cursor: text.len(), text, changed: change(), ..Editor::default() }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn changed(&self) -> u64 {
        self.changed
    }

    pub fn take(&mut self) -> String {
        self.cursor = 0;
        self.anchor = None;
        self.changed = change();
        std::mem::take(&mut self.text)
    }

    pub fn set(&mut self, text: String, cursor: usize) {
        self.cursor = cursor.min(text.len());
        self.text = text;
        self.anchor = None;
        self.changed = change();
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
        self.changed = change();
        true
    }

    pub fn insert_str(&mut self, text: &str) {
        self.delete_selection();
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
        self.anchor = None;
        self.changed = change();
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
        clusters(&self.text[..at]).next_back().map_or(at, |(cluster, _)| cluster.start)
    }

    fn next_boundary(&self, at: usize) -> usize {
        clusters(&self.text[at..]).next().map_or(at, |(cluster, _)| at + cluster.end)
    }

    fn word_forward(&self, at: usize) -> usize {
        let rest = &self.text[at..];
        let word = rest.find(|c| !space(c)).unwrap_or(rest.len());
        let end = rest[word..].find(space).map_or(rest.len(), |end| word + end);
        at + end
    }

    fn word_backward(&self, at: usize) -> usize {
        let before = &self.text[..at];
        let word = before.trim_end_matches(space);
        word.rfind(space).map_or(0, |i| i + word[i..].chars().next().map_or(1, char::len_utf8))
    }

    fn laid<R>(&self, width: usize, read: impl FnOnce(&[Range<usize>]) -> R) -> R {
        let mut laid = self.laid.borrow_mut();
        laid.retain(|&(changed, ..)| changed == self.changed);
        let at = match laid.iter().position(|&(_, at, _)| at == width) {
            Some(at) => at,
            None => {
                #[cfg(test)]
                LAID_TEXTS.with(|count| count.set(count.get() + 1));
                if laid.len() > 1 {
                    laid.remove(0);
                }
                laid.push((self.changed, width, wrap_ranges(&self.text, width)));
                laid.len() - 1
            }
        };
        read(&laid[at].2)
    }

    pub fn layout(&self, width: usize) -> Vec<Range<usize>> {
        self.laid(width, <[Range<usize>]>::to_vec)
    }

    pub fn rows(&self, width: usize) -> usize {
        self.laid(width, <[Range<usize>]>::len)
    }

    pub fn place(&self, width: usize, at: usize) -> (usize, usize) {
        let (row, range) = self.laid(width, |rows| {
            let row = rows.iter().rposition(|range| range.start <= at).unwrap_or(0);
            (row, rows[row].clone())
        });
        let end = at.clamp(range.start, range.end);
        (row, self::width(&self.text[range.start..end]))
    }

    pub fn cursor_row(&self, width: usize) -> usize {
        self.place(width, self.cursor).0
    }

    pub fn position(&self, width: usize, row: usize, column: usize) -> usize {
        let Some(range) = self.laid(width, |rows| rows.get(row).cloned()) else {
            return self.text.len();
        };
        let mut at = range.start;
        let mut taken = 0;
        for (cluster, cluster_width) in clusters(&self.text[range.clone()]) {
            if taken + cluster_width > column {
                break;
            }
            taken += cluster_width;
            at = range.start + cluster.end;
        }
        at
    }

    pub fn vertical(&self, down: bool, step: usize) -> usize {
        let width = self.width.unwrap_or(usize::MAX);
        let (row, column) = self.place(width, self.cursor);
        let rows = self.rows(width);
        match (down, row) {
            (false, 0) => 0,
            (false, row) => self.position(width, row.saturating_sub(step), column),
            (true, row) if row + 1 >= rows => self.text.len(),
            (true, row) => self.position(width, (row + step).min(rows - 1), column),
        }
    }

    pub fn line_bounds(&self) -> (usize, usize) {
        let start = self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
        let end = self.text[self.cursor..].find('\n').map_or(self.text.len(), |i| self.cursor + i);
        (start, end)
    }

    pub fn go(&mut self, to: usize, select: bool) {
        if select {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = to;
    }

    fn delete_to(&mut self, to: usize) {
        if self.delete_selection() {
            return;
        }
        let range = self.cursor.min(to)..self.cursor.max(to);
        self.text.replace_range(range.clone(), "");
        self.cursor = range.start;
        self.anchor = None;
        self.changed = change();
    }

    pub fn insertion(&self) -> (usize, &str) {
        let range = self.selection().unwrap_or(self.cursor..self.cursor);
        (range.start, &self.text[range.end..])
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Option<EditKind> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let word = control || alt;
        if let Some(c) = inserted(&key) {
            self.insert_str(c.encode_utf8(&mut [0; 4]));
            return Some(if space(c) { EditKind::Space } else { EditKind::Word });
        }
        match key.code {
            KeyCode::Char('a') if control && !alt && !shift => {
                self.anchor = Some(0);
                self.cursor = self.text.len();
            }
            KeyCode::Char('h') if control && !alt => {
                let to = self.previous_boundary(self.cursor);
                self.delete_to(to);
                return Some(EditKind::Delete);
            }
            KeyCode::Backspace => {
                let to = if word { self.word_backward(self.cursor) } else { self.previous_boundary(self.cursor) };
                self.delete_to(to);
                return Some(EditKind::Delete);
            }
            KeyCode::Delete => {
                let to = if word { self.word_forward(self.cursor) } else { self.next_boundary(self.cursor) };
                self.delete_to(to);
                return Some(EditKind::Delete);
            }
            KeyCode::Left => {
                let to = if word { self.word_backward(self.cursor) } else { self.previous_boundary(self.cursor) };
                self.go(to, shift);
            }
            KeyCode::Right => {
                let to = if word { self.word_forward(self.cursor) } else { self.next_boundary(self.cursor) };
                self.go(to, shift);
            }
            KeyCode::Up if !word => self.go(self.vertical(false, 1), shift),
            KeyCode::Down if !word => self.go(self.vertical(true, 1), shift),
            KeyCode::Home if !word && !shift => self.go(self.line_bounds().0, false),
            KeyCode::End if !word && !shift => self.go(self.line_bounds().1, false),
            _ => return None,
        }
        Some(EditKind::Other)
    }

    pub fn masked(&self) -> Editor {
        let bullets = |at: usize| self.text[..at].chars().count() * '•'.len_utf8();
        Editor {
            text: "•".repeat(self.text.chars().count()),
            cursor: bullets(self.cursor),
            anchor: self.anchor.map(bullets),
            width: self.width,
            ..Editor::default()
        }
    }

    pub fn row(&self, range: Range<usize>, cursor: bool) -> Line<'static> {
        let selection = self.selection().unwrap_or(0..0);
        let reversed = Style::new().add_modifier(Modifier::REVERSED);
        let selected = Style::new().bg(P.selection);
        let mut spans: Vec<Span<'static>> = Vec::new();
        for (cluster, _) in clusters(&self.text[range.clone()]) {
            let at = range.start + cluster.start;
            let style = if cursor && at == self.cursor {
                reversed
            } else if selection.contains(&at) {
                selected
            } else {
                Style::new()
            };
            spans.push(Span::styled(
                self.text[range.start + cluster.start..range.start + cluster.end].to_owned(),
                style,
            ));
        }
        if cursor && self.cursor == range.end && !self.cursor_starts_next(range.end) {
            spans.push(Span::styled(" ", reversed));
        }
        Line::from(spans)
    }

    fn cursor_starts_next(&self, at: usize) -> bool {
        let Some(width) = self.width else {
            return false;
        };
        self.laid(width, |rows| rows.windows(2).any(|pair| pair[0].end == at && pair[1].start == at))
    }
}
