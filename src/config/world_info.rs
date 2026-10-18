use std::collections::HashSet;
use std::iter;

use serde_json::{Map, Value, json};

use super::card::field;
use super::item::free_name;
use super::{Config, ImportedItem, Kind, LoreEntry, Number, Result};
use crate::text::trim_whitespace;

const FILE_KEYS: [&str; 2] = ["entries", "originalData"];

const ENTRY_KEYS: [&str; 46] = [
    "key",
    "keysecondary",
    "comment",
    "content",
    "constant",
    "vectorized",
    "selective",
    "selectiveLogic",
    "addMemo",
    "order",
    "position",
    "disable",
    "ignoreBudget",
    "excludeRecursion",
    "preventRecursion",
    "matchPersonaDescription",
    "matchCharacterDescription",
    "matchCharacterPersonality",
    "matchCharacterDepthPrompt",
    "matchScenario",
    "matchCreatorNotes",
    "delayUntilRecursion",
    "probability",
    "useProbability",
    "depth",
    "outletName",
    "group",
    "groupOverride",
    "groupWeight",
    "scanDepth",
    "caseSensitive",
    "matchWholeWords",
    "useGroupScoring",
    "automationId",
    "role",
    "sticky",
    "cooldown",
    "delay",
    "characterFilterNames",
    "characterFilterTags",
    "characterFilterExclude",
    "triggers",
    "uid",
    "displayIndex",
    "characterFilter",
    "extensions",
];

const FILTER: &str = "characterFilter";

const FILTER_KEYS: [&str; 3] = ["isExclude", "names", "tags"];

const CARD_FIELDS: [(&str, &str); 8] = [
    ("key", "keys"),
    ("keysecondary", "secondary_keys"),
    ("comment", "comment"),
    ("content", "content"),
    ("constant", "constant"),
    ("selective", "selective"),
    ("order", "insertion_order"),
    ("uid", "id"),
];

const CARD_EXTENSIONS: [(&str, &str); 28] = [
    ("selectiveLogic", "selectiveLogic"),
    ("depth", "depth"),
    ("role", "role"),
    ("probability", "probability"),
    ("useProbability", "useProbability"),
    ("group", "group"),
    ("groupOverride", "group_override"),
    ("groupWeight", "group_weight"),
    ("scanDepth", "scan_depth"),
    ("matchWholeWords", "match_whole_words"),
    ("useGroupScoring", "use_group_scoring"),
    ("automationId", "automation_id"),
    ("sticky", "sticky"),
    ("cooldown", "cooldown"),
    ("delay", "delay"),
    ("excludeRecursion", "exclude_recursion"),
    ("preventRecursion", "prevent_recursion"),
    ("delayUntilRecursion", "delay_until_recursion"),
    ("outletName", "outlet_name"),
    ("triggers", "triggers"),
    ("ignoreBudget", "ignore_budget"),
    ("vectorized", "vectorized"),
    ("matchPersonaDescription", "match_persona_description"),
    ("matchCharacterDescription", "match_character_description"),
    ("matchCharacterPersonality", "match_character_personality"),
    ("matchCharacterDepthPrompt", "match_character_depth_prompt"),
    ("matchScenario", "match_scenario"),
    ("matchCreatorNotes", "match_creator_notes"),
];

const GENERATION_TYPES: [&str; 4] = ["send", "swipe", "continue", "sysgen"];

const IMPERSONATE: &str = "impersonate";

const UNNAMED: &str = "Lore book";

pub(super) struct Source {
    fields: Map<String, Value>,
    priority: Option<i64>,
}

#[derive(Default)]
pub(super) struct Dropped {
    vectorized: usize,
    tag_filters: usize,
    character_note: usize,
    creator_notes: usize,
    impersonate: usize,
    impersonate_only: usize,
    tags_only: usize,
}

fn entries(count: usize) -> String {
    if count == 1 { "1 entry".to_owned() } else { format!("{count} entries") }
}

fn series(parts: &[String]) -> String {
    match parts {
        [rest @ .., last] if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => parts.concat(),
    }
}

