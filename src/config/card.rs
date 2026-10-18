use std::collections::HashSet;

use serde_json::{Map, Value, json};

use super::item::free_name;
use super::node::DISPLAY_NAME;
use super::{Config, Error, Kind, LORE_BOOKS, LoreEntry, Number, Result};
use crate::text::trim_whitespace;

const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

const PNG_CARD_KEYWORDS: [&str; 2] = ["ccv3", "chara"];

const EXAMPLE_MARKER: &str = "<START>";

pub(super) fn is_png(body: &[u8]) -> bool {
    body.len() > PNG_SIGNATURE.len() && body.starts_with(&PNG_SIGNATURE)
}

fn read_u32(body: &[u8], offset: usize) -> usize {
    let bytes = [body[offset], body[offset + 1], body[offset + 2], body[offset + 3]];
    u32::from_be_bytes(bytes) as usize
}

fn find_png_card_text<'a>(body: &'a [u8], keyword: &str) -> Option<&'a [u8]> {
    let keyword = keyword.as_bytes();
    let mut offset = PNG_SIGNATURE.len();
    while offset + 12 <= body.len() {
        let size = read_u32(body, offset);
        let start = offset + 8;
        let end = start + size;
        if end + 4 > body.len() {
            return None;
        }
        let data = &body[start..end];
        if &body[offset + 4..start] == b"tEXt"
            && data.len() > keyword.len()
            && data[keyword.len()] == 0
            && data.starts_with(keyword)
        {
            return Some(&data[keyword.len() + 1..]);
        }
        offset = end + 4;
    }
    None
}

