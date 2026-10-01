//! Scrolling: an accent `█` thumb on a `│` border track.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;

use super::format::wrap_words;
use super::theme::{P, bold, fg};

pub const MARKER: &str = "❯ ";
pub const MARKER_WIDTH: u16 = 2;

/// The marker's columns, the blank before the bar, and the bar's.
pub const LIST_CHROME: u16 = MARKER_WIDTH + 2;

/// The blank before the bar and the bar's, which a box's rows give up only while its window scrolls.
const BAR_GUTTER: u16 = 2;

/// The columns of `window` a box's `total` rows get: all of them while they fit, less the bar's gutter once they don't.
pub fn box_columns(window: Rect, total: usize) -> u16 {
    if total > usize::from(window.height) { window.width.saturating_sub(BAR_GUTTER) } else { window.width }
}

/// Built at the window's whole width, and again narrower for the bar when that overflows it.
pub fn fitted<R>(window: Rect, mut build: impl FnMut(usize) -> R, len: impl Fn(&R) -> usize) -> R {
    let whole = build(usize::from(window.width));
    if len(&whole) <= usize::from(window.height) {
        return whole;
    }
    build(usize::from(window.width.saturating_sub(BAR_GUTTER)))
}

pub const WHEEL_STEP: isize = 3;

/// Whether the bar's cell on `row` is the thumb's rather than the track's.
fn thumb(row: usize, offset: usize, visible: usize, total: usize) -> bool {
    let length = (visible * visible / total).max(1);
    let start = if total > visible { offset * (visible - length) / (total - visible) } else { 0 };
    (start..start + length).contains(&row)
}

/// Drawn in the last column of `area`; nothing when it all fits.
pub fn scrollbar(buffer: &mut Buffer, area: Rect, offset: usize, total: usize) {
    let visible = area.height as usize;
    if visible == 0 || total <= visible || area.width == 0 {
        return;
    }
    let x = area.right() - 1;
    for row in 0..visible {
        let (symbol, style) =
            if thumb(row, offset, visible, total) { ("█", fg(P.accent)) } else { ("│", fg(P.border)) };
        buffer[(x, area.y + row as u16)].set_symbol(symbol).set_style(style);
    }
}

/// The chevron on `cursor`, the `band` style under it, the bar last; a `boxed` list's
/// rows and band run to its last column while they fit, else every list keeps the bar's gutter.
pub fn draw_list(
    buffer: &mut Buffer,
    area: Rect,
    lines: &[Line],
    offset: usize,
    cursor: Option<usize>,
    band: Option<Style>,
    boxed: bool,
) {
    let visible = usize::from(area.height);
    let spare = if boxed { area.width - box_columns(area, lines.len()) } else { BAR_GUTTER };
    let text = area.width.saturating_sub(MARKER_WIDTH + spare);
    for (i, line) in lines.iter().enumerate().skip(offset).take(visible) {
        let y = area.y + (i - offset) as u16;
        if cursor == Some(i) {
            if let Some(band) = band {
                let row = Rect::new(area.x, y, area.width.saturating_sub(spare.min(1)), 1);
                buffer.set_style(row, band);
            }
            let marker = Line::styled(MARKER, bold(P.accent));
            buffer.set_line(area.x, y, &marker, MARKER_WIDTH);
        }
        buffer.set_line(area.x + MARKER_WIDTH, y, line, text);
    }
    scrollbar(buffer, area, offset, lines.len());
}

/// Muted and wrapped where a box's rows' text goes, no bar beside it.
pub fn draw_empty(buffer: &mut Buffer, area: Rect, why: &str) {
    let text = area.width.saturating_sub(MARKER_WIDTH);
    let lines = wrap_words(why, usize::from(text));
    for (i, line) in lines.iter().take(usize::from(area.height)).enumerate() {
        let line = Line::styled(line.clone(), fg(P.muted));
        buffer.set_line(area.x + MARKER_WIDTH, area.y + i as u16, &line, text);
    }
}

/// Clamped so the window stays on them, the bar last past its gutter; returns the offset drawn at.
pub fn draw_lines(buffer: &mut Buffer, window: Rect, lines: &[Line], offset: usize) -> usize {
    let visible = usize::from(window.height);
    let offset = offset.min(lines.len().saturating_sub(visible));
    let text = box_columns(window, lines.len());
    for (i, line) in lines.iter().skip(offset).take(visible).enumerate() {
        buffer.set_line(window.x, window.y + i as u16, line, text);
    }
    scrollbar(buffer, window, offset, lines.len());
    offset
}

pub fn moved(offset: usize, rows: isize, visible: usize, total: usize) -> usize {
    offset.saturating_add_signed(rows).min(total.saturating_sub(visible))
}

/// Keeps `offset` while `cursor` is in the window, else the nearest bringing it to an edge.
pub fn follow_row(offset: usize, cursor: usize, visible: usize, total: usize) -> usize {
    if visible == 0 {
        return 0;
    }
    let offset = offset.min(cursor).max((cursor + 1).saturating_sub(visible));
    offset.min(total.saturating_sub(visible))
}

/// Drags the highlight along with a user-scrolled window so it never goes off screen.
pub fn drag_row(cursor: usize, offset: usize, visible: usize, total: usize) -> usize {
    if visible == 0 || total == 0 {
        return cursor;
    }
    cursor.clamp(offset, (offset + visible - 1).min(total - 1))
}

/// Looks the way the move went first (`direction` < 0 is up).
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
