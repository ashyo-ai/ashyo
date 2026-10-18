use std::borrow::Cow;
use std::cmp::Reverse;

use fancy_regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

use crate::config::{
    ContextSection, ContextTemplate, GenerationType, LoreBook, LoreEntry, LorePosition, LoreSettings, REGEX_FLAGS,
    SelectiveLogic,
};
use crate::prompt::{Candidate, CandidateKind, Lore, Macros, Role, apply_context_formatting, trim_whitespace};

use super::{
    Budget, Collector, Provenance, ScanSource, Transcript, Trigger, estimate_token_weight, measure_token_weight,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LoreBudget {
    pub used: i64,
    pub budget: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SkipReason {
    OverBudget { budget: i64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SkippedEntry {
    pub book: String,
    pub entry: usize,
    pub kind: CandidateKind,
    pub label: String,
    pub reason: SkipReason,
}

impl SkippedEntry {
    pub fn header(&self) -> String {
        match self.label.as_str() {
            "" => self.kind.label().to_owned(),
            label => format!("{} · {label}", self.kind.label()),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoreReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<LoreBudget>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<SkippedEntry>,
}

impl LoreReport {
    pub fn is_empty(&self) -> bool {
        self.budget.is_none() && self.skipped.is_empty()
    }
}

struct Fired<'a> {
    book: &'a LoreBook,
    index: usize,
    content: String,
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
    pub(super) report: LoreReport,
}

pub(super) struct Scene<'a> {
    pub(super) transcript: &'a Transcript<'a>,
    pub(super) template: &'a ContextTemplate,
    pub(super) macros: &'a Macros,
    pub(super) settings: &'a LoreSettings,
    pub(super) budget: Option<Budget>,
    pub(super) character: &'a str,
    pub(super) generation: GenerationType,
    pub(super) sources: &'a [(ScanSource, String)],
}

const KNOWN_DECORATORS: [&str; 2] = ["@@activate", "@@dont_activate"];

fn parse_decorators(content: &str) -> (Vec<&str>, &str) {
    let mut decorators = Vec::new();
    let mut fallback = false;
    let mut at = 0;
    for line in content.split('\n') {
        if !line.starts_with("@@") {
            return (decorators, &content[at..]);
        }
        at += line.len() + 1;
        let read = line.strip_prefix('@').filter(|_| line.starts_with("@@@"));
        if read.is_some() && !fallback {
            continue;
        }
        let read = read.unwrap_or(line);
        fallback = !KNOWN_DECORATORS.iter().any(|known| read.starts_with(known));
        if !fallback {
            decorators.push(read);
        }
    }
    (decorators, "")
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

fn standalone(haystack: &str, key: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(found) = haystack[from..].find(key) {
        let start = from + found;
        let before = haystack[..start].chars().next_back();
        let after = haystack[start + key.len()..].chars().next();
        if !before.is_some_and(is_word) && !after.is_some_and(is_word) {
            return Some(start);
        }
        from = start + haystack[start..].chars().next().map_or(1, char::len_utf8);
    }
    None
}

struct Folded {
    text: String,
    folded: String,
}

impl Folded {
    fn new(text: &str) -> Folded {
        Folded { text: text.to_owned(), folded: text.to_lowercase() }
    }
}

struct Window {
    lines: Folded,
    ends: Vec<(usize, usize)>,
}

impl Window {
    fn new(transcript: &Transcript, depth: usize, names: bool) -> Window {
        let mut window = Window { lines: Folded::new(""), ends: Vec::new() };
        let count = transcript.len();
        for index in (count.saturating_sub(depth)..count).rev() {
            let message = transcript.message(index);
            let line = match names {
                true => format!("{}: {}", message.participant(), message.content()),
                false => message.content().to_owned(),
            };
            let lines = &mut window.lines;
            if !window.ends.is_empty() {
                lines.text.push('\n');
                lines.folded.push('\n');
            }
            lines.folded.push_str(&line.to_lowercase());
            lines.text.push_str(&line);
            window.ends.push((lines.text.len(), lines.folded.len()));
        }
        window
    }

    fn scan(&self, depth: usize) -> (&str, &str) {
        let last = depth.min(self.ends.len()).checked_sub(1);
        let (text, folded) = last.map_or((0, 0), |last| self.ends[last]);
        (&self.lines.text[..text], &self.lines.folded[..folded])
    }
}

fn locate(key: &str, (text, folded): (&str, &str), case_sensitive: bool, whole_words: bool) -> Option<(usize, bool)> {
    if let Some(regex) = parse_regex(key) {
        return Some((regex.find(text).ok()??.start(), false));
    }
    let (haystack, key): (&str, Cow<str>) =
        if case_sensitive { (text, key.into()) } else { (folded, key.to_lowercase().into()) };
    let at = match whole_words && key.split_whitespace().nth(1).is_none() {
        true => standalone(haystack, &key),
        false => haystack.find(key.as_ref()),
    };
    Some((at?, !case_sensitive))
}

const FIELD_JOINER: &str = "\n\u{1}";

struct Haystack<'a> {
    text: Cow<'a, str>,
    folded: Cow<'a, str>,
    fields: Vec<(ScanSource, usize, usize)>,
    macros: &'a Macros,
    case_sensitive: bool,
    whole_words: bool,
}

impl Haystack<'_> {
    fn find(&self, key: &str) -> Option<Option<ScanSource>> {
        let expanded = self.macros.expand(key);
        let expanded = trim_whitespace(&expanded);
        if expanded.is_empty() {
            return None;
        }
        let (at, folded) = locate(expanded, (&self.text, &self.folded), self.case_sensitive, self.whole_words)?;
        let start = |&(_, text, folded_at): &(ScanSource, usize, usize)| if folded { folded_at } else { text };
        Some(self.fields.iter().rev().find(|field| start(field) <= at).map(|&(source, ..)| source))
    }
}

struct Matching<'a> {
    scene: &'a Scene<'a>,
    window: Window,
    sources: Vec<(ScanSource, Folded)>,
}

fn depth(depth: i64) -> usize {
    usize::try_from(depth).unwrap_or(0)
}

impl Matching<'_> {
    fn haystack(&self, entry: &LoreEntry) -> Option<Haystack<'_>> {
        let settings = self.scene.settings;
        let depth = depth(entry.scan_depth.unwrap_or(settings.lore_scan_depth));
        if depth == 0 {
            return None;
        }
        let wanted = |source: ScanSource| match source {
            ScanSource::PersonaDescription => entry.match_persona_description,
            ScanSource::CharacterDescription => entry.match_character_description,
            ScanSource::CharacterPersonality => entry.match_character_personality,
            ScanSource::Scenario => entry.match_scenario,
        };
        let (text, folded) = self.window.scan(depth);
        let (mut text, mut folded) = (Cow::Borrowed(text), Cow::Borrowed(folded));
        let mut fields = Vec::new();
        for (source, field) in self.sources.iter().filter(|(source, _)| wanted(*source)) {
            let (text, folded) = (text.to_mut(), folded.to_mut());
            text.push_str(FIELD_JOINER);
            folded.push_str(FIELD_JOINER);
            fields.push((*source, text.len(), folded.len()));
            text.push_str(&field.text);
            folded.push_str(&field.folded);
        }
        (!text.is_empty()).then_some(Haystack {
            text,
            folded,
            fields,
            macros: self.scene.macros,
            case_sensitive: entry.case_sensitive.unwrap_or(settings.lore_case_sensitive),
            whole_words: entry.match_whole_words.unwrap_or(settings.lore_match_whole_words),
        })
    }
}

