use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;

use super::format::wrap_words;
use super::theme::{P, fg};

pub const PAD: u16 = 1;

const BAR: u16 = 1;

pub const LIST_CHROME: u16 = 2 * PAD + BAR;

const BAR_GUTTER: u16 = 2;

pub fn box_columns(window: Rect, total: usize) -> u16 {
    if total > usize::from(window.height) { window.width.saturating_sub(BAR_GUTTER) } else { window.width }
}

pub fn list_columns(window: Rect, total: usize) -> u16 {
    box_columns(window, total).saturating_sub(2 * PAD)
}

pub fn fitted<R>(window: Rect, mut build: impl FnMut(usize) -> R, len: impl Fn(&R) -> usize) -> R {
    let whole = build(usize::from(window.width));
    if len(&whole) <= usize::from(window.height) {
        return whole;
    }
    build(usize::from(window.width.saturating_sub(BAR_GUTTER)))
}

pub const WHEEL_STEP: isize = 3;

pub fn scrollbar(buffer: &mut Buffer, area: Rect, offset: usize, total: usize) {
    let visible = area.height as usize;
    if visible == 0 || total <= visible || area.width == 0 {
        return;
    }
    let length = (visible * visible / total).max(1);
    let start = offset * (visible - length) / (total - visible);
    for row in start..start + length {
        buffer[(area.right() - 1, area.y + row as u16)].set_symbol("█").set_style(fg(P.accent));
    }
}

pub fn draw_list(
    buffer: &mut Buffer,
    area: Rect,
    lines: &[Line],
    offset: usize,
    highlight: Option<(usize, Style)>,
    boxed: bool,
) {
    let shown = lines.get(offset..).unwrap_or_default();
    draw_window(buffer, area, (shown, lines.len()), offset, highlight, boxed);
}

pub fn draw_window(
    buffer: &mut Buffer,
    area: Rect,
    (lines, total): (&[Line], usize),
    offset: usize,
    highlight: Option<(usize, Style)>,
    boxed: bool,
) {
    let visible = usize::from(area.height);
    let fill = if boxed { box_columns(area, total) } else { area.width.saturating_sub(BAR) };
    for (row, line) in lines.iter().take(visible).enumerate() {
        let y = area.y + row as u16;
        buffer.set_line(area.x + PAD, y, line, fill.saturating_sub(2 * PAD));
        if let Some((_, style)) = highlight.filter(|&(at, _)| at == offset + row) {
            buffer.set_style(Rect::new(area.x, y, fill, 1), style);
        }
    }
    scrollbar(buffer, area, offset, total);
}

pub fn draw_empty(buffer: &mut Buffer, area: Rect, why: &str) {
    let text = area.width.saturating_sub(2 * PAD);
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
    let text = box_columns(window, total);
    for (i, row) in (offset..total).take(visible).enumerate() {
        buffer.set_line(window.x, window.y + i as u16, &line(row), text);
    }
    scrollbar(buffer, window, offset, total);
    offset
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

pub fn drag_row(cursor: usize, offset: usize, visible: usize, total: usize) -> usize {
    if visible == 0 || total == 0 {
        return cursor;
    }
    cursor.clamp(offset, (offset + visible - 1).min(total - 1))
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
