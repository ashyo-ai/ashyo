
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;

use super::format::wrap_words;
use super::theme::{P, bold, fg};

/// The chevron before a list's chosen row, and the columns it takes on every row.
pub const MARKER: &str = "❯ ";
pub const MARKER_WIDTH: u16 = 2;

/// The columns a list keeps besides its text: the marker's, the blank before the bar, the bar's.
pub const LIST_CHROME: u16 = MARKER_WIDTH + 2;

/// The rows one wheel tick moves over every surface.
pub const WHEEL_STEP: isize = 3;

/// The bar's cell on `row` of a window of `visible` rows at `offset` into `total`: the thumb's
/// or the track's.
fn thumb(row: usize, offset: usize, visible: usize, total: usize) -> bool {
    let length = (visible * visible / total).max(1);
    let start = if total > visible {
        offset * (visible - length) / (total - visible)
    } else {
        0
    };
    (start..start + length).contains(&row)
}

/// Draw the bar of a window of `area.height` rows at `offset` into `total` in the last column of
/// `area`; nothing when it all fits.
pub fn scrollbar(buffer: &mut Buffer, area: Rect, offset: usize, total: usize) {
    let visible = area.height as usize;
    if visible == 0 || total <= visible || area.width == 0 {
        return;
    }
    let x = area.right() - 1;
    for row in 0..visible {
        let (symbol, style) = if thumb(row, offset, visible, total) {
            ("█", fg(P.accent))
        } else {
            ("│", fg(P.border))
        };
        buffer[(x, area.y + row as u16)]
            .set_symbol(symbol)
            .set_style(style);
    }
}

pub fn draw_list(
    buffer: &mut Buffer,
    area: Rect,
    lines: &[Line],
    offset: usize,
    cursor: Option<usize>,
    band: Option<Style>,
) {
    let visible = usize::from(area.height);
    let text = area.width.saturating_sub(LIST_CHROME);
    for (i, line) in lines.iter().enumerate().skip(offset).take(visible) {
        let y = area.y + (i - offset) as u16;
        if cursor == Some(i) {
            if let Some(band) = band {
                let row = Rect::new(area.x, y, area.width.saturating_sub(1), 1);
                buffer.set_style(row, band);
            }
            let marker = Line::styled(MARKER, bold(P.accent));
            buffer.set_line(area.x, y, &marker, MARKER_WIDTH);
        }
        buffer.set_line(area.x + MARKER_WIDTH, y, line, text);
    }
    scrollbar(buffer, area, offset, lines.len());
}

/// Draw why a list in `area` has no row, `why`, muted and wrapped where its rows' text goes.
pub fn draw_empty(buffer: &mut Buffer, area: Rect, why: &str) {
    let text = area.width.saturating_sub(LIST_CHROME);
    let lines = wrap_words(why, usize::from(text));
    for (i, line) in lines.iter().take(usize::from(area.height)).enumerate() {
        let line = Line::styled(line.clone(), fg(P.muted));
        buffer.set_line(area.x + MARKER_WIDTH, area.y + i as u16, &line, text);
    }
}

/// Draw `lines` in `window` from `offset`, clamped so the window stays on them, the bar in its
/// last column; returns the offset drawn at.
pub fn draw_lines(buffer: &mut Buffer, window: Rect, lines: &[Line], offset: usize) -> usize {
    let visible = usize::from(window.height);
    let offset = offset.min(lines.len().saturating_sub(visible));
    let text = window.width.saturating_sub(2);
    for (i, line) in lines.iter().skip(offset).take(visible).enumerate() {
        buffer.set_line(window.x, window.y + i as u16, line, text);
    }
    scrollbar(buffer, window, offset, lines.len());
    offset
}

/// `offset` moved by `rows`, kept inside the content.
pub fn moved(offset: usize, rows: isize, visible: usize, total: usize) -> usize {
    offset
        .saturating_add_signed(rows)
        .min(total.saturating_sub(visible))
}

/// The offset already held while `cursor` is inside the window, else the nearest bringing it back
/// to an edge.
pub fn follow_row(offset: usize, cursor: usize, visible: usize, total: usize) -> usize {
    if visible == 0 {
        return 0;
    }
    let offset = offset.min(cursor).max((cursor + 1).saturating_sub(visible));
    offset.min(total.saturating_sub(visible))
}

/// A highlight brought along by a window the user scrolled, so it is never left off screen.
pub fn drag_row(cursor: usize, offset: usize, visible: usize, total: usize) -> usize {
    if visible == 0 || total == 0 {
        return cursor;
    }
    cursor.clamp(offset, (offset + visible - 1).min(total - 1))
}

pub fn nearest_row(
    index: usize,
    direction: isize,
    total: usize,
    selectable: impl Fn(usize) -> bool,
) -> usize {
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
    walk(index, step)
        .or_else(|| walk(index, -step))
        .unwrap_or(index)
}
