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

static LOCALE: OnceLock<Option<Locale>> = OnceLock::new();

thread_local! {
    static DATE: Option<DateFormatter> = formatter(LOCALE.get_or_init(|| None).as_ref());
}

pub fn time_locale(lc_all: Option<&str>, lc_time: Option<&str>, lang: Option<&str>) -> Option<String> {
    let value = [lc_all, lc_time, lang].into_iter().flatten().find(|value| !value.is_empty())?;
    value.split(['.', '@']).next().map(|name| name.replace('_', "-"))
}

pub fn set_locale(name: Option<&str>) {
    let _ = LOCALE.set(name.and_then(|name| Locale::try_from_str(name).ok()));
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
    DATE.with(|formatter| date_time_with(timestamp, formatter.as_ref(), &TimeZone::system(), clock))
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
    let first = values.iter().position(|&value| value > 0).unwrap_or(3);
    (values.iter().zip(['d', 'h', 'm', 's']).enumerate())
        .map(|(i, (value, unit))| if i < first { "   ".to_owned() } else { format!("{value:>2}{unit}") })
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
            let mut taken = 0;
            let head = clusters(word)
                .find(|&(_, cluster_width)| {
                    taken += cluster_width;
                    taken > width
                })
                .map_or(word.len(), |(cluster, _)| cluster.start);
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

pub fn truncate(text: &str, width: usize) -> String {
    if self::width(text) <= width {
        return text.to_owned();
    }
    let mut taken = 0;
    let end = clusters(text)
        .find(|&(_, cluster_width)| {
            taken += cluster_width;
            taken + 1 > width
        })
        .map_or(text.len(), |(cluster, _)| cluster.start);
    let mut out = text[..end].to_owned();
    if width > 0 {
        out.push('…');
    }
    out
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
    fn a_time_reads_on_a_zero_padded_12_hour_clock() {
        for (time, clock, shown_as) in [
            ("03:24:07", CLOCK, "03:24am"),
            ("15:24:07", CLOCK, "03:24pm"),
            ("00:00:00", CLOCK, "12:00am"),
            ("12:00:00", CLOCK, "12:00pm"),
            ("15:24:07", CLOCK_SECONDS, "03:24:07pm"),
        ] {
            let text = format!("2026-10-02T{time}Z");
            assert_eq!(shown(&text, Some("de-DE"), clock), format!("02.10.2026 {shown_as}"), "{time} {clock}");
        }
    }
}
