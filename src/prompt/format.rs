use std::cell::Cell;

use icu_calendar::Gregorian;
use icu_datetime::fieldsets::{E, T, YMD};
use icu_datetime::input::{Date, Time};
use icu_datetime::{FixedCalendarDateTimeFormatter, NoCalendarFormatter};
use icu_locale_core::{Locale, locale};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Zoned, civil};
use log::warn;
use ring::rand::{SecureRandom, SystemRandom};
use xxhash_rust::xxh3::xxh3_64;

use crate::chat::{Message, Role, Timestamp};
use crate::config::ContextTemplate;
use crate::text::trim_whitespace;

const SENTENCE_ENDS: [char; 4] = ['.', '!', '?', '…'];

const SENTENCE_CLOSERS: [char; 8] = ['"', '\'', '’', '”', '*', ')', ']', '»'];

fn normalize_whitespace(text: &str) -> String {
    let mut run = 0;
    let mut normalized = String::with_capacity(text.len());
    for char in text.chars() {
        if char == '\n' {
            run += 1;
        } else {
            run = 0;
        }
        if run <= 2 {
            normalized.push(char);
        }
    }
    trim_whitespace(&normalized).to_owned()
}

fn trim_incomplete_sentence(text: &str) -> &str {
    let Some(end) = text.rfind(SENTENCE_ENDS) else {
        return text;
    };
    let start = end + text[end..].chars().next().map_or(0, char::len_utf8);
    let cut = text[start..].find(|char| !SENTENCE_CLOSERS.contains(&char)).map_or(text.len(), |index| start + index);
    &text[..cut]
}

pub fn apply_context_formatting(template: &ContextTemplate, text: &str, output: bool) -> String {
    let text = if template.normalize_whitespace { normalize_whitespace(text) } else { text.to_owned() };
    let text =
        if output && template.trim_incomplete_sentences { trim_incomplete_sentence(&text).to_owned() } else { text };
    if template.trim_spaces { trim_whitespace(&text).to_owned() } else { text }
}

const TRIM: &str = "{{trim}}";

const ORIGINAL: &str = "original";

const OUTLET_OPEN: char = '\u{FDD0}';

const OUTLET_CLOSE: char = '\u{FDD1}';

const OUTLET_COMMA: char = '\u{FDD2}';

pub(crate) fn fill_outlets(text: &str, mut fill: impl FnMut(&str) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find(OUTLET_OPEN) {
        let after = &rest[open + OUTLET_OPEN.len_utf8()..];
        let Some(close) = after.find(OUTLET_CLOSE) else {
            break;
        };
        out.push_str(&rest[..open]);
        out.push_str(&fill(&after[..close].replace(OUTLET_COMMA, ",")));
        rest = &after[close + OUTLET_CLOSE.len_utf8()..];
    }
    out.push_str(rest);
    out
}

struct Frame {
    start: usize,
    text: String,
    separators: Vec<usize>,
}

#[derive(Clone)]
pub struct Macros {
    persona: String,
    character: String,
    chat_id: String,
    now: Zoned,
    locale: Locale,
    idle_since: Option<Timestamp>,
    random: Cell<u64>,
}

fn idle_since<'m>(history: impl DoubleEndedIterator<Item = &'m Message>) -> Option<Timestamp> {
    let mut spoken = history.rev().filter(|message| message.role != Role::System);
    spoken.next()?;
    spoken.find(|message| message.role == Role::User).map(|message| message.time_created)
}

