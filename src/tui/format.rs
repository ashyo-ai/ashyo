//! How the surfaces write times, sizes, durations, counts, and wrapped text.

use ashyo::chat::Timestamp;
use jiff::tz::TimeZone;
use ratatui::text::Span;

/// `timestamp` in the system's time zone, as `March 4, 2026, 9:05`.
pub fn time(timestamp: Timestamp) -> String {
    timestamp
        .0
        .to_zoned(TimeZone::system())
        .strftime("%B %-d, %Y, %-H:%M")
        .to_string()
}

/// `time`, or `—` without one.
pub fn maybe_time(timestamp: Option<Timestamp>) -> String {
    timestamp.map_or_else(|| "—".to_owned(), time)
}

/// `bytes` in the largest binary unit it reaches, to one decimal.
pub fn size(bytes: u64) -> String {
    let units = ["KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = "B";
    for next in units {
        if value < 1024.0 {
            break;
        }
        value /= 1024.0;
        unit = next;
    }
    if unit == "B" {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {unit}")
    }
}

/// `seconds` as hours, minutes, and seconds, leading zero units left out; `—` for none.
pub fn duration(seconds: u64) -> String {
    if seconds == 0 {
        return "—".to_owned();
    }
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}h {minutes}m {seconds}s")
    } else if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}s")
    }
}

/// `count` and `noun`, plural unless one.
pub fn count(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// `text` wrapped at word boundaries to `width` columns, a word longer than that broken.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        let mut line_width = 0;
        for word in paragraph.split(' ') {
            let word_width = Span::raw(word).width();
            if line_width > 0 && line_width + 1 + word_width > width {
                lines.push(std::mem::take(&mut line));
                line_width = 0;
            }
            if line_width > 0 {
                line.push(' ');
                line_width += 1;
            }
            for c in word.chars() {
                let c_width = Span::raw(c.to_string()).width();
                if line_width + c_width > width && line_width > 0 {
                    lines.push(std::mem::take(&mut line));
                    line_width = 0;
                }
                line.push(c);
                line_width += c_width;
            }
        }
        lines.push(line);
    }
    lines
}
