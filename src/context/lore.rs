use std::borrow::Cow;
use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use fancy_regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

use crate::config::{
    ContextSection, ContextTemplate, GenerationType, LoreBook, LoreEntry, LorePosition, LoreSettings, REGEX_FLAGS,
    SelectiveLogic,
};
use crate::prompt::{
    Candidate, CandidateKind, Lore, Macros, OutletFeed, Placement, Role, apply_context_formatting, fill_outlets,
    trim_whitespace,
};

use super::timed::Clock;
use super::{
    Budget, Collector, FoundIn, GroupWin, Provenance, Roll, ScanSource, TimedEffects, Transcript, Trigger,
    estimate_token_weight, measure_token_weight,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LoreBudget {
    pub used: i64,
    pub budget: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SkipReason {
    OverBudget { budget: i64 },
    DelayedUntilRecursion { level: i64 },
    FailedRoll(Roll),
    LostGroup { group: String, winner: String },
    OnCooldown { remaining: i64 },
    Delayed { messages: i64 },
    OutletUnused { name: String },
    NoOutletName,
    ExamplesNotInPrompt,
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
    fn of(book: &LoreBook, index: usize, reason: SkipReason) -> SkippedEntry {
        let entry = &book.entries[index];
        SkippedEntry { book: book.name.clone(), entry: index, kind: kind(entry.position), label: entry.label(), reason }
    }

    pub(super) fn lost(feed: &OutletFeed) -> SkippedEntry {
        SkippedEntry {
            book: feed.book.clone(),
            entry: feed.entry,
            kind: CandidateKind::LoreOutlet,
            label: feed.label.clone(),
            reason: SkipReason::OutletUnused { name: feed.name.clone() },
        }
    }

    pub fn header(&self) -> String {
        match self.label.as_str() {
            "" => self.kind.label().to_owned(),
            label => format!("{} · {label}", self.kind.label()),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoreRolls {
    pub rolls: BTreeMap<(String, usize), i64>,
    pub picks: BTreeMap<(String, i64), (String, usize)>,
    pub effects: TimedEffects,
}

impl LoreRolls {
    fn roll(&mut self, book: &str, entry: usize, macros: &Macros) -> i64 {
        *self.rolls.entry((book.to_owned(), entry)).or_insert_with(|| macros.percent())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoreReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<LoreBudget>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<SkippedEntry>,
    #[serde(default, skip_serializing_if = "TimedEffects::is_empty")]
    pub timed: TimedEffects,
    #[serde(skip)]
    pub rolls: LoreRolls,
}

impl LoreReport {
    pub fn is_empty(&self) -> bool {
        self.budget.is_none() && self.skipped.is_empty() && self.timed.is_empty()
    }
}

struct Listed<'a> {
    book: &'a LoreBook,
    index: usize,
    decorators: Vec<&'a str>,
    content: &'a str,
}

fn source_label(book: &LoreBook, index: usize) -> String {
    match book.entries[index].label() {
        label if label.is_empty() => format!("Entry {}", index + 1),
        label => label,
    }
}

impl<'a> Listed<'a> {
    fn entry(&self) -> &'a LoreEntry {
        &self.book.entries[self.index]
    }

    fn source_label(&self) -> String {
        source_label(self.book, self.index)
    }

    fn identity(&self) -> (String, usize) {
        (self.book.name.clone(), self.index)
    }

    fn skipped(&self, reason: SkipReason) -> SkippedEntry {
        SkippedEntry::of(self.book, self.index, reason)
    }
}

pub(super) struct Fired<'a> {
    book: &'a LoreBook,
    index: usize,
    position: usize,
    pub(super) content: String,
    trigger: Trigger,
    groups: Vec<GroupWin>,
    roll: Option<Roll>,
}

impl Fired<'_> {
    fn entry(&self) -> &LoreEntry {
        &self.book.entries[self.index]
    }

    pub(super) fn candidate(&self, kind: CandidateKind, role: Role, content: String, priority: i32) -> Candidate {
        let entry = self.entry();
        Candidate {
            source_id: Some(self.book.name.clone()),
            lore: Some(Lore { entry: self.index, label: entry.label(), merge_position: self.position }),
            provenance: Provenance {
                collector: Collector::LoreBook,
                trigger: self.trigger.clone(),
                groups: self.groups.clone(),
                roll: self.roll,
            },
            ..Candidate::new(kind, role, content, priority, Collector::LoreBook)
        }
    }
}

pub(super) struct Activated<'a> {
    merged: Vec<Fired<'a>>,
    placed: Vec<usize>,
    pub(super) report: LoreReport,
}

impl Activated<'_> {
    fn placed(&self, position: LorePosition) -> impl Iterator<Item = &Fired<'_>> {
        let placed = self.placed.iter().map(|&at| &self.merged[at]);
        placed.filter(move |fired| fired.entry().position == position)
    }

    fn reversed(&self, position: LorePosition) -> Vec<&Fired<'_>> {
        let mut fired: Vec<&Fired> = self.merged.iter().filter(|fired| fired.entry().position == position).collect();
        fired.sort_by_key(|fired| (Reverse(fired.entry().insertion_order), fired.position));
        fired
    }

    pub(super) fn unplaced_examples(&self) -> Vec<SkippedEntry> {
        let beside = [LorePosition::BeforeExamples, LorePosition::AfterExamples];
        let fired =
            self.placed.iter().map(|&at| &self.merged[at]).filter(|fired| beside.contains(&fired.entry().position));
        fired.map(|fired| SkippedEntry::of(fired.book, fired.index, SkipReason::ExamplesNotInPrompt)).collect()
    }

    pub(super) fn examples(&self, position: LorePosition) -> Vec<&Fired<'_>> {
        match position {
            LorePosition::BeforeExamples => self.reversed(position),
            _ => self.placed(position).collect(),
        }
    }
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
    let known = flags.chars().all(|flag| REGEX_FLAGS.contains(flag));
    if pattern.is_empty() || !known || repeated || has_unescaped_slash(pattern) {
        return None;
    }
    let pattern = pattern.replace("\\/", "/");
    let pattern = if flags.contains('y') { format!("\\G(?:{pattern})") } else { pattern };
    RegexBuilder::new(&pattern)
        .case_insensitive(flags.contains('i'))
        .multi_line(flags.contains('m'))
        .dot_matches_new_line(flags.contains('s'))
        .oniguruma_mode(true)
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

