use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;

use super::format::{truncate, width};
use super::theme::{P, fg};

pub fn split(window: Rect) -> (Rect, Rect) {
    let bar = Rect { height: window.height.min(1), ..window };
    (bar, Rect { y: window.y + bar.height, height: window.height - bar.height, ..window })
}

fn layout(columns: usize, tabs: &[(&str, bool)], current: usize) -> Vec<(usize, usize, String)> {
    let cells: Vec<usize> = tabs.iter().map(|(label, _)| width(label) + 2).collect();
    let end = |start: usize| cells[start..=current].iter().sum::<usize>() + current - start;
    let mut start = 0;
    while start < current && end(start) > columns {
        start += 1;
    }
    let mut shown = Vec::new();
    let mut x = 0;
    for (index, (label, _)) in tabs.iter().enumerate().skip(start) {
        let text = format!(" {label} ");
        if x + cells[index] <= columns {
            shown.push((index, x, text));
            x += cells[index] + 1;
            continue;
        }
        let room = columns.saturating_sub(x);
        if room > 0 {
            shown.push((index, x, truncate(&text, room)));
        } else if let Some((_, _, last)) = shown.last_mut() {
            *last = truncate(&format!("{last} "), width(last));
        }
        break;
    }
    shown
}

pub fn draw(buffer: &mut Buffer, row: Rect, tabs: &[(&str, bool)], current: usize) {
    if row.height == 0 {
        return;
    }
    for (index, x, text) in layout(usize::from(row.width), tabs, current) {
        let style = match tabs[index] {
            _ if index == current => Style::new().bg(P.accent).fg(P.on_accent).add_modifier(Modifier::BOLD),
            (_, true) => fg(P.dim),
            (_, false) => fg(P.muted),
        };
        let cells = width(&text) as u16;
        buffer.set_line(row.x + x as u16, row.y, &Line::styled(text, style), cells);
    }
}

pub fn next(tabs: &[(&str, bool)], current: usize, forward: bool) -> usize {
    let count = tabs.len();
    let step = if forward { 1 } else { count - 1 };
    (1..=count).map(|n| (current + n * step) % count).find(|&at| tabs[at].1).unwrap_or(current)
}

pub fn hit(row: Rect, tabs: &[(&str, bool)], current: usize, x: u16, y: u16) -> Option<usize> {
    let column = usize::from(x.checked_sub(row.x).filter(|_| y == row.y && row.height > 0)?);
    let (index, _, _) = layout(usize::from(row.width), tabs, current)
        .into_iter()
        .find(|(_, start, text)| (*start..start + width(text)).contains(&column))?;
    (index != current && tabs[index].1).then_some(index)
}
