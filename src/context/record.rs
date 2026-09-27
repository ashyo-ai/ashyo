
use std::collections::HashMap;

use serde_json::{Value, json};

use crate::chat::{Chat, Result};
use crate::prompt::{Candidate, Inputs};

use super::{Snapshot, Store};

/// The version every record and frozen inputs blob is written with.
const CONTEXT_RECORD_VERSION: u64 = 0;

/// The item log's entries by their text, less the opening brace and sequence number, with the
/// sequence number the next entry takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemIndex {
    /// Each entry's sequence number, keyed by its text after the sequence number.
    pub seqs: HashMap<String, u64>,
    pub next_seq: u64,
}

impl Default for ItemIndex {
    /// The index of an empty item log.
    fn default() -> Self {
        ItemIndex {
            seqs: HashMap::new(),
            next_seq: 1,
        }
    }
}

/// The item log line of `tuple` as entry `seq`.
fn make_item_log_line(seq: u64, tuple: &str) -> String {
    format!("{{\"seq\":{seq},{}", &tuple[1..])
}

/// The sequence number of an item log line: the digits after its first colon.
fn item_log_line_seq(line: &str) -> Option<u64> {
    let rest = &line[line.find(':')? + 1..];
    let digits = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..digits].parse().ok()
}

/// The key of an item log line: its text after its first comma.
fn item_log_line_key(line: &str) -> &str {
    line.find(',').map_or("", |comma| &line[comma + 1..])
}

/// Index the store's item log, the next sequence number following the greatest.
pub fn index_context_item_log(store: &Store) -> Result<ItemIndex> {
    let mut index = ItemIndex::default();
    for line in store.read_item_log_lines()? {
        if let Some(seq) = item_log_line_seq(&line) {
            index.seqs.insert(item_log_line_key(&line).to_owned(), seq);
            index.next_seq = index.next_seq.max(seq + 1);
        }
    }
    Ok(index)
}

/// The item log sequence number of each of `tuples`, appending those the log lacks. `cache`, the
/// chat's index, is used and kept current when present, and is otherwise left absent with the
/// log scanned; it is absent while the log is written, so a failed append leaves it absent.
fn resolve_context_item_seqs(
    store: &Store,
    cache: &mut Option<ItemIndex>,
    tuples: &[String],
) -> Result<Vec<u64>> {
    let cached = cache.take();
    let was_cached = cached.is_some();
    let mut index = match cached {
        Some(index) => index,
        None => index_context_item_log(store)?,
    };
    let mut appended = Vec::new();
    let mut seqs = Vec::with_capacity(tuples.len());
    for tuple in tuples {
        let key = &tuple[1..];
        let seq = match index.seqs.get(key) {
            Some(&seq) => seq,
            None => {
                let seq = index.next_seq;
                index.seqs.insert(key.to_owned(), seq);
                appended.push(make_item_log_line(seq, tuple));
                index.next_seq += 1;
                seq
            }
        };
        seqs.push(seq);
    }
    if !appended.is_empty() {
        store.append_item_log(&appended)?;
    }
    if was_cached {
        *cache = Some(index);
    }
    Ok(seqs)
}

/// The item tuple of `item` whose content is the blob with `content_hash`: an item log entry
/// without its sequence number.
fn encode_context_item_tuple(item: &Candidate, content_hash: &str) -> String {
    let estimate = &item.estimate;
    json!({
        "kind": item.kind,
        "role": item.role,
        "source_id": item.source_id,
        "parent_id": item.parent_id,
        "participant": item.participant,
        "priority": item.priority,
        "content_hash": content_hash,
        "provenance": {"collector": item.provenance.collector},
        "estimate": {
            "value": estimate.value,
            "method": estimate.method,
            "confidence": estimate.confidence,
        },
    })
    .to_string()
}

/// The tuple of each item the snapshot's prompt holds, writing its content as a blob.
fn collect_context_item_tuples(store: &Store, snapshot: &Snapshot) -> Result<Vec<String>> {
    snapshot
        .plan
        .selected_items()
        .iter()
        .map(|item| {
            Ok(encode_context_item_tuple(
                item,
                &store.write_blob(&item.content)?,
            ))
        })
        .collect()
}

/// `seqs` as ranges of consecutive sequence numbers, in order.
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