#[derive(Default)]
struct Folded {
    text: String,
    folded: String,
}

impl Folded {
    fn new(text: &str) -> Folded {
        Folded { text: text.to_owned(), folded: text.to_lowercase() }
    }
}

#[derive(Default)]
struct Window {
    lines: Folded,
    ends: Vec<(usize, usize)>,
}

impl Window {
    fn reach(&mut self, transcript: &Transcript, depth: usize, names: bool) {
        let count = transcript.len();
        while self.ends.len() < depth.min(count) {
            let message = transcript.message(count - 1 - self.ends.len());
            let line = if names {
                format!("{}: {}", message.participant, message.content.as_str())
            } else {
                message.content.as_str().to_owned()
            };
            let lines = &mut self.lines;
            if !self.ends.is_empty() {
                lines.text.push('\n');
                lines.folded.push('\n');
            }
            lines.folded.push_str(&line.to_lowercase());
            lines.text.push_str(&line);
            self.ends.push((lines.text.len(), lines.folded.len()));
        }
    }

    fn scan(&self, depth: usize) -> (&str, &str, &[(usize, usize)]) {
        let ends = &self.ends[..depth.min(self.ends.len())];
        let (text, folded) = ends.last().copied().unwrap_or((0, 0));
        (&self.lines.text[..text], &self.lines.folded[..folded], ends)
    }
}

type Regexes = RefCell<HashMap<String, Option<Regex>>>;

fn locate(
    (key, regex): (&str, Option<&Regex>),
    (text, folded): (&str, &str),
    case_sensitive: bool,
    whole_words: bool,
) -> Option<(usize, bool)> {
    if let Some(regex) = regex {
        return Some((regex.find(text).ok()??.start(), false));
    }
    let (haystack, key): (&str, Cow<str>) =
        if case_sensitive { (text, key.into()) } else { (folded, key.to_lowercase().into()) };
    let at = if whole_words && key.split_whitespace().nth(1).is_none() {
        standalone(haystack, &key)
    } else {
        haystack.find(key.as_ref())
    };
    Some((at?, !case_sensitive))
}

const FIELD_JOINER: &str = "\n\u{1}";

#[derive(Clone, Copy)]
enum Part<'a> {
    Field(ScanSource),
    Entry(&'a str),
}

#[derive(Default)]
struct Recursed {
    lines: Folded,
    labels: Vec<(String, usize, usize)>,
}

