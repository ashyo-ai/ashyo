use serde_json::{Map, Value};

use super::item::{decode_values, index_of};
use super::node::{self, fields};
use super::{Config, Error, Kind, LoreBook, LoreEntry, Result};
use crate::text::{WHITESPACE, is_blank, trim_whitespace};

pub const LORE_BOOK: &str = "lore_book";

pub(crate) const REGEX_FLAGS: &str = "gimsuy";

impl LoreEntry {
    pub fn label(&self) -> String {
        match trim_whitespace(&self.comment) {
            "" => join_keys(self.keys.iter().map(String::as_str)),
            comment => comment.to_owned(),
        }
    }
}

fn regex_length(text: &str) -> Option<usize> {
    if !text.starts_with('/') {
        return None;
    }
    let mut escaped = false;
    for (at, char) in text.char_indices().skip(1) {
        match char {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '/' if at > 1 => {
                let after = &text[at + 1..];
                let flags = after.find(|char| !REGEX_FLAGS.contains(char)).unwrap_or(after.len());
                let tail = after[flags..].trim_start_matches(WHITESPACE);
                if tail.is_empty() || tail.starts_with(',') {
                    return Some(at + 1 + flags);
                }
            }
            _ => {}
        }
    }
    None
}

pub fn split_keys(text: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut rest = text;
    loop {
        rest = rest.trim_start_matches(WHITESPACE);
        let end = regex_length(rest).unwrap_or_else(|| rest.find(',').unwrap_or(rest.len()));
        let key = trim_whitespace(&rest[..end]);
        if !key.is_empty() {
            keys.push(key.to_owned());
        }
        match rest[end..].find(',') {
            Some(comma) => rest = &rest[end + comma + 1..],
            None => return keys,
        }
    }
}

pub fn join_keys<'a>(keys: impl IntoIterator<Item = &'a str>) -> String {
    keys.into_iter().collect::<Vec<_>>().join(", ")
}

impl Config {
    pub fn lore_book(&self, name: &str) -> Option<&LoreBook> {
        self.lore_books.iter().find(|book| book.name == name)
    }

    pub(super) fn repoint_lore_book(&mut self, name: &str, to: Option<&str>) {
        for character in self.characters.iter_mut().filter(|character| character.lore_book.as_deref() == Some(name)) {
            character.lore_book = to.map(str::to_owned);
        }
    }

    pub(super) fn check_lore_book(&self, kind: Kind, values: &Map<String, Value>) -> Result<()> {
        match values.get(LORE_BOOK) {
            Some(Value::String(name))
                if kind == Kind::Character && !is_blank(name) && self.lore_book(name).is_none() =>
            {
                Err(Error::unknown_item(Kind::LoreBook, name))
            }
            _ => Ok(()),
        }
    }

    pub fn update_lore_entry(&mut self, book: &str, index: usize, values: &Map<String, Value>) -> Result<()> {
        let at = index_of(&self.lore_books, Kind::LoreBook, book)?;
        let entries = &self.lore_books[at].entries;
        let mut entry = entries.get(index).map(fields).ok_or(Error::UnknownLoreEntry { index })?;
        let path = format!("{}[{at}].entries[{index}]", Kind::LoreBook.path());
        entry.extend(decode_values(entries, Kind::LoreBook, values, &path)?);
        let entry = node::load_fields::<LoreEntry>(&entry, None, &path)?;
        self.lore_books[at].entries[index] = entry;
        Ok(())
    }
}