fn keys(keys: &[String]) -> impl Iterator<Item = &str> {
    keys.iter().map(|key| trim_whitespace(key)).filter(|key| !key.is_empty())
}

fn trigger(entry: &LoreEntry, decorators: &[&str], matching: &Matching) -> Option<Trigger> {
    let scene = matching.scene;
    if !entry.enabled {
        return None;
    }
    if !entry.triggers.is_empty() && !entry.triggers.contains(&scene.generation) {
        return None;
    }
    if !entry.character_filter.admits(scene.character) {
        return None;
    }
    if decorators.contains(&"@@activate") {
        return Some(Trigger::Decorator);
    }
    if decorators.contains(&"@@dont_activate") {
        return None;
    }
    if entry.constant {
        return Some(Trigger::Constant);
    }
    let haystack = matching.haystack(entry)?;
    let (key, found_in) = keys(&entry.keys).find_map(|key| Some((key.to_owned(), haystack.find(key)?)))?;
    let secondaries: Vec<&str> = keys(&entry.secondary_keys).collect();
    if !entry.selective || secondaries.is_empty() {
        return Some(Trigger::Matched { key, found_in });
    }
    let mut found = secondaries.iter().map(|&secondary| (secondary, haystack.find(secondary)));
    match entry.selective_logic {
        SelectiveLogic::AndAny => {
            let (secondary, secondary_found_in) = found.find_map(|(secondary, at)| Some((secondary, at?)))?;
            Some(Trigger::MatchedWith { key, secondary: secondary.to_owned(), found_in, secondary_found_in })
        }
        SelectiveLogic::NotAll => {
            let (secondary, _) = found.find(|(_, at)| at.is_none())?;
            Some(Trigger::MatchedWithout { key, secondary: secondary.to_owned(), found_in })
        }
        SelectiveLogic::NotAny => found.all(|(_, at)| at.is_none()).then_some(Trigger::MatchedNone { key, found_in }),
        SelectiveLogic::AndAll => found.all(|(_, at)| at.is_some()).then_some(Trigger::MatchedEvery { key, found_in }),
    }
}

