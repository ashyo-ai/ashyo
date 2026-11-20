use std::time::{Duration, Instant};

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use super::app::Live;
use super::format::{spans_width, width};
use super::session::Session;
use super::theme::{P, bold, fg};

pub const TEMPORARY: &str = " (temp)";

const RIGHT_GAP: usize = 2;

pub const SPIN: Duration = Duration::from_millis(40);
const TRAIL: [(f64, f64); 6] = [(1.0, 1.0), (0.9, 1.15), (0.65, 1.0), (0.42, 1.0), (0.27, 1.0), (0.18, 1.0)];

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

fn shade(strength: f64, brighten: f64) -> Color {
    let (Color::Rgb(r, g, b), Color::Rgb(red, green, blue)) = (P.accent, P.base) else { return P.accent };
    let lit = |at: u8| (f64::from(at) * brighten).min(255.0) * strength;
    let channel = |at: u8, under: u8| (lit(at) + f64::from(under) * (1.0 - strength)).round() as u8;
    Color::Rgb(channel(r, red), channel(g, green), channel(b, blue))
}

pub fn scanner(step: u32) -> Vec<Span<'static>> {
    let frame = (step % 54) as i32;
    let (head, ahead, held, rise) = match frame {
        0..8 => (frame, 1, 0, f64::from(frame) / 7.0),
        8..17 => (7, 1, frame - 8, 1.0 - f64::from(frame - 8) / 9.0),
        17..24 => (23 - frame, -1, 0, f64::from(frame - 17) / 6.0),
        _ => (0, -1, frame - 24, 1.0 - f64::from(frame - 24) / 30.0),
    };
    let unlit = Span::styled("⬝", fg(shade(0.6 * (0.3 + 0.7 * rise), 1.0)));
    (0..8)
        .map(|cell| match usize::try_from((head - cell) * ahead + held).ok().and_then(|at| TRAIL.get(at)) {
            Some(&(strength, brighten)) => Span::styled("■", fg(shade(strength, brighten))),
            None => unlit.clone(),
        })
        .collect()
}

fn joined(pieces: &[Vec<Span<'static>>]) -> Vec<Span<'static>> {
    pieces.join(&[Span::styled(" ", fg(P.dim)), Span::styled("·", fg(P.muted)), Span::styled(" ", fg(P.dim))][..])
}

fn working(live: &Live, now: Instant) -> Vec<Span<'static>> {
    let seconds = now.saturating_duration_since(live.started).as_secs();
    let time = match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60),
    };
    let mut lead = scanner(live.spun(now));
    lead.extend([Span::raw(" "), Span::styled("interrupt", bold(P.text)), Span::styled(" ctrl+q", fg(P.dim))]);
    joined(&[lead, vec![Span::styled(time, fg(P.dim))]])
}

pub fn line(session: Option<&Session>, flash: Option<&str>, now: Instant, columns: usize) -> Line<'static> {
    let base = fg(P.dim);
    let plain = |text: String| vec![Span::styled(text, fg(P.text))];
    let mut left = Vec::new();
    let mut right = Vec::new();
    if let Some(Session { chat, transcript, .. }) = session {
        let title = vec![Span::styled(format!("{}{}", chat.name, if chat.temporary { TEMPORARY } else { "" }), base)];
        left.push(chat.live.as_ref().map_or(title, |live| working(live, now)));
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
        right.extend(chat.status.name.clone());
        if let Some((used, size)) =
            chat.status.usage.and_then(|usage| usage.used.zip(usage.size)).filter(|&(_, size)| size > 0)
        {
            let used = used.max(0);
            right.push(format!("{} / {} ({}%)", count(used), count(size), percent_of(used, size).floor() as i64));
        }
    }
    left.extend(flash.map(|text| plain(text.to_owned())));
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