fn counted(counts: &[(usize, &str)], phrase: impl Fn(String, &str) -> String) -> Vec<String> {
    counts.iter().filter(|(count, _)| *count > 0).map(|&(count, what)| phrase(entries(count), what)).collect()
}

impl Dropped {
    pub(super) fn sentences(&self) -> Vec<String> {
        let dropped = counted(
            &[
                (self.vectorized, "vectorized matching"),
                (self.tag_filters, "tag filters"),
                (self.character_note, "Character's Note matching"),
                (self.creator_notes, "creator's notes matching"),
                (self.impersonate, "impersonate triggers"),
            ],
            |entries, what| format!("{what} on {entries}"),
        );
        let disabled = counted(
            &[(self.impersonate_only, "on impersonate"), (self.tags_only, "for tagged characters")],
            |entries, only| format!("{entries} that fired only {only}"),
        );
        [("Dropped", dropped), ("Disabled", disabled)]
            .into_iter()
            .filter(|(_, parts)| !parts.is_empty())
            .map(|(verb, parts)| format!("{verb} {}.", series(&parts)))
            .collect()
    }
}

pub(super) fn notice(kind: Kind, name: &str, sentences: Vec<String>) -> String {
    iter::once(format!("Imported {kind} {name}.")).chain(sentences).collect::<Vec<_>>().join(" ")
}

pub(super) fn number(value: Option<&Value>) -> Option<i64> {
    let real = match value? {
        Value::Number(number) => return number.as_i64().or_else(|| number.as_f64().map(|real| real.round() as i64)),
        Value::String(text) => trim_whitespace(text).parse::<f64>().ok()?,
        _ => return None,
    };
    real.is_finite().then(|| real.round() as i64)
}

fn entry_id(value: Option<&Value>, limit: f64) -> Option<i64> {
    let real = match value? {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => trim_whitespace(text).parse::<f64>().ok()?,
        _ => return None,
    };
    (real.fract() == 0.0 && (0.0..=limit).contains(&real)).then_some(real as i64)
}

fn flag(entry: &Map<String, Value>, key: &str, default: bool) -> bool {
    entry.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn texts(entry: &Map<String, Value>, key: &str) -> Vec<Value> {
    let keys = entry.get(key).and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    keys.iter().filter(|key| key.is_string()).cloned().collect()
}

fn generation_type(trigger: &str) -> Option<&'static str> {
    match trigger {
        "normal" => Some("send"),
        "swipe" | "regenerate" => Some("swipe"),
        "continue" => Some("continue"),
        "quiet" => Some("sysgen"),
        _ => None,
    }
}

