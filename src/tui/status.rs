use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::format::{spans_width, width};
use super::session::Session;
use super::theme::{P, fg};

pub const TEMPORARY: &str = " (temp)";

const MAX_BAR_CELLS: usize = 24;

const RIGHT_GAP: usize = 2;

#[expect(clippy::cast_precision_loss)]
pub fn count(tokens: i64) -> String {
    if tokens < 1000 {
        return tokens.to_string();
    }
    let trim = |number: String| number.trim_end_matches('0').trim_end_matches('.').to_owned();
    let thousands = (tokens as f64 / 100.0).round() / 10.0;
    if thousands < 1000.0 {
        format!("{}k", trim(format!("{thousands:.1}")))
    } else {
        format!("{}m", trim(format!("{:.2}", thousands / 1000.0)))
    }
}

fn aligned(tokens: i64) -> String {
    let count = if tokens <= 0 { "0".to_owned() } else { count(tokens) };
    format!("{count:>6}")
}

#[expect(clippy::cast_precision_loss)]
pub fn percent_of(part: i64, whole: i64) -> f64 {
    if whole > 0 { part as f64 * 100.0 / whole as f64 } else { 0.0 }
}

#[expect(clippy::cast_precision_loss)]
pub fn bar(percent: f64, cells: usize) -> Vec<Span<'static>> {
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
    spans.push(Span::styled("░".repeat(rail), fg(P.selected_bg).bg(P.selected_bg)));
    spans
}

pub fn line(session: Option<&Session>, flash: Option<&str>, columns: usize) -> Line<'static> {
    let base = fg(P.dim);
    let plain = |text: String| vec![Span::styled(text, fg(P.text))];
    let mut left: Vec<Vec<Span<'static>>> = Vec::new();
    let mut right = None;
    if let Some(Session { chat, transcript, .. }) = session {
        let mut name = vec![Span::styled(chat.name.clone(), fg(P.accent))];
        if chat.temporary {
            name.push(Span::styled(TEMPORARY, fg(P.text)));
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
        if chat.inspector {
            left.push(vec![Span::styled("inspect", fg(P.warning))]);
        }
        if let Some((first, last)) = chat.selection().filter(|_| chat.anchor.is_some()) {
            left.push(plain(format!("{} selected", last - first + 1)));
        }
        if !transcript.query.is_empty() {
            left.push(plain(match transcript.matches.len() {
                0 => "no matches".to_owned(),
                total => format!("{}/{total}", transcript.current + 1),
            }));
        }
        if let Some((used, size)) =
            status.usage.and_then(|usage| usage.used.zip(usage.size)).filter(|&(_, size)| size > 0)
        {
            let percent = percent_of(used.max(0), size);
            right = Some((percent, format!(" {} / {} ({}%)", aligned(used), count(size), percent.floor() as i64)));
        }
    }
    left.extend(flash.map(|text| plain(text.to_owned())));
    let joined = |pieces: &[Vec<Span<'static>>]| {
        let mut spans = Vec::new();
        for (i, piece) in pieces.iter().enumerate() {
            if i > 0 {
                spans.extend([Span::styled(" ", base), Span::styled("·", fg(P.muted)), Span::styled(" ", base)]);
            }
            spans.extend(piece.iter().cloned());
        }
        spans
    };
    let mut spans = joined(&left);
    let left_width = spans_width(&spans);
    let gap = if left.is_empty() { 0 } else { RIGHT_GAP };
    if right.as_ref().is_some_and(|(_, text)| left_width + gap + width(text) > columns) {
        right = None;
    }
    while left.len() > 1 && spans_width(&spans) > columns {
        left.remove(1);
        spans = joined(&left);
    }
    if let Some((percent, text)) = right {
        let left_width = spans_width(&spans);
        let cells = columns.saturating_sub(left_width + width(&text) + gap).min(MAX_BAR_CELLS);
        let tail = [bar(percent, cells), vec![Span::styled(text, base)]].concat();
        let pad = columns.saturating_sub(left_width + spans_width(&tail));
        spans.push(Span::styled(" ".repeat(pad.max(gap)), base));
        spans.extend(tail);
    }
    Line::from(spans).style(Style::new())
}
