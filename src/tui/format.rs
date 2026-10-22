use std::ops::Range;
use std::sync::OnceLock;

use ashyo::chat::Timestamp;
pub use ashyo::text::width;
use icu_calendar::{Date, Gregorian};
use icu_datetime::FixedCalendarDateTimeFormatter;
use icu_datetime::fieldsets::YMD;
use icu_datetime::options::{Alignment, YearStyle};
use icu_locale_core::Locale;
use jiff::tz::TimeZone;
use ratatui::text::Span;
use unicode_segmentation::UnicodeSegmentation;

type DateFormatter = FixedCalendarDateTimeFormatter<Gregorian, YMD>;

thread_local! {
    static DATE: Option<DateFormatter> = formatter(ashyo::text::locale());
}

static ZONE: OnceLock<TimeZone> = OnceLock::new();

#[cfg(test)]
pub fn set_zone(zone: TimeZone) {
    let _ = ZONE.set(zone);
}

pub fn zone() -> TimeZone {
    ZONE.get().cloned().unwrap_or_else(TimeZone::system)
}

pub fn time_locale(lc_all: Option<&str>, lc_time: Option<&str>, lang: Option<&str>) -> Option<String> {
    let value = [lc_all, lc_time, lang].into_iter().flatten().find(|value| !value.is_empty())?;
    value.split(['.', '@']).next().map(|name| name.replace('_', "-"))
}

fn formatter(locale: Option<&Locale>) -> Option<DateFormatter> {
    let fields = YMD::short().with_alignment(Alignment::Column).with_year_style(YearStyle::Full);
    DateFormatter::try_new(locale?.into(), fields).ok()
}

const CLOCK: &str = "%I:%M%P";
const CLOCK_SECONDS: &str = "%I:%M:%S%P";

fn date_time_with(timestamp: Timestamp, formatter: Option<&DateFormatter>, zone: &TimeZone, clock: &str) -> String {
    let zoned = timestamp.jiff().to_zoned(zone.clone());
    let civil = zoned.date();
    let shown = Date::try_new_gregorian(i32::from(civil.year()), civil.month() as u8, civil.day() as u8);
    let date = match (formatter, shown) {
        (Some(formatter), Ok(shown)) => formatter.format(&shown).to_string(),
        _ => civil.strftime("%Y-%m-%d").to_string(),
    };
    format!("{date} {}", zoned.strftime(clock))
}

fn date_time(timestamp: Timestamp, clock: &str) -> String {
    DATE.with(|formatter| date_time_with(timestamp, formatter.as_ref(), &zone(), clock))
}

pub fn time(timestamp: Timestamp) -> String {
    date_time(timestamp, CLOCK)
}

pub fn timestamp(timestamp: Option<Timestamp>) -> String {
    match timestamp {
        Some(timestamp) => date_time(timestamp, CLOCK_SECONDS),
        None => "unknown".to_owned(),
    }
}

pub fn seconds(seconds: Option<f64>) -> String {
    match seconds {
        Some(seconds) => format!("{}s", fixed(seconds, 2)),
        None => "0s".to_owned(),
    }
}

pub fn fixed(value: f64, digits: usize) -> String {
    let scaled = value * 10f64.powi(digits as i32);
    if (scaled.fract().abs() - 0.5).abs() > 1e-6 {
        return format!("{value:.digits$}");
    }
    let exact = format!("{value:.1100}");
    let keep = exact.find('.').map_or(exact.len(), |point| point + 1 + digits);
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
    String::from_utf8(kept).unwrap_or_default()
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

    fn shown(text: &str, locale: Option<&str>, clock: &str) -> String {
        let locale = locale.map(|name| Locale::try_from_str(name).unwrap());
        date_time_with(at(text), formatter(locale.as_ref()).as_ref(), &TimeZone::UTC, clock)
    }

    #[test]
    fn a_date_reads_in_the_locale_s_numeric_order_zero_padded() {
        for (locale, date) in [
            (Some("en-US"), "10/02/2026"),
            (Some("en-GB"), "02/10/2026"),
            (Some("de-DE"), "02.10.2026"),
            (Some("ja-JP"), "2026/10/02"),
            (None, "2026-10-02"),
        ] {
            assert_eq!(shown("2026-10-02T03:24:07Z", locale, CLOCK), format!("{date} 03:24am"), "{locale:?}");
        }
        assert_eq!(shown("2026-10-02T15:24:07Z", Some("de-DE"), CLOCK_SECONDS), "02.10.2026 03:24:07pm");
    }

    #[test]
    fn the_date_locale_follows_posix_precedence_for_the_time_category() {
        let (german, english) = (Some("de_DE.UTF-8"), Some("en_US.UTF-8"));
        for (lc_all, lc_time, lang, locale) in [
            (None, german, english, Some("de-DE")),
            (Some("ja_JP.UTF-8"), german, english, Some("ja-JP")),
            (Some(""), Some("de_DE.UTF-8@euro"), english, Some("de-DE")),
            (Some(""), Some(""), Some("en_GB"), Some("en-GB")),
            (None, None, Some("C.UTF-8"), Some("C")),
            (None, None, None, None),
        ] {
            assert_eq!(time_locale(lc_all, lc_time, lang).as_deref(), locale, "{lc_all:?} {lc_time:?} {lang:?}");
        }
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
        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(wrap("a\n\nb", 10), ["a", "", "b"]);
        assert_eq!(wrap("a  b", 10), ["a  b"]);
        assert_eq!(wrap(" b", 10), [" b"], "a line keeps the spaces it begins with");
        assert_eq!(wrap("a\n  b c", 4), ["a", "  b", "c"]);
        assert_eq!(wrap("   ", 2), ["  ", " "]);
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

    #[test]
    fn fixed_rounds_an_exact_half_up_and_carries_through_a_nine() {
        assert_eq!(fixed(0.125, 2), "0.13");
        assert_eq!(fixed(0.625, 2), "0.63");
        assert_eq!(fixed(0.195, 2), "0.20");
    }
}
