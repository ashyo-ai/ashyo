use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::database::{self, Rows, Texts, create, file_name, insert_chat, is_uuid, migrated_id, uuid};
use super::{Bundle, Result};
use crate::context::Store;
use rusqlite::params;
use serde_json::Value;

#[derive(Default)]
struct Ids(HashMap<String, String>);

impl Ids {
    fn fresh(&mut self, id: &mut String) {
        if !is_uuid(id) {
            *id = self.0.entry(id.clone()).or_insert_with(|| migrated_id(id)).clone();
        }
    }

    fn follow(&self, id: &mut String) {
        if let Some(fresh) = self.0.get(id) {
            id.clone_from(fresh);
        }
    }

    fn follow_field(&self, object: &mut Value, key: &str) {
        if let Some(Value::String(id)) = object.get_mut(key) {
            self.follow(id);
        }
    }
}

fn read_records(store: &Store, ids: &Ids, messages: &HashSet<String>) -> Result<Vec<(String, Value)>> {
    let mut records = Vec::new();
    for mut message in store.list_record_ids()? {
        let Some(mut record) = store.read_record(&message)? else {
            continue;
        };
        ids.follow(&mut message);
        if !messages.contains(&message) {
            continue;
        }
        for key in ["message_id", "turn_id", "skipped_turn_id"] {
            ids.follow_field(&mut record, key);
        }
        for run in record.get_mut("rejected").and_then(Value::as_array_mut).into_iter().flatten() {
            if run.get("kind").and_then(Value::as_str).is_none_or(|kind| kind == "evicted_range") {
                ids.follow_field(run, "first_source_id");
                ids.follow_field(run, "last_source_id");
            }
        }
        records.push((message, record));
    }
    Ok(records)
}

fn read_items(store: &Store, ids: &Ids) -> Result<Vec<(i64, Value)>> {
    let mut items = Vec::new();
    for mut entry in store.read_item_log()? {
        let Some(seq) = entry.as_object_mut().and_then(|entry| entry.shift_remove("seq")) else {
            continue;
        };
        let Some(seq) = seq.as_i64() else {
            continue;
        };
        if entry.get("kind").and_then(Value::as_str) == Some("chat_message") {
            ids.follow_field(&mut entry, "source_id");
            ids.follow_field(&mut entry, "parent_id");
        }
        items.push((seq, entry));
    }
    Ok(items)
}

pub(super) fn to_database(dir: &Path) -> Result<PathBuf> {
    let Bundle { mut meta, mut state, mut turns } = Bundle::read(dir)?;
    let mut ids = Ids::default();
    ids.fresh(&mut meta.id);
    for turn in &mut turns {
        ids.fresh(&mut turn.id);
        for message in &mut turn.alternates {
            super::authored!(message, message => ids.fresh(&mut message.id));
        }
    }
    for turn in &mut turns {
        if let Some(parent) = &mut turn.parent {
            ids.follow(parent);
        }
    }
    if let Some(leaf) = &mut state.leaf {
        ids.follow(leaf);
    }
    let messages: HashSet<String> =
        turns.iter().flat_map(|turn| &turn.alternates).map(|message| message.id().to_owned()).collect();
    let store = Store::new(dir);
    let records = read_records(&store, &ids, &messages)?;
    let items = read_items(&store, &ids)?;
    let inputs = records.iter().filter_map(|(_, record)| record.get("inputs_hash"));
    let contents = items.iter().filter_map(|(_, item)| item.get("content_hash"));
    let hashes: HashSet<&str> = inputs.chain(contents).filter_map(Value::as_str).collect();
    let mut blobs = Vec::new();
    for hash in hashes {
        blobs.extend(store.read_blob(hash)?);
    }
    let path = dir.with_file_name(file_name(meta.time_created, &meta.id));
    let written = create(&path, |tx| {
        insert_chat(tx, &meta, &state)?;
        let mut texts = Texts::load(tx)?;
        let mut rows = Rows::prepare(tx)?;
        for (seq, turn) in turns.iter().enumerate() {
            rows.insert_turn(turn, seq as i64)?;
            rows.write_messages(tx, &mut texts, turn, false)?;
        }
        drop(rows);
        for text in &blobs {
            texts.put(tx, text)?;
        }
        for (seq, entry) in &items {
            let entry = entry.to_string();
            tx.execute(
                "INSERT OR REPLACE INTO item (seq, key, entry) VALUES (?1, ?2, ?3)",
                params![seq, &database::hash(&entry)[..], entry],
            )?;
        }
        for (message, record) in &records {
            tx.execute("INSERT INTO record (data) VALUES (?1)", [record.to_string()])?;
            let id = tx.last_insert_rowid();
            tx.execute("UPDATE message SET record = ?1 WHERE id = ?2", params![id, &uuid(message)?[..]])?;
        }
        texts.finish(tx)
    });
    written.map_err(|fault| fault.at(&path))?;
    Ok(path)
}
