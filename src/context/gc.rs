
use std::collections::HashSet;
use std::time::Duration;

use log::info;
use serde_json::Value;

use crate::chat::{Chat, Result};

use super::{Store, hash_context_content};

/// The share of unreferenced item log entries at which a sweep compacts the log, as a numerator
/// and denominator.
const CONTEXT_LOG_COMPACTION_RATIO: (usize, usize) = (1, 4);

/// Every message of every turn of `chat`.
fn chat_messages(chat: &Chat) -> impl Iterator<Item = &crate::chat::Message> {
    chat.turns.iter().flat_map(|turn| &turn.alternates)
}

/// Delete the record of every message `chat` no longer holds; how many.
pub fn sweep_chat_context_records(store: &Store, chat: &Chat) -> Result<usize> {
    let live: HashSet<&str> = chat_messages(chat).map(|message| message.id()).collect();
    let mut count = 0;
    for message_id in store.list_record_ids()? {
        if !live.contains(message_id.as_str()) {
            store.delete_record(&message_id)?;
            count += 1;
        }
    }
    Ok(count)
}

/// Mark the inputs blob and the item log entries `record` references; whether its shape is
/// understood: its items are ranges of two sequence numbers.
fn mark_context_record_references(
    record: &Value,
    hashes: &mut HashSet<String>,
    seqs: &mut HashSet<u64>,
) -> bool {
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

/// Mark what every record references, deleting a record without a version, which a crash tore;
/// whether every record is of version 0, the one format, and its shape understood.
fn mark_context_store_references(
    store: &Store,
    hashes: &mut HashSet<String>,
    seqs: &mut HashSet<u64>,
) -> Result<bool> {
    let mut understood = true;
    for message_id in store.list_record_ids()? {
        let record = store.read_record(&message_id)?;
        match record.as_ref().and_then(|record| record.get("version")) {
            None | Some(Value::Null) => store.delete_record(&message_id)?,
            Some(version) => {
                let known = version.as_u64() == Some(0);
                let record = record.as_ref().expect("a versioned record was read");
                if !known || !mark_context_record_references(record, hashes, seqs) {
                    understood = false;
                }
            }
        }
    }
    Ok(understood)
}

/// Mark the content blob of every retained item log entry, except that of a chat message whose
/// content no message of `chat` still has; the log's entry count and how many are retained.
fn mark_context_item_log_references(
    store: &Store,
    chat: &Chat,
    hashes: &mut HashSet<String>,
    seqs: &HashSet<u64>,
) -> Result<(usize, usize)> {
    let live_content: HashSet<String> = chat_messages(chat)
        .map(|message| hash_context_content(message.content()))
        .collect();
    let entries = store.read_item_log()?;
    let mut retained = 0;
    for entry in &entries {
        if !entry
            .get("seq")
            .and_then(Value::as_u64)
            .is_some_and(|seq| seqs.contains(&seq))
        {
            continue;
        }
        retained += 1;
        if let Some(hash) = entry.get("content_hash").and_then(Value::as_str)
            && (entry.get("kind").and_then(Value::as_str) != Some("chat_message")
                || live_content.contains(hash))
        {
            hashes.insert(hash.to_owned());
        }
    }
    Ok((entries.len(), retained))
}

/// Sweep the chat's store: its records, then, when every record is understood, its blobs
/// written at least `grace` ago that nothing references, and its item log compacted to the
/// referenced entries when at least a quarter are not, dropping the chat's cached item index;
/// then its temporary files written at least `grace` ago.
pub fn sweep_chat_context_store(store: &Store, chat: &mut Chat, grace: Duration) -> Result<()> {
    let mut hashes = HashSet::new();
    let mut seqs = HashSet::new();
    let records = sweep_chat_context_records(store, chat)?;
    let (mut blobs, mut entries) = (0, 0);
    if mark_context_store_references(store, &mut hashes, &mut seqs)? {
        let (total, retained) = mark_context_item_log_references(store, chat, &mut hashes, &seqs)?;
        blobs = store.sweep_blobs(|hash| hashes.contains(hash), grace)?;
        let (numerator, denominator) = CONTEXT_LOG_COMPACTION_RATIO;
        if total > 0 && (total - retained) * denominator >= total * numerator {
            let kept = store.compact_item_log(|entry| {
                entry
                    .get("seq")
                    .and_then(Value::as_u64)
                    .is_some_and(|seq| seqs.contains(&seq))
            })?;
            entries = total.saturating_sub(kept);
            chat.context_item_index = None;
        }
    }
    let temp_files = store.sweep_temp_files(grace)?;
    info!(
        "Swept the context store of chat {}: removed {records} records, {blobs} blobs, {entries} \
         item log entries, and {temp_files} temporary files",
        chat.id
    );
    Ok(())
}
