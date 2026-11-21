use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::{Clear, Widget};

use super::format::{width, wrap_words};
use super::theme::{self, P, fg};

pub const PAD: u16 = 1;

pub const LIST_CHROME: u16 = 2 * PAD;

pub fn list_columns(window: Rect) -> u16 {
    window.width.saturating_sub(LIST_CHROME)
}

pub const WHEEL_STEP: isize = 3;

pub fn draw_list(buffer: &mut Buffer, area: Rect, lines: &[Line], offset: usize, highlight: Option<(usize, Style)>) {
    draw_window(buffer, area, lines.get(offset..).unwrap_or_default(), offset, highlight);
}

pub fn draw_window(buffer: &mut Buffer, area: Rect, lines: &[Line], offset: usize, highlight: Option<(usize, Style)>) {
    for (row, line) in lines.iter().take(usize::from(area.height)).enumerate() {
        let y = area.y + row as u16;
        buffer.set_line(area.x + PAD, y, line, list_columns(area));
        if let Some((_, style)) = highlight.filter(|&(at, _)| at == offset + row) {
            buffer.set_style(Rect { y, height: 1, ..area }, style);
        }
    }
}

pub fn cover(buffer: &mut Buffer, area: Rect, fill: Color) {
    let edges = [area.x.checked_sub(1), area.right().checked_sub(1)].into_iter().flatten();
    for (x, y) in edges.flat_map(|x| (area.top()..area.bottom()).map(move |y| (x, y))) {
        if width(buffer[(x, y)].symbol()) > 1 {
            buffer.set_string(x, y, "  ", buffer[(x, y)].style());
        }
    }
    Clear.render(area, buffer);
    buffer.set_style(area, theme::screen().bg(fill));
}

pub fn draw_empty(buffer: &mut Buffer, area: Rect, why: &str) {
    let text = list_columns(area);
    let lines = wrap_words(why, usize::from(text));
    for (i, line) in lines.iter().take(usize::from(area.height)).enumerate() {
        let line = Line::styled(line.clone(), fg(P.muted));
        buffer.set_line(area.x + PAD, area.y + i as u16, &line, text);
    }
}

pub fn draw_rows<'a>(
    buffer: &mut Buffer,
    window: Rect,
    total: usize,
    offset: usize,
    line: impl Fn(usize) -> Line<'a>,
) -> usize {
    let visible = usize::from(window.height);
    let offset = offset.min(total.saturating_sub(visible));
    for (i, row) in (offset..total).take(visible).enumerate() {
        buffer.set_line(window.x, window.y + i as u16, &line(row), window.width);
    }
    offset
}

pub fn row_at(list: Rect, offset: usize, x: u16, y: u16) -> Option<usize> {
    list.contains(Position::new(x, y)).then(|| offset + usize::from(y - list.y))
}

pub fn moved(offset: usize, rows: isize, visible: usize, total: usize) -> usize {
    offset.saturating_add_signed(rows).min(total.saturating_sub(visible))
}

pub fn follow_row(offset: usize, cursor: usize, visible: usize, total: usize) -> usize {
    if visible == 0 {
        return 0;
    }
    let offset = offset.min(cursor).max((cursor + 1).saturating_sub(visible));
    offset.min(total.saturating_sub(visible))
}

pub fn scrolled(offset: usize, cursor: usize, rows: isize, visible: usize, total: usize) -> (usize, usize) {
    let offset = moved(offset, rows, visible, total);
    if visible == 0 || total == 0 {
        return (offset, cursor);
    }
    (offset, cursor.clamp(offset, (offset + visible - 1).min(total - 1)))
}

pub fn nearest_row(index: usize, direction: isize, total: usize, selectable: impl Fn(usize) -> bool) -> usize {
    if total == 0 {
        return 0;
    }
    let index = index.min(total - 1);
    if selectable(index) {
        return index;
    }
    let step: isize = if direction < 0 { -1 } else { 1 };
    let walk = |from: usize, step: isize| {
        let mut at = from.checked_add_signed(step);
        while let Some(i) = at.filter(|&i| i < total) {
            if selectable(i) {
                return Some(i);
            }
            at = i.checked_add_signed(step);
        }
        None
    };
    walk(index, step).or_else(|| walk(index, -step)).unwrap_or(index)
}
