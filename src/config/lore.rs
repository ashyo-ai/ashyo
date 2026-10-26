use std::borrow::Cow;

use serde_json::{Map, Value};

use super::item::{decode_values, index_of};
use super::node::{self, fields};
use super::{Config, Error, Kind, LoreBook, LoreEntry, Result};
use crate::text::trim_whitespace;

impl LoreEntry {
    pub fn label(&self) -> String {
        match trim_whitespace(&self.comment) {
            "" => join_keys(self.keys.iter().map(String::as_str)),
            comment => comment.to_owned(),
        }
    }
}

pub fn split_keys(text: &str) -> Vec<String> {
    text.split(',').map(trim_whitespace).filter(|key| !key.is_empty()).map(str::to_owned).collect()
}

pub(crate) fn repoint(names: &mut [String], name: &str, to: &str) {
    names.iter_mut().filter(|named| *named == name).for_each(|named| to.clone_into(named));
}

fn nest_parts(entry: &Map<String, Value>, values: &Map<String, Value>) -> Map<String, Value> {
    let mut nested = Map::new();
    for (key, value) in values {
        let part = key.split_once('.').filter(|(field, _)| entry.get(*field).is_some_and(Value::is_object));
        let Some((field, part)) = part else {
            nested.insert(key.clone(), value.clone());
            continue;
        };
        let object = nested.entry(field).or_insert_with(|| entry[field].clone());
        if let Value::Object(object) = object {
            object.insert(part.to_owned(), value.clone());
        }
    }
    nested
}

fn past(highest: Option<i64>) -> i64 {
    highest.map_or(0, |highest| highest.saturating_add(1))
}

pub(crate) fn number_entries(book: &mut Map<String, Value>, next_uid: i64) {
    let given = book.get("next_uid").and_then(Value::as_i64).unwrap_or(0);
    let Some(Value::Array(entries)) = book.get_mut("entries") else {
        return;
    };
    let highest = entries.iter().filter_map(|entry| entry.get("uid")?.as_i64()).max();
    let mut next = next_uid.max(given).max(past(highest));
    for entry in entries.iter_mut() {
        if let Value::Object(fields) = entry
            && !fields.contains_key("uid")
        {
            fields.insert("uid".to_owned(), Value::from(next));
            next = next.saturating_add(1);
        }
    }
    book.insert("next_uid".to_owned(), Value::from(next));
}

impl LoreBook {
    pub(super) fn raise_next_uid(&mut self) {
        self.next_uid = self.next_uid.max(past(self.entries.iter().map(|entry| entry.uid).max()));
    }
}

pub fn join_keys<'a>(keys: impl IntoIterator<Item = &'a str>) -> String {
    keys.into_iter().collect::<Vec<_>>().join(", ")
}

impl Config {
    pub fn lore_book(&self, name: &str) -> Option<&LoreBook> {
        self.lore_books.iter().find(|book| book.name == name)
    }

    pub(super) fn number_lore_entries<'v>(
        &self,
        kind: Kind,
        book: Option<&str>,
        values: &'v Map<String, Value>,
    ) -> Cow<'v, Map<String, Value>> {
        if kind != Kind::LoreBook || !values.contains_key("entries") {
            return Cow::Borrowed(values);
        }
        let mut values = values.clone();
        number_entries(&mut values, book.and_then(|name| self.lore_book(name)).map_or(0, |book| book.next_uid));
        Cow::Owned(values)
    }

    pub(super) fn repoint_character_filters(&mut self, name: &str, to: &str) {
        for entry in self.lore_books.iter_mut().flat_map(|book| &mut book.entries) {
            repoint(&mut entry.character_filter.names, name, to);
        }
    }

    pub fn update_lore_entry(&mut self, book: &str, index: usize, values: &Map<String, Value>) -> Result<()> {
        let at = index_of(&self.lore_books, Kind::LoreBook, book)?;
        let entries = &self.lore_books[at].entries;
        let mut entry = entries.get(index).map(fields).ok_or(Error::UnknownLoreEntry { index })?;
        let path = format!("{}[{at}].entries[{index}]", Kind::LoreBook.path());
        let values = nest_parts(&entry, values);
        entry.extend(decode_values(entries, Kind::LoreBook, &values, &path)?);
        let entry = node::load_fields::<LoreEntry>(&entry, None, &path)?;
        self.lore_books[at].entries[index] = entry;
        Ok(())
    }

    pub fn send_lore_entry(&mut self, book: &str, index: usize, to: &str, moving: bool) -> Result<String> {
        let from = index_of(&self.lore_books, Kind::LoreBook, book)?;
        let into = index_of(&self.lore_books, Kind::LoreBook, to)?;
        let entry = self.lore_books[from].entries.get(index).ok_or(Error::UnknownLoreEntry { index })?;
        let label = entry.label();
        let mut sent = fields(entry);
        sent.shift_remove("uid");
        if moving {
            self.lore_books[from].entries.remove(index);
        }
        let mut entries: Vec<Value> =
            self.lore_books[into].entries.iter().map(|entry| Value::Object(fields(entry))).collect();
        entries.push(Value::Object(sent));
        self.update_item(Kind::LoreBook, to, &Map::from_iter([("entries".to_owned(), Value::Array(entries))]))?;
        Ok(label)
    }
}
