//! How the surfaces write times, sizes, durations, counts, and wrapped text.

use std::ops::Range;

use ashyo::chat::Timestamp;
use jiff::tz::TimeZone;
use ratatui::text::Span;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// `timestamp` in the system's time zone, as `March 4, 2026, 9:05`.
pub fn time(timestamp: Timestamp) -> String {
    timestamp
        .0
        .to_zoned(TimeZone::system())
        .strftime("%B %-d, %Y, %-H:%M")
        .to_string()
}

pub fn timestamp(timestamp: Option<Timestamp>) -> String {
    match timestamp {
        Some(timestamp) => timestamp
            .0
            .to_zoned(TimeZone::system())
            .strftime("%b %-d, %Y, %-H:%M:%S")
            .to_string(),
        None => "unknown".to_owned(),
    }
}

pub fn seconds(seconds: Option<f64>) -> String {
    match seconds {
        Some(seconds) => format!("{}s", fixed(seconds, 2)),
        None => "0s".to_owned(),
    }
}

/// `value` to `digits` decimals as JavaScript's `toFixed` writes it: a tie rounds away from zero,
/// where Rust's own formatting rounds it to even.
pub fn fixed(value: f64, digits: usize) -> String {
    let scaled = value * 10f64.powi(digits as i32);
    if (scaled.fract().abs() - 0.5).abs() > 1e-6 {
        return format!("{value:.digits$}");
    }
    // Near a tie, round the exact decimal expansion, which Rust writes out in full.
    let exact = format!("{value:.1100}");
    let keep = exact
        .find('.')
        .map_or(exact.len(), |point| point + 1 + digits);
    let mut kept = exact.as_bytes()[..keep].to_vec();
    if exact.as_bytes().get(keep).is_some_and(|&next| next >= b'5') {
        let mut at = kept.len();
        loop {
            if at == 0 || kept[at - 1] == b'-' {
                kept.insert(at, b'1');
                break;
            }
            at -= 1;
            match kept[at] {
                b'.' => {}
                b'9' => kept[at] = b'0',
                digit => {
                    kept[at] = digit + 1;
                    break;
                }
            }
        }
    }
    if kept.last() == Some(&b'.') {
        kept.pop();
    }
    String::from_utf8(kept).unwrap_or_default()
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

pub fn duration(seconds: u64) -> String {
    if seconds == 0 {
        return "—".to_owned();
    }
    let values = [
        seconds / 86400,
        seconds % 86400 / 3600,
        seconds % 3600 / 60,
        seconds % 60,
    ];
    let first = values.iter().position(|&value| value > 0).unwrap_or(3);
    (values.iter().zip(['d', 'h', 'm', 's']).enumerate())
        .map(|(i, (value, unit))| {
            if i < first {
                "   ".to_owned()
            } else {
                format!("{value:>2}{unit}")
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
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
    (wrap_ranges(text, width).into_iter())
        .map(|range| text[range].to_owned())
        .collect()
}

/// The display width of `text`.
pub fn width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// The display width of `spans`, side by side.
pub fn spans_width(spans: &[Span]) -> usize {
    spans.iter().map(|span| width(&span.content)).sum()
}

/// What `spans` say, side by side.
pub fn spans_text(spans: &[Span]) -> String {
    spans.iter().map(|span| span.content.as_ref()).collect()
}

/// The display width of `c`.
pub fn char_width(c: char) -> usize {
    UnicodeWidthChar::width(c).unwrap_or(0)
}

/// Where [`wrap`] breaks `text`: each line's byte range in it, every line a slice of `text` whose
/// breaks drop the space they fell on, or the newline; the spaces a line of `text` begins with
/// are kept, as the first word's.
pub fn wrap_ranges(text: &str, width: usize) -> Vec<Range<usize>> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut offset = 0;
    for paragraph in text.split('\n') {
        // The line being built: where it starts, where it ends, and its width; a line is empty
        // until its first word, and starts there.
        let mut start = offset;
        let mut end = offset;
        let mut line_width = 0;
        let mut word_start = offset;
        let lead = paragraph.len() - paragraph.trim_start_matches(' ').len();
        let mut words = paragraph[lead..].split(' ');
        let first = words.next().map(|word| &paragraph[..lead + word.len()]);
        for word in first.into_iter().chain(words) {
            let word_width = self::width(word);
            if line_width > 0 && line_width + 1 + word_width > width {
                lines.push(start..end);
                line_width = 0;
                start = word_start;
                end = word_start;
            } else if line_width > 0 {
                end += 1;
                line_width += 1;
            } else {
                start = word_start;
                end = word_start;
            }
            for (at, c) in word.char_indices() {
                let c_width = char_width(c);
                if line_width + c_width > width && line_width > 0 {
                    lines.push(start..end);
                    line_width = 0;
                    start = word_start + at;
                    end = start;
                }
                end += c.len_utf8();
                line_width += c_width;
            }
            word_start += word.len() + 1;
        }
        lines.push(start..end);
        offset += paragraph.len() + 1;
    }
    lines
}

pub fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let mut word = word;
        while self::width(word) > width {
            let mut taken = 0;
            let head = word
                .char_indices()
                .find(|&(_, c)| {
                    taken += char_width(c);
                    taken > width
                })
                .map_or(word.len(), |(at, _)| at);
            if head == 0 {
                break;
            }
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            lines.push(word[..head].to_owned());
            word = &word[head..];
        }
        if word.is_empty() {
            continue;
        }
        if line.is_empty() {
            line = word.to_owned();
        } else if self::width(&line) + 1 + self::width(word) <= width {
            line.push(' ');
            line.push_str(word);
        } else {
            lines.push(std::mem::replace(&mut line, word.to_owned()));
        }
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

pub fn fitting(width: usize, candidates: &[String]) -> String {
    (candidates.iter())
        .find(|candidate| self::width(candidate) <= width)
        .unwrap_or(&candidates[candidates.len() - 1])
        .clone()
}

/// `text` cut to `width` columns, ending in `…` when it was cut.
pub fn truncate(text: &str, width: usize) -> String {
    if self::width(text) <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut taken = 0;
    for c in text.chars() {
        let c_width = char_width(c);
        if taken + c_width + 1 > width {
            break;
        }
        out.push(c);
        taken += c_width;
    }
    if width > 0 {
        out.push('…');
    }
    out
}
