
use std::collections::HashMap;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::chat::{Chat, Result, Timestamp};
use crate::config::{ContextRow, PromptPostProcessing};
use crate::prompt::{Candidate, CandidateKind, Inputs};

use super::{
    Budget, Estimate, EvictionPolicy, EvictionRun, EvictionStrategy, Plan, Provenance,
    RejectionKind, Snapshot, Store, hash_context_content,
};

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

/// `provenance` as an item log entry writes it: its collector, tier (null when absent),
/// trigger, and dependencies.
fn encode_context_provenance(provenance: &Provenance) -> Value {
    json!({
        "collector": provenance.collector,
        "tier": provenance.tier,
        "trigger": provenance.trigger,
        "dependencies": provenance.dependencies,
    })
}

/// `estimate` as a record and an item log entry write it: its unit, value, method, and
/// confidence.
fn encode_context_estimate(estimate: &Estimate) -> Value {
    json!({
        "unit": estimate.unit,
        "value": estimate.value,
        "method": estimate.method,
        "confidence": estimate.confidence,
    })
}

/// The item tuple of `item` whose content is the blob with `content_hash`: an item log entry
/// without its sequence number.
fn encode_context_item_tuple(item: &Candidate, content_hash: &str) -> String {
    json!({
        "kind": item.kind,
        "role": item.role,
        "source_id": item.source_id,
        "parent_id": item.parent_id,
        "participant": item.participant,
        "priority": item.priority,
        "content_hash": content_hash,
        "provenance": encode_context_provenance(&item.provenance),
        "estimate": encode_context_estimate(&item.estimate),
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
        "count": snapshot.measured_count.as_ref().map(encode_context_estimate),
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
                "kind": RejectionKind::EvictedRange,
                "first_source_id": run.first_source_id,
                "last_source_id": run.last_source_id,
                "count": run.count,
                "estimate_sum": run.estimate_sum,
                "policy": run.policy,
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

/// What an item whose content blob is gone reads back as.
const UNAVAILABLE_CONTENT: &str = "[content unavailable]";

/// What a chat message whose content blob is gone reads back as once the message is deleted.
const DELETED_CONTENT: &str = "[content unavailable: message deleted]";

/// What a chat message whose content blob is gone reads back as once the message was edited.
const SUPERSEDED_CONTENT: &str = "[content unavailable: superseded by a later edit]";

/// `data`'s `key` decoded as `T`; none when absent, null, or not a `T`.
fn field<T: DeserializeOwned>(data: &Value, key: &str) -> Option<T> {
    data.get(key)
        .filter(|value| !value.is_null())
        .and_then(|value| T::deserialize(value).ok())
}

/// `data`'s `key`, an object, as its entries in order; none when it is not an object.
fn entries(data: &Value, key: &str) -> Vec<(String, Value)> {
    data.get(key)
        .and_then(Value::as_object)
        .map(|object| {
            object
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// The content of the item log `entry` whose content hashed to `hash`: its blob; when the blob
/// is gone, a chat message reads as deleted when the chat no longer holds it, superseded when
/// its content has changed since, and unavailable otherwise, as does any other item.
fn resolve_context_item_content(
    store: &Store,
    chat: &Chat,
    entry: &Value,
    hash: &str,
) -> Result<String> {
    if let Some(content) = store.read_blob(hash)? {
        return Ok(content);
    }
    if field::<CandidateKind>(entry, "kind") != Some(CandidateKind::ChatMessage) {
        return Ok(UNAVAILABLE_CONTENT.to_owned());
    }
    let message = field::<String>(entry, "source_id").and_then(|id| chat.find_message(&id).ok());
    Ok(match message {
        None => DELETED_CONTENT,
        Some(message) if hash_context_content(message.content()) == hash => UNAVAILABLE_CONTENT,
        Some(_) => SUPERSEDED_CONTENT,
    }
    .to_owned())
}

/// The estimate `data` holds, not yet estimated where it holds none, in tokens unless it says
/// otherwise.
fn decode_context_estimate(data: &Value) -> Estimate {
    Estimate {
        unit: field(data, "unit").unwrap_or_default(),
        value: field(data, "value"),
        method: field(data, "method").unwrap_or_default(),
        confidence: field(data, "confidence").unwrap_or_default(),
    }
}

/// The provenance `data` holds; none when its collector, trigger, or dependencies do not
/// decode, or its tier is absent or neither null nor a name.
fn decode_context_provenance(data: &Value) -> Option<Provenance> {
    let tier = match data.get("tier")? {
        Value::Null => None,
        Value::String(tier) => Some(tier.clone()),
        _ => return None,
    };
    Some(Provenance {
        collector: field(data, "collector")?,
        trigger: field(data, "trigger")?,
        tier,
        dependencies: field(data, "dependencies")?,
    })
}

/// The item the item log `entry` holds, its content resolved in `chat`; none when its kind,
/// role, or provenance does not decode.
fn decode_context_item(store: &Store, chat: &Chat, entry: &Value) -> Result<Option<Candidate>> {
    let (Some(kind), Some(role), Some(provenance)) = (
        field(entry, "kind"),
        field(entry, "role"),
        entry.get("provenance").and_then(decode_context_provenance),
    ) else {
        return Ok(None);
    };
    let collector = provenance.collector;
    let hash = field::<String>(entry, "content_hash").unwrap_or_default();
    let content = resolve_context_item_content(store, chat, entry, &hash)?;
    Ok(Some(Candidate {
        source_id: field(entry, "source_id"),
        participant: field(entry, "participant"),
        parent_id: field(entry, "parent_id"),
        estimate: entry
            .get("estimate")
            .map(decode_context_estimate)
            .unwrap_or_default(),
        provenance,
        ..Candidate::new(
            kind,
            role,
            content,
            field(entry, "priority").unwrap_or_default(),
            collector,
        )
    }))
}

/// The items `record` names, in order: each sequence number of its ranges whose item log entry
/// is present and decodes.
fn resolve_context_record_items(
    store: &Store,
    chat: &Chat,
    record: &Value,
) -> Result<Vec<Candidate>> {
    let log: HashMap<u64, Value> = store
        .read_item_log()?
        .into_iter()
        .filter_map(|entry| Some((entry.get("seq")?.as_u64()?, entry)))
        .collect();
    let mut items = Vec::new();
    for (from, to) in field::<Vec<(u64, u64)>>(record, "items").unwrap_or_default() {
        for seq in from..=to {
            if let Some(entry) = log.get(&seq)
                && let Some(item) = decode_context_item(store, chat, entry)?
            {
                items.push(item);
            }
        }
    }
    Ok(items)
}

/// The inputs the frozen inputs blob `data` holds; none when its protocol, provider, or
/// instruct values do not decode.
fn decode_serialization_inputs(data: &Value) -> Option<Inputs> {
    let instruct = match data.get("instruct_values") {
        Some(Value::Object(values)) if !values.is_empty() => Some(field(data, "instruct_values")?),
        _ => None,
    };
    let rows = data
        .get("context_rows")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| {
            Some(ContextRow {
                section: field(row, "section")?,
                prefix: field(row, "prefix").unwrap_or_default(),
                enabled: field(row, "enabled").unwrap_or_default(),
            })
        })
        .collect();
    Some(Inputs {
        provider: field(data, "provider_key")?,
        model: field(data, "model"),
        protocol: field(data, "protocol")?,
        samplers: entries(data, "samplers"),
        routing: entries(data, "routing"),
        instruct_template: field(data, "instruct_template_name"),
        instruct,
        rows,
        example_separator: field(data, "example_separator").unwrap_or_default(),
        chat_start: field(data, "chat_start").unwrap_or_default(),
        squash_system_messages: field(data, "squash_system_messages").unwrap_or_default(),
        prompt_post_processing: field(data, "prompt_post_processing")
            .unwrap_or(PromptPostProcessing::None),
        persona: field(data, "persona_name").unwrap_or_default(),
        character: field(data, "character_name").unwrap_or_default(),
    })
}

/// The budget `data` holds, if it holds all of it.
fn decode_context_budget(data: &Value) -> Option<Budget> {
    Some(Budget {
        context_size: field(data, "context_size")?,
        generation_reserve: field(data, "generation_reserve")?,
        margin: field(data, "margin")?,
        effective: field(data, "effective")?,
    })
}

/// The eviction run `data` holds, of the one rejection kind, for the budget and oldest first
/// unless it says otherwise.
fn decode_context_eviction(data: &Value) -> EvictionRun {
    EvictionRun {
        first_source_id: field(data, "first_source_id"),
        last_source_id: field(data, "last_source_id"),
        count: field(data, "count").unwrap_or_default(),
        estimate_sum: field(data, "estimate_sum").unwrap_or_default(),
        policy: field(data, "policy").unwrap_or(EvictionPolicy::Budget),
        strategy: field(data, "strategy").unwrap_or(EvictionStrategy::OldestFirst),
    }
}

/// The snapshot `record` of `chat` was generated from, read back from the store: its frozen
/// inputs, its items with every one selected, and what it recorded of its budget, evictions,
/// counts, and request. None unless the record is version 0 and its inputs blob, identity,
/// request, and time read back.
pub fn decode_context_record(
    store: &Store,
    chat: &Chat,
    record: &Value,
) -> Result<Option<Snapshot>> {
    if record.get("version").and_then(Value::as_u64) != Some(CONTEXT_RECORD_VERSION) {
        return Ok(None);
    }
    let Some(blob) = field::<String>(record, "inputs_hash")
        .map(|hash| store.read_blob(&hash))
        .transpose()?
        .flatten()
    else {
        return Ok(None);
    };
    let inputs = serde_json::from_str(&blob)
        .ok()
        .and_then(|data| decode_serialization_inputs(&data));
    let time_created =
        field::<String>(record, "time_created").and_then(|text| Timestamp::parse(&text));
    let (Some(inputs), Some(id), Some(request_type), Some(time_created)) = (
        inputs,
        field(record, "snapshot_id"),
        field(record, "request_type"),
        time_created,
    ) else {
        return Ok(None);
    };
    let rejected = record
        .get("rejected")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(decode_context_eviction)
        .collect();
    let plan = Plan {
        rejected,
        ..Plan::new(resolve_context_record_items(store, chat, record)?)
    };
    Ok(Some(Snapshot {
        id,
        plan,
        inputs,
        budget: record.get("budget").and_then(decode_context_budget),
        measured_count: record
            .get("count")
            .filter(|count| !count.is_null())
            .map(decode_context_estimate),
        backend_count: field(record, "backend_count"),
        served_model: field(record, "served_model"),
        served_provider: field(record, "served_provider"),
        preflight_passes: field(record, "preflight_passes").unwrap_or_default(),
        overflow_retry: field(record, "overflow_retry"),
        request_type,
        skipped_turn_id: field(record, "skipped_turn_id"),
        time_created,
    }))
}