/// The frozen inputs blob: what the prompt was rendered from but its items.
fn encode_serialization_inputs(inputs: &Inputs) -> String {
    let rows: Vec<Value> = inputs
        .rows
        .iter()
        .map(|row| json!({"section": row.section, "prefix": row.prefix, "enabled": row.enabled}))
        .collect();
    let samplers: serde_json::Map<String, Value> = inputs.samplers.iter().cloned().collect();
    let routing: serde_json::Map<String, Value> = inputs.routing.iter().cloned().collect();
    json!({
        "kind": "serialization_inputs",
        "version": CONTEXT_RECORD_VERSION,
        "protocol": inputs.protocol,
        "provider_key": inputs.provider,
        "model": inputs.model,
        "instruct_template_name": inputs.instruct_template,
        "persona_name": inputs.persona,
        "character_name": inputs.character,
        "example_separator": inputs.example_separator,
        "chat_start": inputs.chat_start,
        "squash_system_messages": inputs.squash_system_messages,
        "prompt_post_processing": inputs.prompt_post_processing,
        "context_rows": rows,
        "samplers": samplers,
        "routing": routing,
        "instruct_values": inputs.instruct.as_ref().map_or_else(|| json!({}), |values| json!(values)),
    })
    .to_string()
}

/// The record of the message with `message_id` in the turn with `turn_id`, generated from
/// `snapshot`, its inputs the blob with `inputs_hash` and its items `ranges` of the item log.
fn encode_context_record(
    message_id: &str,
    turn_id: &str,
    snapshot: &Snapshot,
    inputs_hash: &str,
    ranges: &[(u64, u64)],
) -> String {
    let inputs = &snapshot.inputs;
    let mut record = json!({
        "kind": "context_record",
        "version": CONTEXT_RECORD_VERSION,
        "snapshot_id": snapshot.id,
        "message_id": message_id,
        "turn_id": turn_id,
        "time_created": snapshot.time_created,
        "request_type": snapshot.request_type,
        "skipped_turn_id": snapshot.skipped_turn_id,
        "provider": inputs.provider,
        "protocol": inputs.protocol,
        "model": inputs.model,
        "inputs_hash": inputs_hash,
        "count": snapshot.measured_count.map(|count| json!({
            "value": count.value,
            "method": count.method,
            "confidence": count.confidence,
        })),
    });
    let fields = record.as_object_mut().expect("a record is an object");
    if let Some(budget) = snapshot.budget {
        fields.insert(
            "budget".to_owned(),
            json!({
                "context_size": budget.context_size,
                "generation_reserve": budget.generation_reserve,
                "margin": budget.margin,
                "effective": budget.effective,
            }),
        );
    }
    let rejected: Vec<Value> = snapshot
        .plan
        .rejected
        .iter()
        .map(|run| {
            json!({
                "first_source_id": run.first_source_id,
                "last_source_id": run.last_source_id,
                "count": run.count,
                "estimate_sum": run.estimate_sum,
                "strategy": run.strategy,
            })
        })
        .collect();
    let items: Vec<Value> = ranges.iter().map(|&(from, to)| json!([from, to])).collect();
    fields.extend([
        (
            "preflight_passes".to_owned(),
            json!(snapshot.preflight_passes),
        ),
        ("overflow_retry".to_owned(), json!(snapshot.overflow_retry)),
        ("backend_count".to_owned(), json!(snapshot.backend_count)),
        ("served_model".to_owned(), json!(snapshot.served_model)),
        (
            "served_provider".to_owned(),
            json!(snapshot.served_provider),
        ),
        ("rejected".to_owned(), Value::Array(rejected)),
        ("items".to_owned(), Value::Array(items)),
    ]);
    record.to_string()
}

/// Write the record of the message with `message_id`, generated in `chat` from `snapshot`: each
/// item its prompt held appended to the item log unless an identical one is there, its content
/// and the frozen inputs written as blobs, and the record naming the entries as ranges. A message
/// in no turn of the chat is not recorded. The chat's cached item index is used and kept current.
pub fn persist_context_record(
    store: &Store,
    chat: &mut Chat,
    message_id: &str,
    snapshot: &Snapshot,
) -> Result<()> {
    let Some(turn) = chat
        .turns
        .iter()
        .find(|turn| turn.find_message(message_id).is_some())
    else {
        return Ok(());
    };
    let turn_id = turn.id.clone();
    let tuples = collect_context_item_tuples(store, snapshot)?;
    let seqs = resolve_context_item_seqs(store, &mut chat.context_item_index, &tuples)?;
    let inputs_hash = store.write_blob(&encode_serialization_inputs(&snapshot.inputs))?;
    let record = encode_context_record(
        message_id,
        &turn_id,
        snapshot,
        &inputs_hash,
        &collapse_context_item_ranges(&seqs),
    );
    store.write_record(message_id, &record)
}
