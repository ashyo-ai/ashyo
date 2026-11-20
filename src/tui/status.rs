use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::format::{spans_width, width};
use super::session::Session;
use super::theme::{P, fg};

pub const TEMPORARY: &str = " (temp)";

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

#[expect(clippy::cast_precision_loss)]
pub fn percent_of(part: i64, whole: i64) -> f64 {
    if whole > 0 { part as f64 * 100.0 / whole as f64 } else { 0.0 }
}

pub fn line(session: Option<&Session>, flash: Option<&str>, columns: usize) -> Line<'static> {
    let base = fg(P.dim);
    let plain = |text: String| Span::styled(text, fg(P.text));
    let mut left = Vec::new();
    let mut right = Vec::new();
    if let Some(Session { chat, transcript, .. }) = session {
        left.push(Span::styled(format!("{}{}", chat.name, if chat.temporary { TEMPORARY } else { "" }), base));
        if chat.inspector {
            left.push(Span::styled("inspect", fg(P.warning)));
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
        right.extend(chat.status.model.clone());
        if let Some((used, size)) =
            chat.status.usage.and_then(|usage| usage.used.zip(usage.size)).filter(|&(_, size)| size > 0)
        {
            let used = used.max(0);
            right.push(format!("{} / {} ({}%)", count(used), count(size), percent_of(used, size).floor() as i64));
        }
    }
    left.extend(flash.map(|text| plain(text.to_owned())));
    let joined = |pieces: &[Span<'static>]| {
        let mut spans = Vec::new();
        for (i, piece) in pieces.iter().enumerate() {
            if i > 0 {
                spans.extend([Span::styled(" ", base), Span::styled("·", fg(P.muted)), Span::styled(" ", base)]);
            }
            spans.push(piece.clone());
        }
        spans
    };
    let mut spans = joined(&left);
    let right = right.join(" · ");
    let pad = columns.checked_sub(spans_width(&spans) + RIGHT_GAP + width(&right)).filter(|_| !right.is_empty());
    while left.len() > 1 && spans_width(&spans) > columns {
        left.remove(1);
        spans = joined(&left);
    }
    if let Some(pad) = pad {
        spans.extend([Span::styled(" ".repeat(pad + RIGHT_GAP), base), Span::styled(right, base)]);
    }
    Line::from(spans).style(Style::new())
}
