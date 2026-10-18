use serde_json::{Map, Value, json};

use super::item::free_name;
use super::node::{DISPLAY_NAME, fields};
use super::regex::card_scripts;
use super::world_info::{Dropped, book_entries, card_source, notice};
use super::{Config, Error, ImportedItem, Kind, LORE_BOOKS, REGEX_SCRIPTS, RegexScript, Result};
use crate::rules::check_pattern;
use crate::text::{example_blocks, series, trim_whitespace};

const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

const PNG_CARD_KEYWORDS: [&str; 2] = ["ccv3", "chara"];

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

pub(super) fn field(content: &Map<String, Value>, key: &str) -> String {
    match content.get(key) {
        Some(Value::String(text)) => normalize_text(text),
        _ => String::new(),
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

fn lore_book(
    content: &Map<String, Value>,
    character: &str,
    dropped: &mut Dropped,
) -> Option<(String, Map<String, Value>)> {
    let book = content.get("character_book")?.as_object()?;
    let entries = book.get("entries").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let sources = (entries.iter().enumerate())
        .filter_map(|(index, entry)| Some(card_source(entry.as_object()?, index)))
        .collect();
    let entries = book_entries(sources, dropped);
    if entries.is_empty() {
        return None;
    }
    let name = match trim_whitespace(&field(book, "name")) {
        "" => character.to_owned(),
        name => name.to_owned(),
    };
    Some((name, Map::from_iter([("entries".to_owned(), Value::Array(entries))])))
}

struct Card {
    name: String,
    values: Map<String, Value>,
    book: Option<(String, Map<String, Value>)>,
    scripts: Vec<RegexScript>,
}

fn read_card(body: &[u8], dropped: &mut Dropped) -> Result<Card> {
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
    for key in ["description", "personality", "scenario", "system_prompt", "post_history_instructions"] {
        values.insert(key.to_owned(), Value::String(field(content, key)));
    }
    let examples = example_blocks(&field(content, "mes_example")).into_iter().map(Value::from).collect();
    values.insert("example_messages".to_owned(), Value::Array(examples));
    values.insert("greetings".to_owned(), Value::Array(greetings(content)));
    let book = lore_book(content, &name, dropped);
    let scripts = card_scripts(content, &name);
    Ok(Card { name, values, book, scripts })
}

pub(super) fn script_names(body: &[u8]) -> Vec<String> {
    let scripts = read_card(body, &mut Dropped::default()).map(|card| card.scripts).unwrap_or_default();
    scripts.into_iter().map(|script| script.name).collect()
}

impl Config {
    fn import_card_scripts(&mut self, scripts: Vec<RegexScript>) -> Result<(Vec<Value>, Vec<String>)> {
        let (mut kept, mut left_out) = (Vec::new(), Vec::new());
        for script in scripts {
            if script.applies_to.is_empty() || check_pattern(&script).is_err() {
                left_out.push(script.name);
                continue;
            }
            let free = free_name(&self.regex_scripts, &script.name);
            let mut values = fields(&script);
            values.shift_remove("name");
            kept.push(Value::String(self.create_item(Kind::RegexScript, None, &free, &values)?));
        }
        Ok((kept, left_out))
    }

    pub fn import_character_card(&mut self, body: &[u8], keep_scripts: bool) -> Result<ImportedItem> {
        let mut dropped = Dropped::default();
        let Card { name, mut values, book, scripts } = read_card(body, &mut dropped)?;
        values.insert(DISPLAY_NAME.to_owned(), Value::String(name.clone()));
        let books = match book {
            Some((book, book_values)) => {
                let free = free_name(&self.lore_books, &book);
                vec![Value::String(self.create_item(Kind::LoreBook, None, &free, &book_values)?)]
            }
            None => Vec::new(),
        };
        values.insert(LORE_BOOKS.to_owned(), Value::Array(books));
        let (kept, left_out) = if keep_scripts { self.import_card_scripts(scripts)? } else { Default::default() };
        values.insert(REGEX_SCRIPTS.to_owned(), Value::Array(kept));
        let free = free_name(&self.characters, &name);
        let name = self.create_item(Kind::Character, None, &free, &values)?;
        let mut sentences = dropped.sentences();
        if !left_out.is_empty() {
            sentences.push(format!("Left out regex scripts the card carries: {}.", series(&left_out)));
        }
        let notice = (!sentences.is_empty()).then(|| notice(Kind::Character, &name, sentences));
        Ok(ImportedItem { kind: Kind::Character, name, notice })
    }
}
