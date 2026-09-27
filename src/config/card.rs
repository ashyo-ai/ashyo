
use serde_json::{Map, Value};

use super::{Config, Error, Kind, Result};

const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

/// The keywords of the PNG text chunks that carry a card, in order of preference.
const PNG_CARD_KEYWORDS: [&str; 2] = ["ccv3", "chara"];

/// The marker that opens each block of example messages, matched ignoring ASCII case.
const EXAMPLE_MARKER: &str = "<START>";

/// The characters whitespace trimming removes.
const WHITESPACE: [char; 5] = [' ', '\t', '\n', '\r', '\x0c'];

fn trim_whitespace(text: &str) -> &str {
    text.trim_matches(WHITESPACE)
}

fn is_png(body: &[u8]) -> bool {
    body.len() > PNG_SIGNATURE.len() && body.starts_with(&PNG_SIGNATURE)
}

fn read_u32(body: &[u8], offset: usize) -> usize {
    let bytes = [
        body[offset],
        body[offset + 1],
        body[offset + 2],
        body[offset + 3],
    ];
    u32::from_be_bytes(bytes) as usize
}

/// The text after `keyword` of the first `tEXt` chunk with that keyword, walking the chunks from
/// the signature until one runs past the end of `body`.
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

/// The value of a base64 digit.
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

/// Decode base64 `text`, ignoring spaces, tabs, line feeds, and carriage returns anywhere. At most
/// two `=` may pad the end, each only where it stands for missing bits, and the digits must end on
/// a whole byte.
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

/// The card JSON a PNG carries in a text chunk, preferring `ccv3` to `chara`, base64-decoded.
fn extract_png_card(body: &[u8]) -> Result<String> {
    let text = PNG_CARD_KEYWORDS
        .iter()
        .find_map(|keyword| find_png_card_text(body, keyword))
        .ok_or(Error::PngWithoutCard)?;
    decode_base64(text)
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or(Error::PngCardUndecodable)
}

/// The card JSON of `body`: the card a PNG carries, or else `body` as UTF-8 text.
fn resolve_payload(body: &[u8]) -> Result<String> {
    if is_png(body) {
        extract_png_card(body)
    } else {
        String::from_utf8(body.to_vec()).map_err(|_| Error::NotCardData)
    }
}

/// `text` with each CRLF and each lone CR turned into LF.
fn normalize_text(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// The string at `key` of `content`, line endings normalized; empty when it is not a string.
fn field(content: &Map<String, Value>, key: &str) -> String {
    match content.get(key) {
        Some(Value::String(text)) => normalize_text(text),
        _ => String::new(),
    }
}

/// The byte index of the first example marker in `text`.
fn find_example_marker(text: &str) -> Option<usize> {
    text.as_bytes()
        .windows(EXAMPLE_MARKER.len())
        .position(|window| window.eq_ignore_ascii_case(EXAMPLE_MARKER.as_bytes()))
}

/// The blocks of `text` between example markers, trimmed, skipping empty ones.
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

/// `first_mes`, then each of `alternate_greetings`, keeping each that is a string not blank,
/// line endings normalized.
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
                Some(Value::String(normalize_text(text)))
            }
            _ => None,
        })
        .collect()
}

/// The name and the character field values of the card `body`. A card's fields sit under its
/// `data` object when it has one, and at its top level otherwise.
fn read_card(body: &[u8]) -> Result<(String, Map<String, Value>)> {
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
    Ok((name, values))
}

impl Config {
    /// Import the character card `body` as a new character, named by the card's name trimmed,
    /// which must be unused. `body` is the card's JSON, in V1 shape with its fields at the top
    /// level or in V2 or V3 shape with them under `data`, or a PNG carrying that JSON base64-encoded
    /// in a `ccv3` or `chara` text chunk. A field that is absent or not a string is empty; line
    /// endings become LF; the example messages split into blocks at each `<START>`; and the
    /// greetings are `first_mes` then `alternate_greetings`, skipping blank ones. Returns the name.
    pub fn import_character_card(&mut self, body: &[u8]) -> Result<String> {
        let (name, values) = read_card(body)?;
        self.create_item(Kind::Character, None, &name, &values)
    }
}