fn base64_digit(byte: u8) -> Option<u32> {
    match byte {
        b'A'..=b'Z' => Some(u32::from(byte - b'A')),
        b'a'..=b'z' => Some(u32::from(byte - b'a') + 26),
        b'0'..=b'9' => Some(u32::from(byte - b'0') + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_base64(text: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    let mut bits = 0u32;
    let mut count = 0u32;
    let mut padding = 0;
    for &byte in text {
        match byte {
            b' ' | b'\t' | b'\n' | b'\r' => {}
            b'=' => {
                padding += 1;
                if padding > 2 || count < 2 {
                    return None;
                }
                count -= 2;
            }
            _ if padding > 0 => return None,
            _ => {
                bits = (bits << 6) | base64_digit(byte)?;
                count += 6;
                if count >= 8 {
                    count -= 8;
                    bytes.push((bits >> count) as u8);
                    bits &= 0xff;
                }
            }
        }
    }
    (count == 0).then_some(bytes)
}

fn extract_png_card(body: &[u8]) -> Result<String> {
    let text =
        PNG_CARD_KEYWORDS.iter().find_map(|keyword| find_png_card_text(body, keyword)).ok_or(Error::PngWithoutCard)?;
    decode_base64(text).and_then(|bytes| String::from_utf8(bytes).ok()).ok_or(Error::PngCardUndecodable)
}

fn resolve_payload(body: &[u8]) -> Result<String> {
    if is_png(body) { extract_png_card(body) } else { String::from_utf8(body.to_vec()).map_err(|_| Error::NotCardData) }
}

fn normalize_text(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn field(content: &Map<String, Value>, key: &str) -> String {
    match content.get(key) {
        Some(Value::String(text)) => normalize_text(text),
        _ => String::new(),
    }
}

fn find_example_marker(text: &str) -> Option<usize> {
    text.as_bytes()
        .windows(EXAMPLE_MARKER.len())
        .position(|window| window.eq_ignore_ascii_case(EXAMPLE_MARKER.as_bytes()))
}

fn example_blocks(text: &str) -> Vec<Value> {
    let mut blocks = Vec::new();
    let mut rest = text;
    loop {
        let index = find_example_marker(rest);
        let block = trim_whitespace(&rest[..index.unwrap_or(rest.len())]);
        if !block.is_empty() {
            blocks.push(Value::String(block.to_owned()));
        }
        match index {
            Some(index) => rest = &rest[index + EXAMPLE_MARKER.len()..],
            None => return blocks,
        }
    }
}

fn greetings(content: &Map<String, Value>) -> Vec<Value> {
    let alternates = match content.get("alternate_greetings") {
        Some(Value::Array(alternates)) => alternates.as_slice(),
        _ => &[],
    };
    content
        .get("first_mes")
        .into_iter()
        .chain(alternates)
        .filter_map(|value| match value {
            Value::String(text) if !trim_whitespace(text).is_empty() => {
                Some(json!({"text": normalize_text(text), "enabled": true}))
            }
            _ => None,
        })
        .collect()
}

fn number(value: Option<&Value>) -> Option<i64> {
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

fn lore_entry(entry: &Map<String, Value>) -> Value {
    let position = match entry.get("position").and_then(Value::as_str) {
        Some("before_char") => "before_char",
        _ => "after_char",
    };
    let empty = Map::new();
    let extensions = entry.get("extensions").and_then(Value::as_object).unwrap_or(&empty);
    let delay = match extensions.get("delay_until_recursion") {
        Some(Value::Bool(true)) => 1,
        level => number(level).filter(|&level| level > 0).unwrap_or(0),
    };
    let messages = |key: &str| number(extensions.get(key)).map_or(0, |count| count.max(0));
    let probability = match flag(extensions, "useProbability", true) {
        true => number(extensions.get("probability")).map_or(100, |percent| percent.clamp(0, 100)),
        false => 100,
    };
    json!({
        "comment": field(entry, "comment"),
        "keys": texts(entry, "keys"),
        "secondary_keys": texts(entry, "secondary_keys"),
        "selective": flag(entry, "selective", false),
        "constant": flag(entry, "constant", false),
        "case_sensitive": entry.get("case_sensitive").and_then(Value::as_bool),
        "enabled": flag(entry, "enabled", true),
        "insertion_order": number(entry.get("insertion_order")).unwrap_or(100),
        "priority": number(entry.get("priority")),
        "probability": probability,
        "exclude_recursion": flag(extensions, "exclude_recursion", false),
        "prevent_recursion": flag(extensions, "prevent_recursion", false),
        "delay_until_recursion": delay,
        "group": field(extensions, "group"),
        "group_override": flag(extensions, "group_override", false),
        "group_weight": number(extensions.get("group_weight")).map_or(100, |weight| weight.clamp(1, 10_000)),
        "use_group_scoring": extensions.get("use_group_scoring").and_then(Value::as_bool),
        "sticky": messages("sticky"),
        "cooldown": messages("cooldown"),
        "delay": messages("delay"),
        "ignore_budget": flag(extensions, "ignore_budget", false),
        "position": position,
        "content": field(entry, "content"),
    })
}

fn lore_book(content: &Map<String, Value>, character: &str) -> Option<(String, Map<String, Value>)> {
    let book = content.get("character_book")?.as_object()?;
    let entries = book.get("entries").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let uid = LoreEntry::FIELDS.iter().find(|field| field.key == "uid");
    let room = uid.and_then(|field| field.max).map_or(0.0, Number::as_f64) - entries.len() as f64;
    let mut kept = HashSet::new();
    let entries: Vec<Value> = (entries.iter().filter_map(Value::as_object))
        .map(|entry| {
            let mut read = lore_entry(entry);
            if let Some(id) = entry_id(entry.get("id"), room).filter(|&id| kept.insert(id)) {
                read["uid"] = Value::from(id);
            }
            read
        })
        .collect();
    if entries.is_empty() {
        return None;
    }
    let name = match trim_whitespace(&field(book, "name")) {
        "" => character.to_owned(),
        name => name.to_owned(),
    };
    Some((name, Map::from_iter([("entries".to_owned(), Value::Array(entries))])))
}

type Card = (String, Map<String, Value>, Option<(String, Map<String, Value>)>);

fn read_card(body: &[u8]) -> Result<Card> {
    let text = resolve_payload(body)?;
    let card = match serde_json::from_str(&text) {
        Ok(Value::Object(card)) => card,
        _ => return Err(Error::CardNotObject),
    };
    let content = match card.get("data") {
        Some(Value::Object(data)) => data,
        _ => &card,
    };
    let name = trim_whitespace(&field(content, "name")).to_owned();
    if name.is_empty() {
        return Err(Error::CardWithoutName);
    }
    let mut values = Map::new();
    for key in ["description", "personality", "scenario"] {
        values.insert(key.to_owned(), Value::String(field(content, key)));
    }
    let examples = example_blocks(&field(content, "mes_example"));
    values.insert("example_messages".to_owned(), Value::Array(examples));
    values.insert("greetings".to_owned(), Value::Array(greetings(content)));
    let book = lore_book(content, &name);
    Ok((name, values, book))
}

impl Config {
    pub fn import_character_card(&mut self, body: &[u8]) -> Result<String> {
        let (name, mut values, book) = read_card(body)?;
        values.insert(DISPLAY_NAME.to_owned(), Value::String(name.clone()));
        let books = match book {
            Some((book, book_values)) => {
                let free = free_name(&self.lore_books, &book);
                vec![Value::String(self.create_item(Kind::LoreBook, None, &free, &book_values)?)]
            }
            None => Vec::new(),
        };
        values.insert(LORE_BOOKS.to_owned(), Value::Array(books));
        let free = free_name(&self.characters, &name);
        self.create_item(Kind::Character, None, &free, &values)
    }
}