fn mix(state: u64) -> u64 {
    let mut mixed = (state ^ (state >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    mixed ^ (mixed >> 31)
}

fn below(random: u64, bound: u64) -> u64 {
    ((u128::from(random) * u128::from(bound)) >> 64) as u64
}

fn choose(items: Vec<String>, random: u64) -> String {
    let index = below(random, items.len() as u64) as usize;
    items.into_iter().nth(index).unwrap_or_default()
}

fn list_items(list: &[&str]) -> Vec<String> {
    match list {
        [single] if single.contains("::") => single.split("::").map(|item| item.trim().to_owned()).collect(),
        [single] => single.replace("\\,", "\0").split(',').map(|item| item.trim().replace('\0', ",")).collect(),
        list => list.iter().map(|&item| item.to_owned()).collect(),
    }
}

fn positive<N: std::str::FromStr>(digits: &str) -> Option<N> {
    let leads = digits.starts_with(|char: char| ('1'..='9').contains(&char));
    if leads && digits.bytes().all(|byte| byte.is_ascii_digit()) { digits.parse().ok() } else { None }
}

fn dice(formula: &str) -> Option<(u16, u64, i64)> {
    let (count, rest) = formula.split_once(['d', 'D'])?;
    let count = if count.is_empty() { 1 } else { positive(count)? };
    let at = rest.find(['+', '-']).unwrap_or(rest.len());
    let modifier = match &rest[at..] {
        "" => 0,
        signed if signed.len() > 1 && signed[1..].bytes().all(|byte| byte.is_ascii_digit()) => signed.parse().ok()?,
        _ => return None,
    };
    Some((count, positive(&rest[..at])?, modifier))
}

fn utc_offset(spec: &str) -> Option<i64> {
    let utc = spec.get(..3).is_some_and(|prefix| prefix.eq_ignore_ascii_case("utc"));
    let signed = spec.get(3..).filter(|signed| utc && signed.starts_with(['+', '-']))?;
    signed[1..].bytes().all(|byte| byte.is_ascii_digit()).then(|| signed.parse().ok()).flatten()
}

fn humanize(seconds: f64) -> String {
    let round = |value: f64| value.round() as i64;
    let days = seconds / 86_400.0;
    let (minutes, hours, months) = (round(seconds / 60.0), round(seconds / 3600.0), round(days * 4800.0 / 146_097.0));
    let (years, days) = (round(days * 400.0 / 146_097.0), round(days));
    match () {
        () if round(seconds) < 45 => "a few seconds".to_owned(),
        () if minutes <= 1 => "a minute".to_owned(),
        () if minutes < 45 => format!("{minutes} minutes"),
        () if hours <= 1 => "an hour".to_owned(),
        () if hours < 22 => format!("{hours} hours"),
        () if days <= 1 => "a day".to_owned(),
        () if days < 26 => format!("{days} days"),
        () if months <= 1 => "a month".to_owned(),
        () if months < 11 => format!("{months} months"),
        () if years <= 1 => "a year".to_owned(),
        () => format!("{years} years"),
    }
}

fn plain_spaces(text: &str) -> String {
    text.replace(['\u{202F}', '\u{A0}'], " ")
}

pub(crate) fn holds_original(text: &str) -> bool {
    let opened = text.char_indices().filter_map(|(at, _)| text[at..].strip_prefix("{{"));
    opened.filter(|rest| !rest.starts_with('{')).any(|rest| {
        let rest = rest.trim_start();
        let named = rest.get(..ORIGINAL.len()).is_some_and(|name| name.eq_ignore_ascii_case(ORIGINAL));
        named && rest[ORIGINAL.len()..].trim_start().starts_with("}}")
    })
}

fn trimmed(text: String) -> String {
    if !text.contains(TRIM) {
        return text;
    }
    let mut pieces = text.split(TRIM);
    let mut out = pieces.next().unwrap_or_default().to_owned();
    for mut piece in pieces {
        while out.ends_with('\n') {
            out.pop();
            if out.ends_with('\r') {
                out.pop();
            }
        }
        while let Some(rest) = piece.strip_prefix('\n').or_else(|| piece.strip_prefix("\r\n")) {
            piece = rest;
        }
        out.push_str(piece);
    }
    out
}

impl Macros {
    pub fn new<'m>(
        persona: &str,
        character: &str,
        chat_id: &str,
        history: impl DoubleEndedIterator<Item = &'m Message>,
    ) -> Macros {
        let mut seed = [0; 8];
        let _ = SystemRandom::new().fill(&mut seed);
        Macros {
            persona: persona.to_owned(),
            character: character.to_owned(),
            chat_id: chat_id.to_owned(),
            now: Zoned::now(),
            locale: crate::text::locale().cloned().unwrap_or(locale!("en-US")),
            idle_since: idle_since(history),
            random: Cell::new(u64::from_le_bytes(seed)),
        }
    }

    pub fn expand(&self, text: &str) -> String {
        self.expand_with(text, false, None, None)
    }

    pub(crate) fn expand_deferring_outlets(&self, text: &str) -> String {
        self.expand_with(text, true, None, None)
    }

    pub(crate) fn expand_with_original(&self, text: &str, original: &str) -> String {
        self.expand_with(text, true, Some(original), None)
    }

    pub(crate) fn expand_escaping(&self, text: &str, escape: fn(&str) -> String) -> String {
        self.expand_with(text, false, None, Some(escape))
    }

    fn expand_with(
        &self,
        text: &str,
        outlets: bool,
        mut original: Option<&str>,
        escape: Option<fn(&str) -> String>,
    ) -> String {
        if !text.contains("{{") {
            return text.to_owned();
        }
        let hash = xxh3_64(text.as_bytes());
        let (mut out, mut frames) = (String::with_capacity(text.len()), Vec::<Frame>::new());
        let mut at = 0;
        while let Some(char) = text[at..].chars().next() {
            let rest = &text[at..];
            at += if rest.starts_with("{{") && !rest.starts_with("{{{") {
                frames.push(Frame { start: at, text: String::new(), separators: Vec::new() });
                2
            } else if rest.starts_with("}}")
                && let Some(frame) = frames.pop()
            {
                let value = self.call(&frame, hash, outlets, &mut original);
                match (frames.last_mut(), escape) {
                    (Some(parent), _) => parent.text.push_str(&value),
                    (None, Some(escape)) if value != TRIM => out.push_str(&escape(&value)),
                    (None, _) => out.push_str(&value),
                }
                2
            } else if rest.starts_with("::")
                && let Some(frame) = frames.last_mut()
            {
                frame.separators.push(frame.text.len());
                frame.text.push_str("::");
                2
            } else {
                frames.last_mut().map_or(&mut out, |frame| &mut frame.text).push(char);
                char.len_utf8()
            };
        }
        while let Some(frame) = frames.pop() {
            let parent = frames.last_mut().map_or(&mut out, |parent| &mut parent.text);
            parent.push_str("{{");
            parent.push_str(&frame.text);
        }
        trimmed(out)
    }

    fn call(&self, frame: &Frame, hash: u64, outlets: bool, original: &mut Option<&str>) -> String {
        let inner = frame.text.as_str();
        let body = inner.trim_start();
        if body.starts_with("//") {
            return String::new();
        }
        let end = body.find(|char: char| char.is_whitespace() || char == ':').unwrap_or(body.len());
        let rest = body[end..].trim_start();
        let opened = inner.len() - rest.len();
        let args: Vec<&str> = match rest {
            "" => Vec::new(),
            _ if frame.separators.first() == Some(&opened) => (frame.separators.iter().enumerate())
                .map(|(index, &cut)| {
                    inner[cut + 2..frame.separators.get(index + 1).copied().unwrap_or(inner.len())].trim()
                })
                .collect(),
            _ => vec![rest.strip_prefix(':').unwrap_or(rest).trim()],
        };
        let name = body[..end].to_lowercase();
        let legacy = name.strip_prefix("time_").and(body.get(5..end));
        let value = match (name.as_str(), args.as_slice()) {
            ("user", []) => Some(self.persona.clone()),
            ("char", []) => Some(self.character.clone()),
            ("random", list) => Some(choose(list_items(list), self.next())),
            ("pick", list) => {
                let seed = xxh3_64(format!("{}-{hash}-{}", self.chat_id, frame.start).as_bytes());
                Some(choose(list_items(list), mix(seed)))
            }
            ("roll", [formula]) => Some(self.roll(formula)),
            ("time", []) => Some(self.time(None)),
            ("time", [offset]) => Some(self.time(Some(offset))),
            ("date", []) => Some(self.date()),
            ("weekday", []) => Some(self.weekday()),
            ("idle_duration" | "idleduration", []) => Some(self.idle_duration()),
            ("newline", []) => Some("\n".to_owned()),
            ("newline", [count]) => count.parse().ok().map(|count: u16| "\n".repeat(count.into())),
            ("trim", [] | [_]) => Some(TRIM.to_owned()),
            ("outlet", [name]) if outlets && !name.is_empty() => {
                Some(format!("{OUTLET_OPEN}{}{OUTLET_CLOSE}", name.replace(',', &OUTLET_COMMA.to_string())))
            }
            ("outlet", [_]) => Some(String::new()),
            (ORIGINAL, []) => {
                Some(original.take().map(|raw| self.expand_with(raw, outlets, None, None)).unwrap_or_default())
            }
            (_, []) if legacy.and_then(utc_offset).is_some() => Some(self.time(legacy)),
            _ => None,
        };
        value.unwrap_or_else(|| {
            let known =
                "user char random pick roll time date weekday idle_duration idleduration newline trim outlet original";
            if known.split(' ').any(|known| known == name) {
                warn!("Left the macro {{{{{inner}}}}} as written: {name} does not take those arguments");
            }
            format!("{{{{{inner}}}}}")
        })
    }

    fn next(&self) -> u64 {
        let state = self.random.get().wrapping_add(0x9E37_79B9_7F4A_7C15);
        self.random.set(state);
        mix(state)
    }

    pub(crate) fn draw(&self, bound: u64) -> u64 {
        below(self.next(), bound)
    }

    pub(crate) fn percent(&self) -> i64 {
        self.draw(100) as i64 + 1
    }

    fn roll(&self, formula: &str) -> String {
        let digits = !formula.is_empty() && formula.bytes().all(|byte| byte.is_ascii_digit());
        let formula = if digits { format!("1d{formula}") } else { formula.to_owned() };
        let Some((count, sides, modifier)) = dice(&formula) else {
            warn!("Invalid roll formula: {formula}");
            return String::new();
        };
        let rolled: i128 = (0..count).map(|_| i128::from(below(self.next(), sides)) + 1).sum();
        (rolled + i128::from(modifier)).to_string()
    }

    fn time(&self, offset: Option<&str>) -> String {
        let time = match offset.and_then(utc_offset) {
            Some(hours) => (self.now.timestamp().to_zoned(TimeZone::UTC).time())
                .wrapping_add(SignedDuration::from_hours(hours.rem_euclid(24))),
            None => self.now.time(),
        };
        let shown = Time::try_new(time.hour() as u8, time.minute() as u8, 0, 0).ok();
        let formatter = NoCalendarFormatter::try_new((&self.locale).into(), T::hm()).ok();
        match (formatter, shown) {
            (Some(formatter), Some(shown)) => plain_spaces(&formatter.format(&shown).to_string()),
            _ => time.strftime("%H:%M").to_string(),
        }
    }

    fn calendar_date(&self) -> Option<Date<Gregorian>> {
        let date: civil::Date = self.now.date();
        Date::try_new_gregorian(i32::from(date.year()), date.month() as u8, date.day() as u8).ok()
    }

    fn date(&self) -> String {
        let formatter = FixedCalendarDateTimeFormatter::<Gregorian, _>::try_new((&self.locale).into(), YMD::long());
        match (formatter.ok(), self.calendar_date()) {
            (Some(formatter), Some(date)) => plain_spaces(&formatter.format(&date).to_string()),
            _ => self.now.strftime("%B %-d, %Y").to_string(),
        }
    }

    fn weekday(&self) -> String {
        let formatter = FixedCalendarDateTimeFormatter::<Gregorian, _>::try_new((&self.locale).into(), E::long());
        match (formatter.ok(), self.calendar_date()) {
            (Some(formatter), Some(date)) => plain_spaces(&formatter.format(&date).to_string()),
            _ => self.now.strftime("%A").to_string(),
        }
    }

    fn idle_duration(&self) -> String {
        match self.idle_since {
            Some(since) => humanize(self.now.timestamp().duration_since(since.jiff()).as_secs_f64().abs()),
            None => "just now".to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashSet};

    use super::*;
    use crate::chat::{Message, Source};

    fn said(role: Role, at: &str) -> Message {
        let mut message = Message::with_participant(role, "Anyone", String::new(), &Source::default());
        message.time_created = Timestamp::from_jiff(at.parse().unwrap()).unwrap();
        message
    }

    fn macros(locale: Locale, history: &[Message]) -> Macros {
        Macros {
            persona: "Ada".to_owned(),
            character: "Nyx".to_owned(),
            chat_id: "chat".to_owned(),
            now: "2026-10-17T17:32:06-04:00[-04:00]".parse().unwrap(),
            locale,
            idle_since: idle_since(history.iter()),
            random: Cell::new(7),
        }
    }

    fn expand(text: &str) -> String {
        macros(locale!("en-US"), &[]).expand(text)
    }

    #[test]
    fn a_macro_reads_in_each_form_and_nests_inside_out() {
        for (text, expanded) in [
            ("{{user}} and {{char}}", "Ada and Nyx"),
            ("{{ USER }} and {{Char}}", "Ada and Nyx"),
            ("{{roll 1d1}} {{roll:2d1}} {{roll::3d1}} {{roll :: 4d1 }}", "1 2 3 4"),
            ("{{random::{{user}}}}", "Ada"),
            ("{{random:a::a}} {{random:\\,,\\,}} {{random::b,b}}", "a , b"),
            ("{{{user}}}", "{Ada}"),
            ("{{unknown::{{user}}}} {{user::x}} {{newline::many}}", "{{unknown::Ada}} {{user::x}} {{newline::many}}"),
            ("{{random::{{user}}", "{{random::Ada"),
            ("}} {{ }}", "}} {{ }}"),
        ] {
            assert_eq!(expand(text), expanded, "{text}");
        }
    }

    #[test]
    fn random_picks_any_item_and_pick_one_fixed_by_the_chat_the_text_and_the_place() {
        let en = macros(locale!("en-US"), &[]);
        let drawn: HashSet<String> = (0..64).map(|_| en.expand("{{random::a::b::c}}")).collect();
        assert_eq!(drawn.len(), 3, "{drawn:?}");
        assert_eq!(expand("{{random}}{{random::}}{{pick}}"), "");
        let text = "{{pick::a::b::c::d::e::f::g::h}} {{pick::a::b::c::d::e::f::g::h}}";
        let picked = en.expand(text);
        assert_eq!(en.expand(text), picked, "the same chat, text and place pick the same");
        let forks = (0..16).map(|fork| Macros { chat_id: format!("fork {fork}"), ..macros(locale!("en-US"), &[]) });
        assert!(forks.map(|fork| fork.expand(text)).collect::<HashSet<_>>().len() > 1, "a fork can pick another");
    }

    #[test]
    fn a_roll_totals_its_dice_and_modifier_and_an_invalid_formula_gives_nothing() {
        let en = macros(locale!("en-US"), &[]);
        assert_eq!(en.expand("{{roll::3d1+4}} {{roll::2D1-5}} {{roll::1}} {{roll::d1}}"), "7 -3 1 1");
        let totals: Vec<i64> = (0..64).map(|_| en.expand("{{roll::2d6}}").parse().unwrap()).collect();
        assert!(totals.iter().all(|total| (2..=12).contains(total)), "{totals:?}");
        for invalid in ["{{roll::0d6}}", "{{roll::d0}}", "{{roll::2d6+}}", "{{roll::many}}", "{{roll::1d6x}}"] {
            assert_eq!(en.expand(invalid), "", "{invalid}");
        }
    }

    #[test]
    fn the_time_the_date_and_the_weekday_read_in_the_locale() {
        let en = macros(locale!("en-US"), &[]);
        assert_eq!(en.expand("{{time}}, {{weekday}}, {{date}}"), "5:32 PM, Saturday, October 17, 2026");
        let offsets = "{{time::UTC+2}} {{time_UTC-7}} {{time::UTC+30}} {{time::utc+2}} {{TIME_utc-7}} {{time::noon}}";
        assert_eq!(en.expand(offsets), "11:32 PM 2:32 PM 3:32 AM 11:32 PM 2:32 PM 5:32 PM");
        let de = macros(locale!("de-DE"), &[]);
        assert_eq!(de.expand("{{time}}, {{weekday}}, {{date}}"), "17:32, Samstag, 17. Oktober 2026");
    }

    #[test]
    fn the_idle_duration_counts_from_the_users_previous_message_in_moment_s_words() {
        for (seconds, worded) in [
            (44, "a few seconds"),
            (45, "a minute"),
            (90, "2 minutes"),
            (44 * 60, "44 minutes"),
            (45 * 60, "an hour"),
            (21 * 3600, "21 hours"),
            (22 * 3600, "a day"),
            (36 * 3600, "2 days"),
            (25 * 86_400, "25 days"),
            (26 * 86_400, "a month"),
            (46 * 86_400, "2 months"),
            (319 * 86_400, "10 months"),
            (320 * 86_400, "a year"),
            (548 * 86_400, "2 years"),
        ] {
            assert_eq!(humanize(f64::from(seconds)), worded, "{seconds}");
        }
        let history = [
            said(Role::User, "2026-10-17T21:00:06Z"),
            said(Role::Assistant, "2026-10-17T21:10:00Z"),
            said(Role::User, "2026-10-17T21:30:00Z"),
            said(Role::System, "2026-10-17T21:31:00Z"),
        ];
        let en = macros(locale!("en-US"), &history);
        assert_eq!(en.expand("{{idle_duration}} {{idleDuration}}"), "32 minutes 32 minutes");
        assert_eq!(macros(locale!("en-US"), &history[1..]).expand("{{idle_duration}}"), "just now");
    }

    #[test]
    fn a_percent_is_a_whole_number_from_1_to_100() {
        let en = macros(locale!("en-US"), &[]);
        let percents: BTreeSet<i64> = (0..10_000).map(|_| en.percent()).collect();
        assert_eq!(percents, (1..=100).collect());
    }

    #[test]
    fn an_outlet_gives_nothing_unless_deferred_and_a_deferred_one_fills_by_its_trimmed_name() {
        let en = macros(locale!("en-US"), &[]);
        assert_eq!(en.expand("a{{outlet::Notes}}b{{outlet:: }}c"), "abc");
        let text = "{{outlet:: Notes }}, {{random::{{outlet::Gold, Silver}}}}, {{pick:{{outlet::A,B}}}}, {{outlet}}";
        let deferred = en.expand_deferring_outlets(text);
        assert_eq!(fill_outlets(&deferred, |name| format!("<{name}>")), "<Notes>, <Gold, Silver>, <A,B>, {{outlet}}");
    }

    #[test]
    fn original_inserts_its_expanded_text_at_its_first_use_and_nothing_anywhere_else() {
        let en = macros(locale!("en-US"), &[]);
        let card = "{{ORIGINAL}} then {{original}}, {{original::x}}";
        assert_eq!(en.expand_with_original(card, "Hi {{user}}."), "Hi Ada. then , {{original::x}}");
        assert_eq!(en.expand("a{{original}}b"), "ab");
        assert_eq!(en.expand_with_original("{{{original}}}", "Hi."), "{Hi.}", "a third brace is text");
        assert!(holds_original("Lead. {{ Original }}") && holds_original("{{{original}}}"));
        assert!(!holds_original("{{original::x}} {{originals}} original"));
    }

    #[test]
    fn newlines_comments_and_trims() {
        assert_eq!(expand("a{{newline}}b{{newline::3}}c{{newline::0}}"), "a\nb\n\n\nc");
        assert_eq!(expand("{{// a note :: about {{user}}}}kept"), "kept");
        assert_eq!(expand("Top\n\n{{trim}}\r\n\nBottom {{random::{{trim}}}}\nend"), "TopBottom end");
    }

    #[test]
    fn formatting_output_trims_an_incomplete_last_sentence() {
        let template = ContextTemplate { trim_spaces: true, trim_incomplete_sentences: true, ..Default::default() };
        let format = |text, output| apply_context_formatting(&template, text, output);
        assert_eq!(format("\"It holds.\" She checked the rope again and then", true), "\"It holds.\"");
        assert_eq!(format("No terminator here", true), "No terminator here");
        assert_eq!(format("Wait… “Really?”» and", true), "Wait… “Really?”»");
        assert_eq!(format(" Done. and ", false), "Done. and");
    }

    #[test]
    fn normalizing_caps_line_feed_runs_at_two_and_trims() {
        let template = ContextTemplate { normalize_whitespace: true, trim_spaces: false, ..Default::default() };
        assert_eq!(apply_context_formatting(&template, "\n a\n\n\n\nb\r\n\n\nc \t", false), "a\n\nb\r\n\nc");
    }
}
