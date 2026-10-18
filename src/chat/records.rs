use std::collections::HashSet;
use std::fmt;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};

use super::database::{Done, Texts, hash_bytes};
use super::{Hash, hash};

pub(crate) const RECORD_VERSION: u64 = 0;

pub(crate) struct ItemRow {
    pub(crate) content: String,
    pub(crate) key: Hash,
    pub(crate) held: bool,
    pub(crate) entry: String,
}

pub(crate) struct RecordRows {
    pub(crate) items: Vec<ItemRow>,
    pub(crate) inputs: String,
    pub(crate) inputs_key: Hash,
    pub(crate) record: Map<String, Value>,
}

#[derive(Debug, Default)]
pub(super) struct Swept {
    records: usize,
    items: usize,
    texts: usize,
    dictionaries: usize,
}

impl fmt::Display for Swept {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Swept { records, items, texts, dictionaries } = self;
        write!(f, "{records} records, {items} items, {texts} texts and {dictionaries} dictionaries")
    }
}

fn collapse_context_item_ranges(seqs: &[u64]) -> Vec<(u64, u64)> {
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    for &seq in seqs {
        match ranges.last_mut() {
            Some(range) if seq == range.1 + 1 => range.1 = seq,
            _ => ranges.push((seq, seq)),
        }
    }
    ranges
}

fn item_seq(connection: &Connection, entry: &str) -> Done<u64> {
    let key = hash(entry);
    let known = connection.query_row("SELECT max(seq) FROM item WHERE key = ?1", [&key[..]], |row| row.get(0))?;
    let seq: i64 = match known {
        Some(seq) => seq,
        None => {
            connection.execute("INSERT INTO item (key, entry) VALUES (?1, ?2)", params![&key[..], entry])?;
            connection.last_insert_rowid()
        }
    };
    Ok(u64::try_from(seq).expect("an item seq is positive"))
}

pub(super) fn write_record(connection: &Connection, texts: &mut Texts, rows: RecordRows) -> Done<i64> {
    let RecordRows { items, inputs, inputs_key, mut record } = rows;
    let mut seqs = Vec::with_capacity(items.len());
    for item in items {
        if item.held {
            texts.put_hashed(connection, &item.content, item.key)?;
        } else {
            texts.put_unheld(connection, &item.content, item.key)?;
        }
        seqs.push(item_seq(connection, &item.entry)?);
    }
    texts.put_hashed(connection, &inputs, inputs_key)?;
    record.insert("items".to_owned(), json!(collapse_context_item_ranges(&seqs)));
    let data = serde_json::to_string(&record).expect("a record encodes as JSON");
    connection.execute("INSERT INTO record (data) VALUES (?1)", [data])?;
    Ok(connection.last_insert_rowid())
}

fn mark_context_record_references(record: &Value, hashes: &mut HashSet<String>, seqs: &mut HashSet<u64>) -> bool {
    if let Some(hash) = record.get("inputs_hash").and_then(Value::as_str) {
        hashes.insert(hash.to_owned());
    }
    let Some(ranges) = record.get("items").and_then(Value::as_array) else {
        return true;
    };
    for range in ranges {
        let bounds = range.as_array().and_then(|range| match range.as_slice() {
            [from, to] => Some((from.as_u64()?, to.as_u64()?)),
            _ => None,
        });
        let Some((from, to)) = bounds else {
            return false;
        };
        seqs.extend(from..=to);
    }
    true
}

fn rows<T: rusqlite::types::FromSql>(connection: &Connection, sql: &str) -> Done<Vec<(i64, T)>> {
    let mut statement = connection.prepare(sql)?;
    let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn sweep(connection: &Connection) -> Done<Swept> {
    let mut swept = Swept {
        records: connection
            .execute("DELETE FROM record WHERE id NOT IN (SELECT record FROM message WHERE record IS NOT NULL)", [])?,
        ..Swept::default()
    };
    let (mut hashes, mut seqs, mut understood) = (HashSet::new(), HashSet::new(), true);
    for (id, data) in rows::<String>(connection, "SELECT id, data FROM record")? {
        let record: Option<Value> = serde_json::from_str(&data).ok();
        match record.as_ref().and_then(|record| record.get("version")) {
            None | Some(Value::Null) => {
                connection.execute("UPDATE message SET record = NULL WHERE record = ?1", [id])?;
                swept.records += connection.execute("DELETE FROM record WHERE id = ?1", [id])?;
            }
            Some(version) => {
                let record = record.as_ref().expect("a versioned record was read");
                if version.as_u64() != Some(RECORD_VERSION)
                    || !mark_context_record_references(record, &mut hashes, &mut seqs)
                {
                    understood = false;
                }
            }
        }
    }
    if understood {
        for (seq, entry) in rows::<String>(connection, "SELECT seq, entry FROM item")? {
            if !u64::try_from(seq).is_ok_and(|seq| seqs.contains(&seq)) {
                swept.items += connection.execute("DELETE FROM item WHERE seq = ?1", [seq])?;
                continue;
            }
            let entry: Value = serde_json::from_str(&entry).unwrap_or_default();
            let held = entry.get("kind").and_then(Value::as_str) != Some("chat_message")
                || entry.get("rewritten") == Some(&Value::Bool(true));
            if let Some(hash) = entry.get("content_hash").and_then(Value::as_str)
                && held
            {
                hashes.insert(hash.to_owned());
            }
        }
        let mut live: HashSet<i64> = HashSet::new();
        let mut statement = connection.prepare("SELECT content, reasoning FROM message")?;
        let mut texts = statement.query([])?;
        while let Some(row) = texts.next()? {
            live.extend([row.get::<_, Option<i64>>(0)?, row.get(1)?].into_iter().flatten());
        }
        for key in hashes.iter().filter_map(hash_bytes) {
            let sql = "SELECT id FROM text WHERE hash = ?1";
            live.extend(connection.query_row(sql, [&key[..]], |row| row.get::<_, i64>(0)).optional()?);
        }
        let mut freed = 0;
        for (id, size) in rows::<i64>(connection, "SELECT id, size FROM text")? {
            if !live.contains(&id) {
                swept.texts += connection.execute("DELETE FROM text WHERE id = ?1", [id])?;
                freed += size;
            }
        }
        if freed > 0 {
            connection.execute("UPDATE chat SET text_size = text_size - ?1", [freed])?;
        }
    }
    swept.dictionaries = connection.execute(
        "DELETE FROM dictionary WHERE id < (SELECT max(id) FROM dictionary) \
         AND id NOT IN (SELECT dictionary FROM text WHERE dictionary IS NOT NULL)",
        [],
    )?;
    Ok(swept)
}