impl Recursed {
    fn push(&mut self, pass: &[&Fired]) {
        if pass.len() < 2 && pass.iter().all(|fired| fired.content.is_empty()) {
            return;
        }
        let lines = &mut self.lines;
        lines.text.push_str(FIELD_JOINER);
        lines.folded.push_str(FIELD_JOINER);
        for (at, fired) in pass.iter().enumerate() {
            if at > 0 {
                lines.text.push('\n');
                lines.folded.push('\n');
            }
            self.labels.push((source_label(fired.book, fired.index), lines.text.len(), lines.folded.len()));
            lines.text.push_str(&fired.content);
            lines.folded.push_str(&fired.content.to_lowercase());
        }
    }
}

struct Haystack<'a> {
    text: Cow<'a, str>,
    folded: Cow<'a, str>,
    parts: Vec<(Part<'a>, usize, usize)>,
    ends: &'a [(usize, usize)],
    base: usize,
    regexes: &'a Regexes,
    macros: &'a Macros,
    case_sensitive: bool,
    whole_words: bool,
}

impl Haystack<'_> {
    fn find(&self, key: &str) -> Option<(usize, bool)> {
        let expanded = self.macros.expand(key);
        let expanded = trim_whitespace(&expanded);
        if expanded.is_empty() {
            return None;
        }
        let mut regexes = self.regexes.borrow_mut();
        let regex = if expanded.starts_with('/') {
            regexes.entry(expanded.to_owned()).or_insert_with(|| parse_regex(expanded)).as_ref()
        } else {
            None
        };
        let haystack = (self.text.as_ref(), self.folded.as_ref());
        locate((expanded, regex), haystack, self.case_sensitive, self.whole_words)
    }

    fn place(&self, (at, folded): (usize, bool)) -> Option<FoundIn> {
        let start = |&(_, text, folded_at): &(Part, usize, usize)| if folded { folded_at } else { text };
        let part = self.parts.iter().rev().find(|part| start(part) <= at).map(|&(part, ..)| part);
        match part {
            Some(Part::Field(source)) => Some(FoundIn::Field(source)),
            Some(Part::Entry(label)) => Some(FoundIn::Entry { entry: label.to_owned() }),
            None => {
                let end = |&(text, folded_at): &(usize, usize)| if folded { folded_at } else { text };
                let depth = (self.ends.partition_point(|line| end(line) <= at) + 1).min(self.ends.len());
                (depth > self.base).then_some(FoundIn::Widened { depth })
            }
        }
    }
}

struct Matching<'a> {
    scene: &'a Scene<'a>,
    window: Window,
    depth: usize,
    widening: bool,
    sources: Vec<(ScanSource, Folded)>,
    recursed: Recursed,
    regexes: Regexes,
}

const DEEPEST_SCAN: usize = 1000;

fn depth(depth: i64) -> usize {
    usize::try_from(depth).unwrap_or(0)
}

