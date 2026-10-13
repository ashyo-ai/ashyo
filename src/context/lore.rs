use std::borrow::Cow;

use fancy_regex::{Regex, RegexBuilder};

use crate::config::{ContextSection, ContextTemplate, LoreBook, LoreEntry, LorePosition, REGEX_FLAGS};
use crate::prompt::{
    Candidate, CandidateKind, Inputs, Lore, Role, apply_context_formatting, expand_participant_names, trim_whitespace,
};

use super::{Collector, Provenance, Transcript, Trigger};

pub(super) struct Activated<'a> {
    book: &'a LoreBook,
    entries: Vec<(usize, Trigger)>,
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

fn matches(scan: &Scan, key: &str, case_sensitive: bool) -> bool {
    if let Some(regex) = parse_regex(key) {
        return regex.is_match(&scan.text).unwrap_or(false);
    }
    let (haystack, key): (&str, Cow<str>) =
        if case_sensitive { (&scan.text, key.into()) } else { (&scan.folded, key.to_lowercase().into()) };
    if key.split_whitespace().nth(1).is_some() { haystack.contains(key.as_ref()) } else { stands_alone(haystack, &key) }
}

fn scan_text(transcript: &Transcript, depth: usize) -> String {
    let count = transcript.len();
    (count.saturating_sub(depth)..count)
        .rev()
        .map(|index| {
            let message = transcript.message(index);
            format!("{}: {}", message.participant(), message.content())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn matched_key<'a>(keys: &'a [String], haystack: &Scan, entry: &LoreEntry, inputs: &Inputs) -> Option<&'a str> {
    keys.iter().map(|key| trim_whitespace(key)).find(|key| {
        let expanded = expand_participant_names(key, &inputs.persona, &inputs.character);
        let expanded = trim_whitespace(&expanded);
        !expanded.is_empty() && matches(haystack, expanded, entry.case_sensitive)
    })
}

fn trigger(entry: &LoreEntry, haystack: Option<&Scan>, inputs: &Inputs) -> Option<Trigger> {
    if !entry.enabled {
        return None;
    }
    if entry.constant {
        return Some(Trigger::Constant);
    }
    let haystack = haystack?;
    let key = matched_key(&entry.keys, haystack, entry, inputs)?.to_owned();
    let selective = entry.selective && entry.secondary_keys.iter().any(|key| !trim_whitespace(key).is_empty());
    if !selective {
        return Some(Trigger::Matched { key });
    }
    let secondary = matched_key(&entry.secondary_keys, haystack, entry, inputs)?.to_owned();
    Some(Trigger::MatchedWith { key, secondary })
}

pub(super) fn activate_lore<'a>(book: &'a LoreBook, transcript: &Transcript, inputs: &Inputs) -> Activated<'a> {
    let depth = usize::try_from(book.scan_depth).unwrap_or(0);
    let scan = (depth > 0 && !transcript.is_empty()).then(|| {
        let text = scan_text(transcript, depth);
        Scan { folded: text.to_lowercase(), text }
    });
    let mut entries: Vec<(usize, Trigger)> = (book.entries.iter().enumerate())
        .filter_map(|(index, entry)| Some((index, trigger(entry, scan.as_ref(), inputs)?)))
        .collect();
    entries.sort_by_key(|(index, _)| book.entries[*index].insertion_order);
    Activated { book, entries }
}

pub(super) fn collect_lore_candidates(
    candidates: &mut Vec<Candidate>,
    template: &ContextTemplate,
    activated: &Activated,
    section: ContextSection,
) {
    let (kind, position) = match section {
        ContextSection::LoreEarly => (CandidateKind::LoreEarly, LorePosition::BeforeChar),
        _ => (CandidateKind::LoreLate, LorePosition::AfterChar),
    };
    for (index, trigger) in &activated.entries {
        let entry = &activated.book.entries[*index];
        if entry.position != position {
            continue;
        }
        let content = apply_context_formatting(template, &entry.content, false);
        if content.is_empty() {
            continue;
        }
        let priority = entry.priority.unwrap_or(0).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        candidates.push(Candidate {
            source_id: Some(activated.book.name.clone()),
            lore: Some(Lore { entry: *index, label: entry.label() }),
            provenance: Provenance { collector: Collector::LoreBook, trigger: trigger.clone() },
            ..Candidate::new(kind, Role::System, content, priority, Collector::LoreBook)
        });
    }
}
