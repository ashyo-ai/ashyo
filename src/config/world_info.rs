use std::collections::HashSet;

use serde_json::{Map, Value, json};

use super::item::free_name;
use super::{Config, ImportedItem, Kind, LoreEntry, Number, Result};
use crate::text::trim_whitespace;

const FILTER: &str = "characterFilter";

const GENERATION_TYPES: [&str; 2] = ["send", "swipe"];

const UNNAMED: &str = "Lore book";

fn field(entry: &Map<String, Value>, key: &str) -> String {
    match entry.get(key) {
        Some(Value::String(text)) => text.replace("\r\n", "\n").replace('\r', "\n"),
        _ => String::new(),
    }
}

fn real(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => trim_whitespace(text).parse().ok(),
        _ => None,
    }
}

pub(super) fn number(value: Option<&Value>) -> Option<i64> {
    value?.as_i64().or_else(|| real(value).filter(|real| real.is_finite()).map(|real| real.round() as i64))
}

fn entry_id(value: Option<&Value>, limit: f64) -> Option<i64> {
    real(value).filter(|real| real.fract() == 0.0 && (0.0..=limit).contains(real)).map(|real| real as i64)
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
        _ => None,
    }
}

fn lore_entry(entry: &Map<String, Value>) -> Value {
    let insertion_order = number(entry.get("order")).unwrap_or(100);
    let placed = number(entry.get("position"));
    let author_note = matches!(placed, Some(2 | 3));
    let position = match placed {
        Some(1) => "after_char",
        Some(2..=4) => "at_depth",
        Some(5) => "before_examples",
        Some(6) => "after_examples",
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
    let probability = if flag(entry, "useProbability", true) {
        number(entry.get("probability")).map_or(100, |percent| percent.clamp(0, 100))
    } else {
        100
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
    let fires_on_nothing = !listed.is_empty() && triggers.is_empty();
    let tags_only = tagged && !exclude && names.is_empty();
    let enabled = !flag(entry, "disable", false) && !fires_on_nothing && !tags_only;
    json!({
        "comment": field(entry, "comment"),
        "keys": texts(entry, "key"),
        "secondary_keys": texts(entry, "keysecondary"),
        "selective": flag(entry, "selective", false),
        "selective_logic": selective_logic,
        "constant": flag(entry, "constant", false),
        "enabled": enabled,
        "insertion_order": insertion_order,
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
        "scan_depth": number(entry.get("scanDepth")).map(|depth| depth.clamp(0, 1000)),
        "case_sensitive": entry.get("caseSensitive").and_then(Value::as_bool),
        "match_whole_words": entry.get("matchWholeWords").and_then(Value::as_bool),
        "match_character_description": flag(entry, "matchCharacterDescription", false),
        "match_persona_description": flag(entry, "matchPersonaDescription", false),
        "character_filter": {"names": names, "exclude": exclude},
        "triggers": triggers,
        "content": field(entry, "content"),
    })
}

fn book_order(entry: &Map<String, Value>) -> (bool, Option<i64>, bool, Option<i64>) {
    let uid = number(entry.get("uid"));
    let shown = number(entry.get("displayIndex")).or(uid);
    (shown.is_none(), shown, uid.is_none(), uid)
}

pub(super) fn is_world_info(file: &Map<String, Value>) -> bool {
    file.get("entries").is_some_and(Value::is_object)
}

impl Config {
    pub(super) fn import_world_info(&mut self, stem: &str, file: &Map<String, Value>) -> Result<ImportedItem> {
        let listed = file.get("entries").and_then(Value::as_object).into_iter().flat_map(Map::values);
        let mut sources: Vec<&Map<String, Value>> = listed.filter_map(Value::as_object).collect();
        sources.sort_by_key(|source| book_order(source));
        let uid = LoreEntry::FIELDS.iter().find(|field| field.key == "uid");
        #[expect(clippy::cast_precision_loss)]
        let room = uid.and_then(|field| field.max).map_or(0.0, Number::as_f64) - sources.len() as f64;
        let mut kept = HashSet::new();
        let entries = (sources.iter())
            .map(|source| {
                let mut read = lore_entry(source);
                if let Some(id) = entry_id(source.get("uid"), room).filter(|&id| kept.insert(id)) {
                    read["uid"] = Value::from(id);
                }
                read
            })
            .collect();
        let named = match trim_whitespace(stem) {
            "" => UNNAMED,
            stem => stem,
        };
        let free = free_name(&self.lore_books, named);
        let values = Map::from_iter([("entries".to_owned(), Value::Array(entries))]);
        let name = self.create_item(Kind::LoreBook, None, &free, &values)?;
        let notice = Some(format!("Imported {} {name}.", Kind::LoreBook));
        Ok(ImportedItem { kind: Kind::LoreBook, notice, name })
    }
}
