use std::cell::Cell;

use log::warn;
use ring::rand::{SecureRandom, SystemRandom};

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
    text: String,
    separators: Vec<usize>,
}

pub struct Macros {
    persona: String,
    character: String,
    random: Cell<u64>,
}

fn below(random: u64, bound: u64) -> u64 {
    ((u128::from(random) * u128::from(bound)) >> 64) as u64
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
    pub fn new(persona: &str, character: &str) -> Macros {
        let mut seed = [0; 8];
        let _ = SystemRandom::new().fill(&mut seed);
        Macros {
            persona: persona.to_owned(),
            character: character.to_owned(),
            random: Cell::new(u64::from_le_bytes(seed)),
        }
    }

    pub fn expand(&self, text: &str) -> String {
        self.expand_with(text, false, None)
    }

    pub(crate) fn expand_deferring_outlets(&self, text: &str) -> String {
        self.expand_with(text, true, None)
    }

    pub(crate) fn expand_with_original(&self, text: &str, original: &str) -> String {
        self.expand_with(text, true, Some(original))
    }

    fn expand_with(&self, text: &str, outlets: bool, mut original: Option<&str>) -> String {
        if !text.contains("{{") {
            return text.to_owned();
        }
        let (mut out, mut frames) = (String::with_capacity(text.len()), Vec::<Frame>::new());
        let mut at = 0;
        while let Some(char) = text[at..].chars().next() {
            let rest = &text[at..];
            at += if rest.starts_with("{{") && !rest.starts_with("{{{") {
                frames.push(Frame { text: String::new(), separators: Vec::new() });
                2
            } else if rest.starts_with("}}")
                && let Some(frame) = frames.pop()
            {
                let value = self.call(&frame, outlets, &mut original);
                frames.last_mut().map_or(&mut out, |parent| &mut parent.text).push_str(&value);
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

    fn call(&self, frame: &Frame, outlets: bool, original: &mut Option<&str>) -> String {
        let inner = frame.text.as_str();
        let body = inner.trim_start();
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
        let value = match (name.as_str(), args.as_slice()) {
            ("user", []) => Some(self.persona.clone()),
            ("char", []) => Some(self.character.clone()),
            ("random", list) => {
                let items: Vec<String> = match list {
                    [single] if single.contains("::") => {
                        single.split("::").map(|item| item.trim().to_owned()).collect()
                    }
                    [single] => {
                        single.replace("\\,", "\0").split(',').map(|item| item.trim().replace('\0', ",")).collect()
                    }
                    list => list.iter().map(|&item| item.to_owned()).collect(),
                };
                let index = self.draw(items.len() as u64) as usize;
                Some(items.into_iter().nth(index).unwrap_or_default())
            }
            ("roll", [formula]) => Some(self.roll(formula)),
            ("newline", []) => Some("\n".to_owned()),
            ("newline", [count]) => count.parse().ok().map(|count: u16| "\n".repeat(count.into())),
            ("trim", [] | [_]) => Some(TRIM.to_owned()),
            ("outlet", [name]) if outlets && !name.is_empty() => {
                Some(format!("{OUTLET_OPEN}{}{OUTLET_CLOSE}", name.replace(',', &OUTLET_COMMA.to_string())))
            }
            ("outlet", [_]) => Some(String::new()),
            (ORIGINAL, []) => Some(original.take().map(|raw| self.expand_with(raw, outlets, None)).unwrap_or_default()),
            _ => None,
        };
        value.unwrap_or_else(|| {
            let known = "user char random roll newline trim outlet original";
            if known.split(' ').any(|known| known == name) {
                warn!("Left the macro {{{{{inner}}}}} as written: {name} does not take those arguments");
            }
            format!("{{{{{inner}}}}}")
        })
    }

    fn next(&self) -> u64 {
        let state = self.random.get().wrapping_add(0x9E37_79B9_7F4A_7C15);
        self.random.set(state);
        let mixed = (state ^ (state >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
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
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashSet};

    use super::*;

    fn macros() -> Macros {
        Macros { persona: "Ada".to_owned(), character: "Nyx".to_owned(), random: Cell::new(7) }
    }

    fn expand(text: &str) -> String {
        macros().expand(text)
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
    fn random_picks_any_item_and_an_empty_list_gives_nothing() {
        let en = macros();
        let drawn: HashSet<String> = (0..64).map(|_| en.expand("{{random::a::b::c}}")).collect();
        assert_eq!(drawn.len(), 3, "{drawn:?}");
        assert_eq!(expand("{{random}}{{random::}}"), "");
    }

    #[test]
    fn a_roll_totals_its_dice_and_modifier_and_an_invalid_formula_gives_nothing() {
        let en = macros();
        assert_eq!(en.expand("{{roll::3d1+4}} {{roll::2D1-5}} {{roll::1}} {{roll::d1}}"), "7 -3 1 1");
        let totals: Vec<i64> = (0..64).map(|_| en.expand("{{roll::2d6}}").parse().unwrap()).collect();
        assert!(totals.iter().all(|total| (2..=12).contains(total)), "{totals:?}");
        for invalid in ["{{roll::0d6}}", "{{roll::d0}}", "{{roll::2d6+}}", "{{roll::many}}", "{{roll::1d6x}}"] {
            assert_eq!(en.expand(invalid), "", "{invalid}");
        }
    }

    #[test]
    fn a_percent_is_a_whole_number_from_1_to_100() {
        let en = macros();
        let percents: BTreeSet<i64> = (0..10_000).map(|_| en.percent()).collect();
        assert_eq!(percents, (1..=100).collect());
    }

    #[test]
    fn an_outlet_gives_nothing_unless_deferred_and_a_deferred_one_fills_by_its_trimmed_name() {
        let en = macros();
        assert_eq!(en.expand("a{{outlet::Notes}}b{{outlet:: }}c"), "abc");
        let text = "{{outlet:: Notes }}, {{random::{{outlet::Gold, Silver}}}}, {{outlet}}";
        let deferred = en.expand_deferring_outlets(text);
        assert_eq!(fill_outlets(&deferred, |name| format!("<{name}>")), "<Notes>, <Gold, Silver>, {{outlet}}");
    }

    #[test]
    fn original_inserts_its_expanded_text_at_its_first_use_and_nothing_anywhere_else() {
        let en = macros();
        let card = "{{ORIGINAL}} then {{original}}, {{original::x}}";
        assert_eq!(en.expand_with_original(card, "Hi {{user}}."), "Hi Ada. then , {{original::x}}");
        assert_eq!(en.expand("a{{original}}b"), "ab");
        assert_eq!(en.expand_with_original("{{{original}}}", "Hi."), "{Hi.}", "a third brace is text");
        assert!(holds_original("Lead. {{ Original }}") && holds_original("{{{original}}}"));
        assert!(!holds_original("{{original::x}} {{originals}} original"));
    }

    #[test]
    fn newlines_and_trims() {
        assert_eq!(expand("a{{newline}}b{{newline::3}}c{{newline::0}}"), "a\nb\n\n\nc");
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