fn lore_entry(entry: &Map<String, Value>, priority: Option<i64>, dropped: &mut Dropped) -> Value {
    let insertion_order = number(entry.get("order")).unwrap_or(100);
    let placed = number(entry.get("position"));
    let author_note = matches!(placed, Some(2 | 3));
    let position = match placed {
        Some(1) => "after_char",
        Some(2..=4) => "at_depth",
        Some(5) => "before_examples",
        Some(6) => "after_examples",
        Some(7) => "outlet",
        _ => "before_char",
    };
    let depth = number(entry.get("depth")).filter(|_| !author_note).map_or(4, |depth| depth.clamp(0, 9999));
    let role = match number(entry.get("role")).filter(|_| !author_note) {
        Some(1) => "user",
        Some(2) => "assistant",
        _ => "system",
    };
    let selective_logic = match number(entry.get("selectiveLogic")) {
        Some(1) => "not_all",
        Some(2) => "not_any",
        Some(3) => "and_all",
        _ => "and_any",
    };
    let probability = match flag(entry, "useProbability", true) {
        true => number(entry.get("probability")).map_or(100, |percent| percent.clamp(0, 100)),
        false => 100,
    };
    let delay_until_recursion = match entry.get("delayUntilRecursion") {
        Some(Value::Bool(true)) => 1,
        level => number(level).filter(|&level| level > 0).unwrap_or(0),
    };
    let messages = |key: &str| number(entry.get(key)).map_or(0, |count| count.max(0));
    let empty = Map::new();
    let filter = entry.get(FILTER).and_then(Value::as_object).unwrap_or(&empty);
    let names = texts(filter, "names");
    let exclude = flag(filter, "isExclude", false);
    let tagged = filter.get("tags").and_then(Value::as_array).is_some_and(|tags| !tags.is_empty());
    let listed = entry.get("triggers").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let kinds: Vec<&str> = listed.iter().filter_map(Value::as_str).filter_map(generation_type).collect();
    let triggers: Vec<&str> = GENERATION_TYPES.into_iter().filter(|kind| kinds.contains(kind)).collect();
    let impersonates = listed.iter().any(|trigger| trigger.as_str() == Some(IMPERSONATE));
    dropped.vectorized += usize::from(flag(entry, "vectorized", false));
    dropped.tag_filters += usize::from(tagged);
    dropped.character_note += usize::from(flag(entry, "matchCharacterDepthPrompt", false));
    dropped.creator_notes += usize::from(flag(entry, "matchCreatorNotes", false));
    dropped.impersonate += usize::from(impersonates);
    let mut enabled = !flag(entry, "disable", false);
    if enabled && impersonates && triggers.is_empty() {
        enabled = false;
        dropped.impersonate_only += 1;
    } else if enabled && tagged && !exclude && names.is_empty() {
        enabled = false;
        dropped.tags_only += 1;
    }
    json!({
        "comment": field(entry, "comment"),
        "keys": texts(entry, "key"),
        "secondary_keys": texts(entry, "keysecondary"),
        "selective": flag(entry, "selective", false),
        "selective_logic": selective_logic,
        "constant": flag(entry, "constant", false),
        "enabled": enabled,
        "insertion_order": insertion_order,
        "priority": priority.unwrap_or(insertion_order),
        "probability": probability,
        "exclude_recursion": flag(entry, "excludeRecursion", false),
        "prevent_recursion": flag(entry, "preventRecursion", false),
        "delay_until_recursion": delay_until_recursion,
        "group": field(entry, "group"),
        "group_override": flag(entry, "groupOverride", false),
        "group_weight": number(entry.get("groupWeight")).map_or(100, |weight| weight.clamp(1, 10_000)),
        "use_group_scoring": entry.get("useGroupScoring").and_then(Value::as_bool),
        "sticky": messages("sticky"),
        "cooldown": messages("cooldown"),
        "delay": messages("delay"),
        "ignore_budget": flag(entry, "ignoreBudget", false),
        "position": position,
        "depth": depth,
        "role": role,
        "outlet_name": field(entry, "outletName"),
        "scan_depth": number(entry.get("scanDepth")).map(|depth| depth.clamp(0, 1000)),
        "case_sensitive": entry.get("caseSensitive").and_then(Value::as_bool),
        "match_whole_words": entry.get("matchWholeWords").and_then(Value::as_bool),
        "match_character_description": flag(entry, "matchCharacterDescription", false),
        "match_character_personality": flag(entry, "matchCharacterPersonality", false),
        "match_scenario": flag(entry, "matchScenario", false),
        "match_persona_description": flag(entry, "matchPersonaDescription", false),
        "character_filter": {"names": names, "exclude": exclude},
        "triggers": triggers,
        "automation_id": field(entry, "automationId"),
        "content": field(entry, "content"),
    })
}

fn book_order(source: &Source) -> (bool, Option<i64>, bool, Option<i64>) {
    let uid = number(source.fields.get("uid"));
    let shown = number(source.fields.get("displayIndex")).or(uid);
    (shown.is_none(), shown, uid.is_none(), uid)
}

pub(super) fn book_entries(mut sources: Vec<Source>, dropped: &mut Dropped) -> Vec<Value> {
    sources.sort_by_key(book_order);
    let uid = LoreEntry::FIELDS.iter().find(|field| field.key == "uid");
    let room = uid.and_then(|field| field.max).map_or(0.0, Number::as_f64) - sources.len() as f64;
    let mut kept = HashSet::new();
    (sources.iter())
        .map(|source| {
            let mut read = lore_entry(&source.fields, source.priority, dropped);
            if let Some(id) = entry_id(source.fields.get("uid"), room).filter(|&id| kept.insert(id)) {
                read["uid"] = Value::from(id);
            }
            read
        })
        .collect()
}

