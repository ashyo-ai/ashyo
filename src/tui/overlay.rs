use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::symbols::border;
use ratatui::widgets::{Clear, Widget};

use super::format::width;
use super::theme::{self, P};

fn wide(buffer: &Buffer, x: u16, y: u16) -> bool {
    width(buffer[(x, y)].symbol()) > 1
}

pub fn bordered(buffer: &mut Buffer, area: Rect) -> Rect {
    let area = area.intersection(buffer.area);
    if area.is_empty() {
        return area;
    }
    let inner = Rect::new(area.x + 1, area.y + 1, area.width.saturating_sub(2), area.height.saturating_sub(2));
    let (left, right, top, bottom) = (area.x, area.right() - 1, area.y, area.bottom() - 1);
    let set = border::ROUNDED;
    let mut edge = Vec::new();
    for y in top..=bottom {
        let row: Vec<u16> = if y == top || y == bottom { (left..=right).collect() } else { vec![left, right] };
        for x in row {
            let lead = if x > buffer.area.x && wide(buffer, x - 1, y) { x - 1 } else { x };
            let symbol = match (y == top, y == bottom, x == left, x == right) {
                (true, _, true, _) => set.top_left,
                (true, _, _, true) => set.top_right,
                (_, true, true, _) => set.bottom_left,
                (_, true, _, true) => set.bottom_right,
                (true, ..) => set.horizontal_top,
                (_, true, ..) => set.horizontal_bottom,
                (.., true, _) => set.vertical_left,
                _ => set.vertical_right,
            };
            edge.push((x, y, symbol, buffer[(lead, y)].bg));
        }
        if left > buffer.area.x && wide(buffer, left - 1, y) {
            buffer[(left - 1, y)].set_symbol(" ");
        }
        if right + 1 < buffer.area.right() && wide(buffer, right, y) {
            let bg = buffer[(right, y)].bg;
            buffer[(right + 1, y)].set_symbol(" ").set_bg(bg);
        }
    }
    Clear.render(inner, buffer);
    buffer.set_style(inner, theme::screen());
    for (x, y, symbol, bg) in edge {
        let cell = &mut buffer[(x, y)];
        cell.set_symbol(symbol).set_fg(P.border_accent).set_bg(bg);
        cell.modifier = Modifier::empty();
    }
    inner
}