fn kind(position: LorePosition) -> CandidateKind {
    match position {
        LorePosition::BeforeChar => CandidateKind::LoreEarly,
        LorePosition::AfterChar => CandidateKind::LoreLate,
    }
}

fn lore_budget(settings: &LoreSettings, budget: Budget) -> i64 {
    let room = budget.context_size - budget.generation_reserve;
    let share = (settings.lore_budget_percent * room + 50).div_euclid(100).max(1);
    match settings.lore_budget_cap {
        cap if cap > 0 => share.min(cap),
        _ => share,
    }
}

fn fit_lore_budget<'a>(merged: Vec<Fired<'a>>, budget: i64) -> (Vec<Fired<'a>>, LoreReport) {
    let (mut kept, mut skipped, mut used, mut overflowed) = (Vec::new(), Vec::new(), 0, false);
    for fired in merged {
        let tokens = estimate_token_weight(measure_token_weight(&fired.content)).value.unwrap_or(0);
        let entry = fired.entry();
        if !entry.ignore_budget && (overflowed || used + tokens >= budget) {
            overflowed = true;
            skipped.push(SkippedEntry {
                book: fired.book.name.clone(),
                entry: fired.index,
                kind: kind(entry.position),
                label: entry.label(),
                reason: SkipReason::OverBudget { budget },
            });
            continue;
        }
        used += tokens;
        kept.push(fired);
    }
    (kept, LoreReport { budget: Some(LoreBudget { used, budget }), skipped })
}

pub(super) fn activate_lore<'a>(sources: &[Vec<&'a LoreBook>], scene: &Scene) -> Activated<'a> {
    let settings = scene.settings;
    let deepest = (sources.iter().flatten().flat_map(|book| &book.entries))
        .filter_map(|entry| entry.scan_depth)
        .fold(settings.lore_scan_depth, i64::max);
    let matching = Matching {
        scene,
        window: Window::new(scene.transcript, depth(deepest), settings.lore_include_names),
        sources: (scene.sources.iter())
            .filter(|(_, text)| !text.is_empty())
            .map(|(source, text)| (*source, Folded::new(text)))
            .collect(),
    };
    let render = |content: &str| apply_context_formatting(scene.template, &scene.macros.expand(content), false);
    let mut merged = Vec::new();
    for books in sources {
        let start = merged.len();
        for &book in books {
            let fired = book.entries.iter().enumerate().filter_map(|(index, entry)| {
                let (decorators, content) = parse_decorators(&entry.content);
                let trigger = trigger(entry, &decorators, &matching)?;
                Some(Fired { book, index, content: render(content), trigger })
            });
            merged.extend(fired);
        }
        merged[start..].sort_by_key(|fired: &Fired| Reverse(fired.entry().insertion_order));
    }
    let scanned = sources.iter().any(|books| !books.is_empty());
    let (merged, report) = match scene.budget.filter(|_| scanned) {
        Some(budget) => fit_lore_budget(merged, lore_budget(settings, budget)),
        None => (merged, LoreReport::default()),
    };
    let mut placed: Vec<usize> = (0..merged.len()).collect();
    placed.sort_by_key(|&at| merged[at].entry().insertion_order);
    Activated { merged, placed, report }
}

pub(super) fn collect_lore_candidates(candidates: &mut Vec<Candidate>, activated: &Activated, section: ContextSection) {
    let position = match section {
        ContextSection::LoreEarly => LorePosition::BeforeChar,
        _ => LorePosition::AfterChar,
    };
    for &at in &activated.placed {
        let fired = &activated.merged[at];
        let entry = fired.entry();
        if entry.position != position || fired.content.is_empty() {
            continue;
        }
        let priority = entry.priority.unwrap_or(0).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        candidates.push(Candidate {
            source_id: Some(fired.book.name.clone()),
            lore: Some(Lore { entry: fired.index, label: entry.label(), merge_position: at }),
            provenance: Provenance { collector: Collector::LoreBook, trigger: fired.trigger.clone() },
            ..Candidate::new(kind(position), Role::System, fired.content.clone(), priority, Collector::LoreBook)
        });
    }
}
