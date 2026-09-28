
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::app::Report;
use super::chat::Chat;
use super::format::width;
use super::theme::{P, fg};

/// The bar takes what the line leaves, never more.
const MAX_BAR_CELLS: usize = 24;

/// A line that cannot keep this gap before its right part loses it.
const RIGHT_GAP: usize = 2;

/// A token count as `812`, `237.4k`, or `1.05m`; nothing for none.
pub fn count(tokens: i64) -> String {
    if tokens <= 0 {
        return String::new();
    }
    if tokens < 1000 {
        return tokens.to_string();
    }
    let trim = |number: String| {
        number
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    };
    let thousands = (tokens as f64 / 100.0).round() / 10.0;
    if thousands < 1000.0 {
        format!("{}k", trim(format!("{thousands:.1}")))
    } else {
        format!("{}m", trim(format!("{:.2}", thousands / 1000.0)))
    }
}

/// A count read from a window, right-aligned in six cells, so what follows stands in one column.
fn aligned(tokens: i64) -> String {
    let count = if tokens <= 0 {
        "0".to_owned()
    } else {
        count(tokens)
    };
    format!("{count:>6}")
}

/// The bar of `cells` cells filled `percent`: full cells, an eighth for the part cell, then the
/// rail, the part cell and the rail over the band.
pub fn bar(percent: f64, cells: usize) -> Vec<Span<'static>> {
    if cells == 0 {
        return Vec::new();
    }
    let fill = percent.clamp(0.0, 100.0) / 100.0 * cells as f64;
    let full = fill as usize;
    let color = if percent < 50.0 {
        P.success
    } else if percent < 80.0 {
        P.accent
    } else {
        P.error
    };
    let mut spans = vec![Span::styled("█".repeat(full), fg(color))];
    let mut rail = cells - full;
    if full < cells {
        let eighths = (((fill - full as f64) * 8.0) as usize).clamp(1, 7);
        let part = ["▏", "▎", "▍", "▌", "▋", "▊", "▉"][eighths - 1];
        spans.push(Span::styled(part, fg(color).bg(P.selected_bg)));
        rail -= 1;
    }
    spans.push(Span::styled(
        "░".repeat(rail),
        fg(P.selected_bg).bg(P.selected_bg),
    ));
    spans
}

/// The line drawn on the status row, `columns` wide, for `chat` and `report`.
pub fn line(chat: Option<&Chat>, report: Option<&Report>, columns: usize) -> Line<'static> {
    let base = fg(P.dim);
    let suffix = report.map(|report| match report {
        Report::Failure(message) => Span::styled(format!(" {message}"), fg(P.error)),
        Report::Notice(message) => Span::styled(format!(" {message}"), fg(P.muted)),
    });
    let suffix_width = suffix.as_ref().map_or(0, |span| width(&span.content));
    let mut left: Vec<Vec<Span<'static>>> = Vec::new();
    let mut right = None;
    if let Some(chat) = chat {
        let mut name = vec![Span::styled(chat.name().to_owned(), fg(P.user))];
        if chat.view.temporary {
            name.push(Span::styled(" (temp)", fg(P.text)));
        }
        left.push(name);
        let status = &chat.status;
        let reference = match (&status.provider, &status.model) {
            (Some(provider), Some(model)) => Some(format!("{provider}/{model}")),
            (Some(provider), None) => Some(provider.clone()),
            _ => None,
        };
        if let Some(reference) = reference {
            left.push(vec![Span::styled(reference, fg(P.accent))]);
        }
        if let Some((used, size)) = status
            .usage
            .and_then(|usage| usage.used.zip(usage.size))
            .filter(|&(_, size)| size > 0)
        {
            let percent = used.max(0) as f64 * 100.0 / size as f64;
            right = Some((
                percent,
                format!(
                    " {} / {} ({}%)",
                    aligned(used),
                    count(size),
                    percent.floor() as i64
                ),
            ));
        }
    }
    let joined = |pieces: &[Vec<Span<'static>>]| {
        let mut spans = Vec::new();
        for (i, piece) in pieces.iter().enumerate() {
            if i > 0 {
                spans.extend([
                    Span::styled(" ", base),
                    Span::styled("·", fg(P.muted)),
                    Span::styled(" ", base),
                ]);
            }
            spans.extend(piece.iter().cloned());
        }
        spans
    };
    let spans_width = |spans: &[Span]| spans.iter().map(|span| width(&span.content)).sum::<usize>();
    let mut spans = joined(&left);
    let left_width = spans_width(&spans);
    let gap = if left.is_empty() { 0 } else { RIGHT_GAP };
    if right
        .as_ref()
        .is_some_and(|(_, text)| left_width + gap + width(text) + suffix_width > columns)
    {
        right = None;
    }
    while left.len() > 1 && spans_width(&spans) + suffix_width > columns {
        left.pop();
        spans = joined(&left);
    }
    if let Some((percent, text)) = right {
        let left_width = spans_width(&spans);
        let cells = columns
            .saturating_sub(left_width + width(&text) + gap + suffix_width)
            .min(MAX_BAR_CELLS);
        let tail = [bar(percent, cells), vec![Span::styled(text, base)]].concat();
        let pad = columns.saturating_sub(left_width + spans_width(&tail) + suffix_width);
        spans.push(Span::styled(" ".repeat(pad.max(gap)), base));
        spans.extend(tail);
    }
    spans.extend(suffix);
    Line::from(spans).style(Style::new())
}