impl Matching<'_> {
    fn widen(&mut self, limit: usize) -> bool {
        if self.depth >= limit {
            return false;
        }
        self.depth += 1;
        let scene = self.scene;
        self.window.reach(scene.transcript, self.depth, scene.settings.lore_include_names);
        true
    }

    fn may_match_anew(&self, entry: &LoreEntry) -> bool {
        let (text, folded, ends) = self.window.scan(self.depth);
        let [.., before, _] = ends else {
            return true;
        };
        let settings = self.scene.settings;
        let message = (&text[before.0 + 1..], &folded[before.1 + 1..]);
        let case_sensitive = entry.case_sensitive.unwrap_or(settings.lore_case_sensitive);
        let whole_words = entry.match_whole_words.unwrap_or(settings.lore_match_whole_words);
        let opaque = |key: &str| key.starts_with('/') || key.contains("{{") || key.contains('\n');
        let found = |key: &str| locate((key, None), message, case_sensitive, whole_words).is_some();
        keys(&entry.keys).chain(keys(&entry.secondary_keys)).any(|key| opaque(key) || found(key))
    }

    fn haystack(&self, entry: &LoreEntry) -> Option<Haystack<'_>> {
        let settings = self.scene.settings;
        let (depth, base) = match entry.scan_depth.map(depth) {
            Some(own) => (own, own),
            None => (self.depth, depth(settings.lore_scan_depth)),
        };
        if depth == 0 {
            return None;
        }
        let wanted = |source: ScanSource| match source {
            ScanSource::PersonaDescription => entry.match_persona_description,
            ScanSource::CharacterDescription => entry.match_character_description,
            ScanSource::CharacterPersonality => entry.match_character_personality,
            ScanSource::Scenario => entry.match_scenario,
        };
        let (text, folded, ends) = self.window.scan(depth);
        let (mut text, mut folded) = (Cow::Borrowed(text), Cow::Borrowed(folded));
        let mut parts = Vec::new();
        for (source, field) in self.sources.iter().filter(|(source, _)| wanted(*source)) {
            let (text, folded) = (text.to_mut(), folded.to_mut());
            text.push_str(FIELD_JOINER);
            folded.push_str(FIELD_JOINER);
            parts.push((Part::Field(*source), text.len(), folded.len()));
            text.push_str(&field.text);
            folded.push_str(&field.folded);
        }
        let recursed = &self.recursed;
        if !self.widening && !recursed.lines.text.is_empty() {
            let (text, folded) = (text.to_mut(), folded.to_mut());
            let (text_at, folded_at) = (text.len(), folded.len());
            let labels = recursed.labels.iter();
            parts.extend(labels.map(|(label, text, folded)| (Part::Entry(label), text_at + text, folded_at + folded)));
            text.push_str(&recursed.lines.text);
            folded.push_str(&recursed.lines.folded);
        }
        (!text.is_empty()).then_some(Haystack {
            text,
            folded,
            parts,
            ends,
            base,
            regexes: &self.regexes,
            macros: self.scene.macros,
            case_sensitive: entry.case_sensitive.unwrap_or(settings.lore_case_sensitive),
            whole_words: entry.match_whole_words.unwrap_or(settings.lore_match_whole_words),
        })
    }
}

fn keys(keys: &[String]) -> impl Iterator<Item = &str> {
    keys.iter().map(|key| trim_whitespace(key)).filter(|key| !key.is_empty())
}

