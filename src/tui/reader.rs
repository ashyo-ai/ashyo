use std::collections::VecDeque;
use std::ops::Range;

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::Line;

use super::format::{clusters, fitting, width};
use super::scroll::{draw_rows, moved};
use super::theme::P;

pub type Built = (Vec<Line<'static>>, Option<usize>, Vec<Range<usize>>);

#[derive(Default)]
pub struct Rows {
    width: Option<u16>,
    pub lines: Vec<Line<'static>>,
    pub cursor: Option<usize>,
    pub ranges: VecDeque<Range<usize>>,
}

impl Rows {
    pub fn fitted(window: Rect, build: impl FnOnce(usize) -> Built) -> Rows {
        let (lines, cursor, ranges) = build(usize::from(window.width));
        Rows { width: Some(window.width), lines, cursor, ranges: ranges.into() }
    }

    pub fn fits(&self, window: Rect) -> bool {
        self.width == Some(window.width)
    }

    pub fn stale(&mut self) {
        self.width = None;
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
        let (start, end) = (self.rows.ranges.front().map_or(0, |row| row.start), text.len());
        self.selection = Some(((start, start), (end, end)));
    }

    pub fn rebase(&mut self, live: usize, cut: usize) {
        let moved = |(start, end): (usize, usize)| (start.max(live) - cut, end.max(live) - cut);
        self.selection = self.selection.map(|(anchor, head)| (moved(anchor), moved(head)));
    }

    fn char_at(&self, text: &str, (x, y): (u16, u16), window: Rect, clamped: bool) -> Option<(usize, usize)> {
        let (top, total) = (self.rows.lines.len(), self.rows.total());
        let offset = self.offset.min(total.saturating_sub(usize::from(window.height)));
        let row = offset + usize::from(y.saturating_sub(window.y));
        let row = if clamped { row.clamp(top, total.saturating_sub(1)) } else { row };
        let range = self.rows.ranges.get(row.checked_sub(top)?)?;
        let column = usize::from(x.saturating_sub(window.x));
        let at = range.start + fitting(&text[range.clone()], column);
        Some((at, clusters(&text[at..range.end]).next().map_or(at, |(cluster, _)| at + cluster.end)))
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

    pub fn shown(&self, window: Rect) -> Range<usize> {
        let top = self.rows.lines.len();
        let first = self.offset.saturating_sub(top);
        let last = (self.offset + usize::from(window.height)).saturating_sub(top).min(self.rows.ranges.len());
        let mut shown = self.rows.ranges.range(first.min(last)..last);
        match (shown.next(), shown.next_back()) {
            (Some(start), end) => start.start..end.unwrap_or(start).end,
            _ => 0..0,
        }
    }

    pub fn paint(&self, buffer: &mut Buffer, window: Rect, text: &str, span: Range<usize>, style: Style) {
        let top = self.rows.lines.len();
        let columns = usize::from(window.width);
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
