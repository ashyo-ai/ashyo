use std::ops::Range;
use std::sync::OnceLock;

use ashyo::chat::Timestamp;
pub use ashyo::text::width;
use jiff::tz::TimeZone;
use ratatui::text::Span;
use unicode_segmentation::UnicodeSegmentation;

static ZONE: OnceLock<TimeZone> = OnceLock::new();

#[cfg(test)]
pub fn set_zone(zone: TimeZone) {
    let _ = ZONE.set(zone);
}

pub fn zone() -> TimeZone {
    ZONE.get().cloned().unwrap_or_else(TimeZone::system)
}

const DATE_TIME: &str = "%Y-%m-%d %I:%M%P";
const DATE_TIME_SECONDS: &str = "%Y-%m-%d %I:%M:%S%P";

fn date_time(timestamp: Timestamp, format: &str) -> String {
    timestamp.jiff().to_zoned(zone()).strftime(format).to_string()
}

pub fn time(timestamp: Timestamp) -> String {
    date_time(timestamp, DATE_TIME)
}

pub fn timestamp(timestamp: Option<Timestamp>) -> String {
    match timestamp {
        Some(timestamp) => date_time(timestamp, DATE_TIME_SECONDS),
        None => "unknown".to_owned(),
    }
}

pub fn seconds(seconds: Option<f64>) -> String {
    match seconds {
        Some(seconds) => format!("{seconds:.2}s"),
        None => "0s".to_owned(),
    }
}

pub fn maybe_time(timestamp: Option<Timestamp>) -> String {
    timestamp.map_or_else(|| "—".to_owned(), time)
}

#[expect(clippy::cast_precision_loss)]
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
    if unit == "B" { format!("{bytes} B") } else { format!("{value:.1} {unit}") }
}

pub fn duration(seconds: u64) -> String {
    if seconds == 0 {
        return "—".to_owned();
    }
    let values = [seconds / 86400, seconds % 86400 / 3600, seconds % 3600 / 60, seconds % 60];
    (values.iter().zip(['d', 'h', 'm', 's']).skip_while(|(value, _)| **value == 0))
        .map(|(value, unit)| format!("{value}{unit}"))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn count(count: usize, noun: &str) -> String {
    if count == 1 { format!("1 {noun}") } else { format!("{count} {noun}s") }
}

pub fn wrap(text: &str, width: usize) -> Vec<String> {
    (wrap_ranges(text, width).into_iter()).map(|range| text[range].to_owned()).collect()
}

pub fn spans_width(spans: &[Span]) -> usize {
    spans.iter().map(|span| width(&span.content)).sum()
}

pub fn spans_text(spans: &[Span]) -> String {
    spans.iter().map(|span| span.content.as_ref()).collect()
}

pub fn clusters(text: &str) -> impl DoubleEndedIterator<Item = (Range<usize>, usize)> + '_ {
    text.grapheme_indices(true).map(|(at, cluster)| (at..at + cluster.len(), width(cluster)))
}

pub fn fitting(text: &str, room: usize) -> usize {
    let mut taken = 0;
    clusters(text)
        .find(|&(_, cluster_width)| {
            taken += cluster_width;
            taken > room
        })
        .map_or(text.len(), |(cluster, _)| cluster.start)
}

pub fn wrap_ranges(text: &str, width: usize) -> Vec<Range<usize>> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut offset = 0;
    for paragraph in text.split('\n') {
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
            for (cluster, cluster_width) in clusters(word) {
                if line_width + cluster_width > width && line_width > 0 {
                    lines.push(start..end);
                    line_width = 0;
                    start = word_start + cluster.start;
                    end = start;
                }
                end += cluster.len();
                line_width += cluster_width;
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
            let head = fitting(word, width);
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
            line.push_str(word);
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

pub fn truncate(text: &str, width: usize) -> String {
    if self::width(text) <= width {
        return text.to_owned();
    }
    let end = width.checked_sub(1).map_or(0, |room| fitting(text, room));
    let mut out = text[..end].to_owned();
    if width > 0 {
        out.push('…');
    }
    out
}

pub fn cut(mut rows: Vec<String>, kept: usize, columns: usize) -> Vec<String> {
    if rows.len() > kept && kept > 0 {
        let rest = rows.split_off(kept - 1).join(" ");
        rows.push(truncate(&rest, columns));
    }
    rows.truncate(kept);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        Timestamp::from_jiff(text.parse::<jiff::Timestamp>().unwrap()).unwrap()
    }

    #[test]
    fn a_date_time_reads_as_an_iso_date_and_a_zero_padded_12_hour_clock() {
        set_zone(TimeZone::UTC);
        assert_eq!(time(at("2026-10-02T03:24:07Z")), "2026-10-02 03:24am");
        assert_eq!(timestamp(Some(at("2026-10-02T15:24:07Z"))), "2026-10-02 03:24:07pm");
    }

    #[test]
    fn a_duration_starts_at_its_largest_unit_and_spaces_its_units_once() {
        assert_eq!(duration(3903), "1h 5m 3s");
        assert_eq!(duration(65), "1m 5s");
        assert_eq!(duration(42), "42s");
        assert_eq!(duration(86404), "1d 0h 0m 4s", "a zero unit after the first stays");
        assert_eq!(duration(0), "—");
    }

    #[test]
    fn wrap_breaks_at_words_and_long_words() {
        for (text, width, rows) in [
            ("one two three", 7, &["one two", "three"][..]),
            ("abcdefghij", 4, &["abcd", "efgh", "ij"]),
            ("a\n\nb", 10, &["a", "", "b"]),
            ("a  b", 10, &["a  b"]),
            (" b", 10, &[" b"]),
            ("a\n  b c", 4, &["a", "  b", "c"]),
            ("   ", 2, &["  ", " "]),
        ] {
            assert_eq!(wrap(text, width), rows, "{text:?} at {width}");
        }
    }

    #[test]
    fn wrap_ranges_are_the_byte_ranges_of_the_wrapped_rows() {
        assert_eq!(wrap_ranges("one two\nthree", 4), [0..3, 4..7, 8..12, 12..13]);
    }

    #[test]
    fn wrap_ranges_breaks_only_between_whole_clusters() {
        let text = "a\u{2665}\u{FE0F}b";
        let ranges = wrap_ranges(text, 2);
        assert_eq!(ranges, [0..1, 1..7, 7..8]);
        assert!(ranges.iter().all(|range| width(&text[range.clone()]) <= 2));
    }

    #[test]
    fn a_presentation_selector_never_carries_a_line_past_its_width() {
        let lines = wrap_words("a\u{263A}\u{FE0F}", 2);
        assert!(lines.iter().all(|line| width(line) <= 2), "{lines:?}");
        let text = "a\u{263A}\u{FE0F}b";
        for room in 1..=4 {
            assert!(width(&truncate(text, room)) <= room, "truncate to {room}");
        }
    }
}