fn card_position(entry: &Map<String, Value>, extensions: &Map<String, Value>) -> i64 {
    match number(extensions.get("position")).filter(|position| (0..=7).contains(position)) {
        Some(position) => position,
        None => i64::from(entry.get("position").and_then(Value::as_str) != Some("before_char")),
    }
}

pub(super) fn card_source(entry: &Map<String, Value>, index: usize) -> Source {
    let empty = Map::new();
    let extensions = entry.get("extensions").and_then(Value::as_object).unwrap_or(&empty);
    let mut fields = Map::new();
    for (key, card) in CARD_FIELDS {
        if let Some(value) = entry.get(card) {
            fields.insert(key.to_owned(), value.clone());
        }
    }
    for (key, extension) in CARD_EXTENSIONS {
        if let Some(value) = extensions.get(extension) {
            fields.insert(key.to_owned(), value.clone());
        }
    }
    if let Some(enabled) = entry.get("enabled").and_then(Value::as_bool) {
        fields.insert("disable".to_owned(), Value::Bool(!enabled));
    }
    fields.insert("position".to_owned(), Value::from(card_position(entry, extensions)));
    let shown = number(extensions.get("display_index")).unwrap_or(index as i64);
    fields.insert("displayIndex".to_owned(), Value::from(shown));
    let case_sensitive = match extensions.get("case_sensitive") {
        Some(value @ (Value::Bool(_) | Value::Null)) => value.clone(),
        _ => entry.get("case_sensitive").cloned().unwrap_or_default(),
    };
    fields.insert("caseSensitive".to_owned(), case_sensitive);
    Source { fields, priority: number(entry.get("priority")) }
}

fn unknown_keys(file: &Map<String, Value>) -> Vec<String> {
    let mut unknown: Vec<String> = Vec::new();
    let mut note = |key: String| {
        if !unknown.contains(&key) {
            unknown.push(key);
        }
    };
    for (key, value) in file {
        if !FILE_KEYS.contains(&key.as_str()) {
            note(key.clone());
        }
        if key != "entries" {
            continue;
        }
        for entry in value.as_object().into_iter().flat_map(Map::values).filter_map(Value::as_object) {
            for (key, value) in entry {
                if !ENTRY_KEYS.contains(&key.as_str()) {
                    note(key.clone());
                }
                let filter = value.as_object().filter(|_| key == FILTER).into_iter().flat_map(Map::keys);
                for part in filter.filter(|part| !FILTER_KEYS.contains(&part.as_str())) {
                    note(format!("{FILTER}.{part}"));
                }
            }
        }
    }
    unknown
}

fn ignored(keys: &[String]) -> Option<String> {
    let quoted: Vec<String> = keys.iter().map(|key| format!("\"{key}\"")).collect();
    let noun = if quoted.len() == 1 { "key" } else { "keys" };
    (!quoted.is_empty()).then(|| format!("Ignored unknown {noun} {}.", series(&quoted)))
}

pub(super) fn is_world_info(file: &Map<String, Value>) -> bool {
    file.get("entries").is_some_and(Value::is_object)
}

impl Config {
    pub(super) fn import_world_info(&mut self, stem: &str, file: &Map<String, Value>) -> Result<ImportedItem> {
        let listed = file.get("entries").and_then(Value::as_object).into_iter().flat_map(Map::values);
        let sources = (listed.filter_map(Value::as_object))
            .map(|entry| Source { fields: entry.clone(), priority: None })
            .collect();
        let mut dropped = Dropped::default();
        let entries = book_entries(sources, &mut dropped);
        let named = match trim_whitespace(stem) {
            "" => UNNAMED,
            stem => stem,
        };
        let free = free_name(&self.lore_books, named);
        let values = Map::from_iter([("entries".to_owned(), Value::Array(entries))]);
        let name = self.create_item(Kind::LoreBook, None, &free, &values)?;
        let mut sentences = dropped.sentences();
        sentences.extend(ignored(&unknown_keys(file)));
        Ok(ImportedItem { kind: Kind::LoreBook, notice: Some(notice(Kind::LoreBook, &name, sentences)), name })
    }
}
