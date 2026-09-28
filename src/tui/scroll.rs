
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::theme::{P, fg};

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
