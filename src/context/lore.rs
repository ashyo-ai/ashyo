use std::borrow::Cow;
use std::cmp::Reverse;

use fancy_regex::{Regex, RegexBuilder};

use crate::config::{ContextSection, ContextTemplate, LoreBook, LoreEntry, LorePosition, LoreSettings, REGEX_FLAGS};
use crate::prompt::{Candidate, CandidateKind, Lore, Macros, Role, apply_context_formatting, trim_whitespace};

use super::{Collector, Provenance, Transcript, Trigger};

struct Fired<'a> {
    book: &'a LoreBook,
    index: usize,
    trigger: Trigger,
}

impl Fired<'_> {
    fn entry(&self) -> &LoreEntry {
        &self.book.entries[self.index]
    }
}

pub(super) struct Activated<'a> {
    merged: Vec<Fired<'a>>,
    placed: Vec<usize>,
}

fn has_unescaped_slash(pattern: &str) -> bool {
    pattern.match_indices('/').any(|(at, _)| !pattern[..at].ends_with('\\'))
}

fn parse_regex(key: &str) -> Option<Regex> {
    let rest = key.strip_prefix('/')?;
    let close = rest.rfind('/')?;
    let (pattern, flags) = (&rest[..close], &rest[close + 1..]);
    let repeated = flags.char_indices().any(|(at, flag)| flags[..at].contains(flag));
    if pattern.is_empty() || !flags.chars().all(|flag| REGEX_FLAGS.contains(flag)) || repeated {
        return None;
    }
    if has_unescaped_slash(pattern) {
        return None;
    }
    let pattern = pattern.replace("\\/", "/");
    let pattern = if flags.contains('y') { format!("\\A(?:{pattern})") } else { pattern };
    RegexBuilder::new(&pattern)
        .case_insensitive(flags.contains('i'))
        .multi_line(flags.contains('m'))
        .dot_matches_new_line(flags.contains('s'))
        .build()
        .ok()
}

fn is_word(char: char) -> bool {
    char.is_ascii_alphanumeric() || char == '_'
}

fn stands_alone(haystack: &str, key: &str) -> bool {
    let mut from = 0;
    while let Some(found) = haystack[from..].find(key) {
        let start = from + found;
        let before = haystack[..start].chars().next_back();
        let after = haystack[start + key.len()..].chars().next();
        if !before.is_some_and(is_word) && !after.is_some_and(is_word) {
            return true;
        }
        from = start + haystack[start..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

struct Scan {
    text: String,
    folded: String,
}

struct Matching<'a> {
    scan: Option<Scan>,
    macros: &'a Macros,
    settings: &'a LoreSettings,
}

fn matches(scan: &Scan, key: &str, case_sensitive: bool, whole_words: bool) -> bool {
    if let Some(regex) = parse_regex(key) {
        return regex.is_match(&scan.text).unwrap_or(false);
    }
    let (haystack, key): (&str, Cow<str>) =
        if case_sensitive { (&scan.text, key.into()) } else { (&scan.folded, key.to_lowercase().into()) };
    if !whole_words || key.split_whitespace().nth(1).is_some() {
        haystack.contains(key.as_ref())
    } else {
        stands_alone(haystack, &key)
    }
}

fn scan_text(transcript: &Transcript, depth: usize, names: bool) -> String {
    let count = transcript.len();
    (count.saturating_sub(depth)..count)
        .rev()
        .map(|index| {
            let message = transcript.message(index);
            match names {
                true => format!("{}: {}", message.participant(), message.content()),
                false => message.content().to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn matched_key<'a>(keys: &'a [String], scan: &Scan, entry: &LoreEntry, matching: &Matching) -> Option<&'a str> {
    let whole_words = matching.settings.lore_match_whole_words;
    keys.iter().map(|key| trim_whitespace(key)).find(|key| {
        let expanded = matching.macros.expand(key);
        let expanded = trim_whitespace(&expanded);
        !expanded.is_empty() && matches(scan, expanded, entry.case_sensitive, whole_words)
    })
}

fn trigger(entry: &LoreEntry, matching: &Matching) -> Option<Trigger> {
    if !entry.enabled {
        return None;
    }
    if entry.constant {
        return Some(Trigger::Constant);
    }
    let scan = matching.scan.as_ref()?;
    let key = matched_key(&entry.keys, scan, entry, matching)?.to_owned();
    let selective = entry.selective && entry.secondary_keys.iter().any(|key| !trim_whitespace(key).is_empty());
    if !selective {
        return Some(Trigger::Matched { key });
    }
    let secondary = matched_key(&entry.secondary_keys, scan, entry, matching)?.to_owned();
    Some(Trigger::MatchedWith { key, secondary })
}

fn scan(transcript: &Transcript, settings: &LoreSettings) -> Option<Scan> {
    let depth = usize::try_from(settings.lore_scan_depth).unwrap_or(0);
    (depth > 0 && !transcript.is_empty()).then(|| {
        let text = scan_text(transcript, depth, settings.lore_include_names);
        Scan { folded: text.to_lowercase(), text }
    })
}

pub(super) fn activate_lore<'a>(
    sources: &[Vec<&'a LoreBook>],
    transcript: &Transcript,
    macros: &Macros,
    settings: &LoreSettings,
) -> Activated<'a> {
    let matching = Matching { scan: scan(transcript, settings), macros, settings };
    let mut merged = Vec::new();
    for books in sources {
        let start = merged.len();
        for &book in books {
            let fired = (book.entries.iter().enumerate())
                .filter_map(|(index, entry)| Some(Fired { book, index, trigger: trigger(entry, &matching)? }));
            merged.extend(fired);
        }
        merged[start..].sort_by_key(|fired: &Fired| Reverse(fired.entry().insertion_order));
    }
    let mut placed: Vec<usize> = (0..merged.len()).collect();
    placed.sort_by_key(|&at| merged[at].entry().insertion_order);
    Activated { merged, placed }
}

pub(super) fn collect_lore_candidates(
    candidates: &mut Vec<Candidate>,
    (template, macros): (&ContextTemplate, &Macros),
    activated: &Activated,
    section: ContextSection,
) {
    let (kind, position) = match section {
        ContextSection::LoreEarly => (CandidateKind::LoreEarly, LorePosition::BeforeChar),
        _ => (CandidateKind::LoreLate, LorePosition::AfterChar),
    };
    for &at in &activated.placed {
        let fired = &activated.merged[at];
        let entry = fired.entry();
        if entry.position != position {
            continue;
        }
        let content = apply_context_formatting(template, &macros.expand(&entry.content), false);
        if content.is_empty() {
            continue;
        }
        let priority = entry.priority.unwrap_or(0).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        candidates.push(Candidate {
            source_id: Some(fired.book.name.clone()),
            lore: Some(Lore { entry: fired.index, label: entry.label(), merge_position: at }),
            provenance: Provenance { collector: Collector::LoreBook, trigger: fired.trigger.clone() },
            ..Candidate::new(kind, Role::System, content, priority, Collector::LoreBook)
        });
    }
}
