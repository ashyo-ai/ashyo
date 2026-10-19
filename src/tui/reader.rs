use std::ops::Range;

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::Line;

use super::format::{clusters, width};
use super::scroll::{box_columns, draw_rows, fitted, moved};
use super::theme::P;

#[cfg(test)]
thread_local! {
    pub static FITTED_PROMPTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

type Size = (u16, u16);

pub type Built = (Vec<Line<'static>>, Option<usize>, Vec<Range<usize>>);

#[derive(Default)]
pub struct Rows {
    size: Option<Size>,
    pub lines: Vec<Line<'static>>,
    pub cursor: Option<usize>,
    pub ranges: Vec<Range<usize>>,
}

impl Rows {
    pub fn fitted(window: Rect, build: impl FnMut(usize) -> Built) -> Rows {
        #[cfg(test)]
        FITTED_PROMPTS.with(|count| count.set(count.get() + 1));
        let (lines, cursor, ranges) = fitted(window, build, |(lines, _, ranges)| lines.len() + ranges.len());
        Rows { size: Some((window.width, window.height)), lines, cursor, ranges }
    }

    pub fn fits(&self, window: Rect) -> bool {
        self.size == Some((window.width, window.height))
    }

    pub fn stale(&mut self) {
        self.size = None;
    }

    pub fn total(&self) -> usize {
        self.lines.len() + self.ranges.len()
    }

    pub fn draw(&self, buffer: &mut Buffer, window: Rect, text: &str, offset: usize) -> usize {
        draw_rows(buffer, window, self.total(), offset, |row| match row.checked_sub(self.lines.len()) {
            Some(at) => Line::raw(&text[self.ranges[at].clone()]),
            None => self.lines[row].clone(),
        })
    }
}

pub fn scrolled(offset: usize, key: KeyEvent, visible: usize) -> Option<usize> {
    let page = visible.max(1) as isize;
    let rows = match key.code {
        KeyCode::Up => -1,
        KeyCode::Down => 1,
        KeyCode::PageUp => -page,
        KeyCode::PageDown => page,
        KeyCode::Home => return Some(0),
        KeyCode::End => return Some(usize::MAX),
        _ => return None,
    };
    Some(offset.saturating_add_signed(rows))
}

#[derive(Default)]
pub struct Reader {
    pub offset: usize,
    selection: Option<((usize, usize), (usize, usize))>,
    pub rows: Rows,
}

impl Reader {
    fn selection(&self) -> Option<Range<usize>> {
        let (anchor, head) = self.selection.filter(|(anchor, head)| anchor != head)?;
        Some(anchor.0.min(head.0)..anchor.1.max(head.1))
    }

    pub fn selected<'a>(&self, text: &'a str) -> Option<&'a str> {
        self.selection().map(|range| &text[range])
    }

    pub fn clear(&mut self) {
        self.selection = None;
    }

    pub fn select_all(&mut self, text: &str) {
        let end = text.len();
        self.selection = Some(((0, 0), (end, end)));
    }

    fn char_at(&self, text: &str, (x, y): (u16, u16), window: Rect, clamped: bool) -> Option<(usize, usize)> {
        let (top, total) = (self.rows.lines.len(), self.rows.total());
        let offset = self.offset.min(total.saturating_sub(usize::from(window.height)));
        let row = offset + usize::from(y.saturating_sub(window.y));
        let row = if clamped { row.clamp(top, total.saturating_sub(1)) } else { row };
        let range = self.rows.ranges.get(row.checked_sub(top)?)?;
        let column = usize::from(x.saturating_sub(window.x));
        let mut taken = 0;
        let found = clusters(&text[range.clone()]).find(|&(_, cluster_width)| {
            taken += cluster_width;
            taken > column
        });
        Some(
            found.map_or((range.end, range.end), |(cluster, _)| {
                (range.start + cluster.start, range.start + cluster.end)
            }),
        )
    }

    pub fn select_at(&mut self, text: &str, x: u16, y: u16, window: Rect) -> bool {
        self.selection = None;
        if !window.contains(Position::new(x, y)) {
            return false;
        }
        self.selection = self.char_at(text, (x, y), window, false).map(|at| (at, at));
        self.selection.is_some()
    }

    pub fn extend_to(&mut self, text: &str, x: u16, y: u16, window: Rect) {
        let Some((anchor, _)) = self.selection else {
            return;
        };
        let y = if y >= window.bottom() {
            self.offset = moved(self.offset, 1, usize::from(window.height), self.rows.total());
            window.bottom().saturating_sub(1)
        } else if y < window.y {
            self.offset = self.offset.saturating_sub(1);
            window.y
        } else {
            y
        };
        if let Some(head) = self.char_at(text, (x, y), window, true) {
            self.selection = Some((anchor, head));
        }
    }

    pub fn draw(&mut self, buffer: &mut Buffer, window: Rect, text: &str) {
        self.offset = self.rows.draw(buffer, window, text, self.offset);
    }

    pub fn shown(&self, window: Rect) -> Range<usize> {
        let top = self.rows.lines.len();
        let first = self.offset.saturating_sub(top);
        let last = (self.offset + usize::from(window.height)).saturating_sub(top).min(self.rows.ranges.len());
        match self.rows.ranges.get(first..last) {
            Some([start, .., end]) => start.start..end.end,
            Some([only]) => only.clone(),
            _ => 0..0,
        }
    }

    pub fn paint(&self, buffer: &mut Buffer, window: Rect, text: &str, span: Range<usize>, style: Style) {
        let top = self.rows.lines.len();
        let columns = usize::from(box_columns(window, self.rows.total()));
        for y in 0..usize::from(window.height) {
            let Some(range) = (self.offset + y).checked_sub(top).and_then(|at| self.rows.ranges.get(at)) else {
                continue;
            };
            if range.end <= span.start || range.start >= span.end {
                continue;
            }
            let (start, end) = (span.start.clamp(range.start, range.end), span.end.clamp(range.start, range.end));
            let from = width(&text[range.start..start]).min(columns);
            let to = width(&text[range.start..end]).min(columns);
            if from < to {
                let cells = Rect::new(window.x + from as u16, window.y + y as u16, (to - from) as u16, 1);
                buffer.set_style(cells, style);
            }
        }
    }

    pub fn paint_selection(&self, buffer: &mut Buffer, window: Rect, text: &str) {
        if let Some(selected) = self.selection() {
            self.paint(buffer, window, text, selected, Style::new().bg(P.selection));
        }
    }
}