fn trigger(entry: &LoreEntry, decorators: &[&str], sticky: Option<i64>, matching: &Matching) -> Option<Trigger> {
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
    if let Some(remaining) = sticky {
        return Some(Trigger::Sticky { remaining });
    }
    let haystack = matching.haystack(entry)?;
    let (key, at) = keys(&entry.keys).find_map(|key| Some((key.to_owned(), haystack.find(key)?)))?;
    let found_in = haystack.place(at);
    let secondaries: Vec<&str> = keys(&entry.secondary_keys).collect();
    if !entry.selective || secondaries.is_empty() {
        return Some(Trigger::Matched { key, found_in });
    }
    let mut found = secondaries.iter().map(|&secondary| (secondary, haystack.find(secondary)));
    match entry.selective_logic {
        SelectiveLogic::AndAny => {
            let (secondary, at) = found.find_map(|(secondary, at)| Some((secondary, at?)))?;
            let secondary_found_in = haystack.place(at);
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

fn group_labels(entry: &LoreEntry) -> Vec<&str> {
    let mut labels = Vec::new();
    for label in entry.group.split(',').map(trim_whitespace).filter(|label| !label.is_empty()) {
        if !labels.contains(&label) {
            labels.push(label);
        }
    }
    labels
}

fn score(entry: &LoreEntry, matching: &Matching) -> usize {
    let Some(haystack) = matching.haystack(entry) else {
        return 0;
    };
    let found = |list: &[String]| {
        let all: Vec<&str> = keys(list).collect();
        (all.iter().filter(|key| haystack.find(key).is_some()).count(), all.len())
    };
    let ((primary, primaries), (secondary, secondaries)) = (found(&entry.keys), found(&entry.secondary_keys));
    let counted = match entry.selective_logic {
        SelectiveLogic::AndAny => secondary,
        SelectiveLogic::AndAll if secondary == secondaries => secondary,
        _ => 0,
    };
    if primaries == 0 { 0 } else { primary + counted }
}

fn weighted(weights: &[u64], mut draw: u64) -> usize {
    weights.iter().position(|&weight| draw.checked_sub(weight).map(|rest| draw = rest).is_none()).unwrap_or(0)
}

struct Matched {
    position: usize,
    trigger: Trigger,
    sticky: bool,
    groups: Vec<GroupWin>,
    lost: Option<SkipReason>,
}

struct Contest<'c, 'a> {
    listed: &'c [Listed<'a>],
    matching: &'c Matching<'c>,
    rolls: &'c mut LoreRolls,
    pass: i64,
}

impl<'a> Contest<'_, 'a> {
    fn compete(&mut self, group: &str, mut pool: Vec<(usize, &Listed<'a>)>) -> (usize, GroupWin) {
        let settings = self.matching.scene.settings;
        let scored = |listed: &Listed| listed.entry().use_group_scoring.unwrap_or(settings.lore_group_scoring);
        if pool.iter().any(|(_, listed)| scored(listed)) {
            let scores: Vec<usize> = pool.iter().map(|(_, listed)| score(listed.entry(), self.matching)).collect();
            let best = scores.iter().copied().max().unwrap_or(0);
            let mut scores = scores.into_iter();
            pool.retain(|(_, listed)| scores.next() == Some(best) || !scored(listed));
            if let [(only, _)] = pool[..] {
                return (only, GroupWin::MostKeys(group.to_owned()));
            }
        }
        let prioritized = pool.iter().filter(|(_, listed)| listed.entry().group_override);
        if let Some(&(at, _)) = prioritized.min_by_key(|(_, listed)| Reverse(listed.entry().insertion_order)) {
            return (at, GroupWin::Prioritized(group.to_owned()));
        }
        let key = (group.to_owned(), self.pass);
        let chosen = self.rolls.picks.get(&key);
        let chosen = chosen.and_then(|chosen| pool.iter().find(|(_, listed)| listed.identity() == *chosen));
        let &(winner, listed) = chosen.unwrap_or_else(|| {
            let weights = pool.iter().map(|(_, listed)| listed.entry().group_weight as u64);
            let weights: Vec<u64> = weights.collect();
            &pool[weighted(&weights, self.matching.scene.macros.draw(weights.iter().sum()))]
        });
        self.rolls.picks.insert(key, listed.identity());
        (winner, GroupWin::WeightedPick(group.to_owned()))
    }

    fn resolve(&mut self, matched: &mut [Matched], taken: &BTreeMap<&str, String>) {
        let mut groups: Vec<(&'a str, Vec<usize>)> = Vec::new();
        for (at, candidate) in matched.iter().enumerate() {
            for label in group_labels(self.listed[candidate.position].entry()) {
                match groups.iter_mut().find(|(group, _)| *group == label) {
                    Some((_, members)) => members.push(at),
                    None => groups.push((label, vec![at])),
                }
            }
        }
        let mut kept: Vec<Option<&str>> = vec![None; matched.len()];
        let mut winners: Vec<Option<usize>> = vec![None; groups.len()];
        self.settle(&groups, matched, (&mut kept, &mut winners), true);
        for (group, members) in &groups {
            let Some(winner) = taken.get(group) else {
                continue;
            };
            for &at in members {
                matched[at].lost.get_or_insert_with(|| lost_group(group, winner));
            }
        }
        self.settle(&groups, matched, (&mut kept, &mut winners), false);
    }

    fn settle(
        &mut self,
        groups: &[(&'a str, Vec<usize>)],
        matched: &mut [Matched],
        (kept, winners): (&mut [Option<&'a str>], &mut [Option<usize>]),
        sticky: bool,
    ) {
        for (index, (group, members)) in groups.iter().enumerate() {
            if winners[index].is_some() {
                continue;
            }
            let competing = |at: &usize| matched[*at].sticky == sticky && matched[*at].lost.is_none();
            let alive: Vec<usize> = members.iter().copied().filter(competing).collect();
            let held: Vec<usize> = alive.iter().copied().filter(|&at| kept[at].is_some()).collect();
            let sweeps = sticky && members.iter().any(|&at| !matched[at].sticky);
            let (winner, won) = match (&held[..], &alive[..]) {
                (_, []) => continue,
                (_, [only]) => (*only, sweeps.then(|| GroupWin::Sticky((*group).to_owned()))),
                ([only], _) => {
                    (*only, kept[*only].map(|by| GroupWin::Kept { group: (*group).to_owned(), by: by.to_owned() }))
                }
                ([], members) | (members, _) => {
                    let listed = self.listed;
                    let pool = members.iter().map(|&at| (at, &listed[matched[at].position])).collect();
                    let (winner, won) = self.compete(group, pool);
                    (winner, Some(won))
                }
            };
            kept[winner].get_or_insert(group);
            matched[winner].groups.extend(won);
            let label = self.listed[matched[winner].position].source_label();
            for &at in members {
                if at != winner && matched[at].lost.is_none() {
                    matched[at].lost = Some(lost_group(group, &label));
                }
            }
            winners[index] = Some(winner);
        }
    }
}

fn lost_group(group: &str, winner: &str) -> SkipReason {
    SkipReason::LostGroup { group: group.to_owned(), winner: winner.to_owned() }
}

pub(super) fn kind(position: LorePosition) -> CandidateKind {
    match position {
        LorePosition::BeforeChar => CandidateKind::LoreEarly,
        LorePosition::AfterChar => CandidateKind::LoreLate,
        LorePosition::BeforeExamples => CandidateKind::LoreBeforeExamples,
        LorePosition::AfterExamples => CandidateKind::LoreAfterExamples,
        LorePosition::AtDepth => CandidateKind::LoreAtDepth,
        LorePosition::Outlet => CandidateKind::LoreOutlet,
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

fn list_entries<'a>(sources: &[Vec<&'a LoreBook>]) -> Vec<Listed<'a>> {
    let mut listed = Vec::new();
    for books in sources {
        let start = listed.len();
        for &book in books {
            listed.extend(book.entries.iter().enumerate().map(|(index, entry)| {
                let (decorators, content) = parse_decorators(&entry.content);
                Listed { book, index, decorators, content }
            }));
        }
        listed[start..].sort_by_key(|listed: &Listed| Reverse(listed.entry().insertion_order));
    }
    listed
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Standing {
    Waiting,
    Held,
    Blocked,
    Failed,
    Fired,
}

struct Spent {
    budget: Option<i64>,
    used: i64,
    overflowed: bool,
}

impl Spent {
    fn closed(&self, entry: &LoreEntry) -> bool {
        self.overflowed && !entry.ignore_budget
    }

    fn spend(&mut self, entry: &LoreEntry, content: &str) -> Result<(), SkipReason> {
        let Some(budget) = self.budget else {
            return Ok(());
        };
        let tokens = estimate_token_weight(measure_token_weight(content)).value.unwrap_or(0);
        if !entry.ignore_budget && (self.overflowed || self.used + tokens >= budget) {
            self.overflowed = true;
            return Err(SkipReason::OverBudget { budget });
        }
        self.used += tokens;
        Ok(())
    }
}

pub(super) fn activate_lore<'a>(sources: &[Vec<&'a LoreBook>], scene: &Scene, mut rolls: LoreRolls) -> Activated<'a> {
    let settings = scene.settings;
    let deepest = (sources.iter().flatten().flat_map(|book| &book.entries))
        .filter_map(|entry| entry.scan_depth)
        .fold(settings.lore_scan_depth, i64::max);
    let mut matching = Matching {
        scene,
        window: Window::default(),
        depth: depth(settings.lore_scan_depth),
        widening: false,
        sources: (scene.sources.iter())
            .filter(|(_, text)| !text.is_empty())
            .map(|(source, text)| (*source, Folded::new(text)))
            .collect(),
        recursed: Recursed::default(),
        regexes: Regexes::default(),
    };
    matching.window.reach(scene.transcript, depth(deepest), settings.lore_include_names);
    let render = |content: &str| apply_context_formatting(scene.template, &scene.macros.expand(content), false);
    let listed = list_entries(sources);
    let count = i64::try_from(scene.transcript.len()).unwrap_or(i64::MAX);
    let entries: HashMap<(&str, i64), &LoreEntry> =
        listed.iter().map(|listed| ((listed.book.name.as_str(), listed.entry().uid), listed.entry())).collect();
    let mut clock = Clock::new(&rolls.effects, count, |book, uid| entries.get(&(book, uid)).copied());
    let sticky: Vec<Option<i64>> =
        listed.iter().map(|listed| clock.sticky(&listed.book.name, listed.entry())).collect();
    let holds: Vec<Option<SkipReason>> =
        listed.iter().map(|listed| clock.hold(&listed.book.name, listed.entry())).collect();
    let levels = listed.iter().map(|listed| listed.entry().delay_until_recursion).filter(|&level| level > 0);
    let mut levels = levels.collect::<BTreeSet<i64>>().into_iter();
    let mut level = levels.next().unwrap_or(0);
    let scanned = sources.iter().any(|books| !books.is_empty());
    let budget = scene.budget.filter(|_| scanned).map(|budget| lore_budget(settings, budget));
    let mut spent = Spent { budget, used: 0, overflowed: false };
    let mut standing = vec![Standing::Waiting; listed.len()];
    let (mut merged, mut skipped) = (Vec::new(), Vec::new());
    let mut taken: BTreeMap<&str, String> = BTreeMap::new();
    let wanted = depth(settings.lore_min_activations).min(listed.len());
    let limit = match depth(settings.lore_min_activations_depth) {
        0 => DEEPEST_SCAN,
        cap => cap,
    }
    .min(scene.transcript.len());
    let (mut passes, mut recursion, mut rescan) = (0, false, false);
    loop {
        if settings.lore_max_recursion_steps > 0 && passes >= settings.lore_max_recursion_steps {
            break;
        }
        passes += 1;
        let start = merged.len();
        let mut matched = Vec::new();
        for (position, listed) in listed.iter().enumerate() {
            let entry = listed.entry();
            let delay = entry.delay_until_recursion;
            let delayed = sticky[position].is_none() && delay > 0 && (!recursion || delay > level);
            let open = match standing[position] {
                Standing::Waiting => true,
                Standing::Held => !delayed,
                Standing::Blocked | Standing::Failed | Standing::Fired => false,
            };
            if !open || (!delayed && recursion && entry.exclude_recursion) {
                continue;
            }
            let filtered = (matching.widening || rescan) && !delayed && standing[position] != Standing::Held;
            if filtered && !matching.may_match_anew(entry) {
                continue;
            }
            if !delayed {
                standing[position] = Standing::Waiting;
            }
            let Some(trigger) = trigger(entry, &listed.decorators, sticky[position], &matching) else {
                continue;
            };
            if holds[position].is_some() {
                standing[position] = Standing::Blocked;
                continue;
            }
            if delayed {
                standing[position] = Standing::Held;
                continue;
            }
            matched.push(Matched {
                position,
                trigger,
                sticky: sticky[position].is_some(),
                groups: Vec::new(),
                lost: None,
            });
        }
        let mut contest = Contest { listed: &listed, matching: &matching, rolls: &mut rolls, pass: passes };
        contest.resolve(&mut matched, &taken);
        matched.sort_by_key(|matched| !matched.sticky);
        for Matched { position, trigger, sticky, groups, lost } in matched {
            let listed = &listed[position];
            if let Some(reason) = lost {
                standing[position] = Standing::Failed;
                skipped.push(listed.skipped(reason));
                continue;
            }
            let entry = listed.entry();
            let roll = (entry.probability < 100 && !sticky && !spent.closed(entry)).then(|| Roll {
                roll: rolls.roll(&listed.book.name, listed.index, scene.macros),
                probability: entry.probability,
            });
            if let Some(roll) = roll.filter(|roll| roll.roll > roll.probability) {
                standing[position] = Standing::Failed;
                skipped.push(listed.skipped(SkipReason::FailedRoll(roll)));
                continue;
            }
            let content = render(listed.content);
            if let Err(reason) = spent.spend(entry, &content) {
                skipped.push(listed.skipped(reason));
                continue;
            }
            standing[position] = Standing::Fired;
            for label in group_labels(entry) {
                taken.entry(label).or_insert_with(|| listed.source_label());
            }
            merged.push(Fired { book: listed.book, index: listed.index, position, content, trigger, groups, roll });
        }
        if spent.overflowed {
            break;
        }
        let recursable: Vec<&Fired> = merged[start..].iter().filter(|fired| !fired.entry().prevent_recursion).collect();
        let widened = matching.widening && !matching.recursed.lines.text.is_empty();
        recursion = settings.lore_recursive && (!recursable.is_empty() || widened);
        rescan = recursion && recursable.is_empty();
        matching.widening = !recursion && merged.len() < wanted && matching.widen(limit);
        if !recursion && !matching.widening {
            match levels.next().filter(|_| settings.lore_recursive) {
                Some(next) => (level, recursion) = (next, true),
                None => break,
            }
        }
        matching.recursed.push(&recursable);
    }
    for ((listed, standing), hold) in listed.iter().zip(&standing).zip(holds) {
        let reason = match (standing, hold) {
            (Standing::Held, _) => SkipReason::DelayedUntilRecursion { level: listed.entry().delay_until_recursion },
            (Standing::Blocked, Some(hold)) => hold,
            _ => continue,
        };
        skipped.push(listed.skipped(reason));
    }
    for fired in &merged {
        clock.start(&fired.book.name, fired.entry());
    }
    let budget = budget.map(|budget| LoreBudget { used: spent.used, budget });
    let report = LoreReport { budget, skipped, timed: clock.effects, rolls };
    let mut placed: Vec<usize> = (0..merged.len()).collect();
    placed.sort_by_key(|&at| (merged[at].entry().insertion_order, merged[at].position));
    Activated { merged, placed, report }
}

fn priority(entry: &LoreEntry) -> i32 {
    entry.priority.unwrap_or(0).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

pub(super) fn collect_lore_candidates(candidates: &mut Vec<Candidate>, activated: &Activated, section: ContextSection) {
    let position = match section {
        ContextSection::LoreEarly => LorePosition::BeforeChar,
        _ => LorePosition::AfterChar,
    };
    for fired in activated.placed(position).filter(|fired| !fired.content.is_empty()) {
        let content = fired.content.clone();
        candidates.push(fired.candidate(kind(position), Role::System, content, priority(fired.entry())));
    }
}

pub(super) fn collect_depth_lore_candidates(candidates: &mut Vec<Candidate>, activated: &Activated) {
    for fired in activated.placed(LorePosition::AtDepth).filter(|fired| !fired.content.is_empty()) {
        let entry = fired.entry();
        let content = fired.content.clone();
        let placement = Placement::Depth(usize::try_from(entry.depth).unwrap_or(0));
        candidates.push(Candidate {
            placement,
            ..fired.candidate(CandidateKind::LoreAtDepth, entry.role, content, priority(entry))
        });
    }
}

#[derive(Default)]
pub(super) struct Outlets {
    fed: BTreeMap<String, (String, Vec<OutletFeed>)>,
    entries: Vec<SkippedEntry>,
    used: BTreeSet<String>,
}

impl Outlets {
    pub(super) fn new(activated: &Activated) -> Outlets {
        let mut outlets = Outlets::default();
        for fired in activated.reversed(LorePosition::Outlet) {
            let entry = fired.entry();
            let name = entry.outlet_name.trim().to_owned();
            let reason = if name.is_empty() {
                SkipReason::NoOutletName
            } else {
                SkipReason::OutletUnused { name: name.clone() }
            };
            outlets.entries.push(SkippedEntry::of(fired.book, fired.index, reason));
            if name.is_empty() || fired.content.is_empty() {
                continue;
            }
            let (book, index, label) = (fired.book.name.clone(), fired.index, entry.label());
            let (content, feeds) = outlets.fed.entry(name.clone()).or_default();
            if !content.is_empty() {
                content.push('\n');
            }
            content.push_str(&fired.content);
            feeds.push(OutletFeed { name, book, entry: index, label });
        }
        outlets
    }

    pub(super) fn fill(&mut self, text: &str) -> (String, Vec<OutletFeed>) {
        let mut feeds: Vec<OutletFeed> = Vec::new();
        let filled = fill_outlets(text, |name| {
            self.used.insert(name.to_owned());
            let Some((content, fed)) = self.fed.get(name) else {
                return String::new();
            };
            for feed in fed {
                if !feeds.contains(feed) {
                    feeds.push(feed.clone());
                }
            }
            content.clone()
        });
        (filled, feeds)
    }

    pub(super) fn unused(self) -> Vec<SkippedEntry> {
        let used =
            |reason: &SkipReason| matches!(reason, SkipReason::OutletUnused { name } if self.used.contains(name));
        self.entries.into_iter().filter(|entry| !used(&entry.reason)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_regex, weighted};

    #[test]
    fn a_regex_key_anchors_with_y_reads_escaped_angle_brackets_literally_and_refuses_repeated_flags() {
        let matches = |key: &str, text: &str| parse_regex(key).is_some_and(|regex| regex.is_match(text).unwrap());
        assert_eq!([matches("/b/y", "ab"), matches("/b/y", "ba")], [false, true]);
        assert_eq!([matches(r"/\<b\>/", "<b>"), matches(r"/\<b\>/", "b")], [true, false]);
        assert!(parse_regex("/a/gg").is_none());
    }

    #[test]
    fn a_weighted_pick_gives_each_member_its_weight_s_share_of_the_draws() {
        let picks: Vec<usize> = (0..160).map(|draw| weighted(&[100, 50, 10], draw)).collect();
        let shares = [0, 1, 2].map(|member| picks.iter().filter(|&&picked| picked == member).count());
        assert_eq!(shares, [100, 50, 10]);
    }
}
