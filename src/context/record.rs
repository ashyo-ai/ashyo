//! Records share item log entries across overlapping prompts.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::chat::{Chat, Result, Timestamp};
use crate::config::{ContextRow, ContextSection, PromptPostProcessing, Protocol, ProviderKey};
use crate::prompt::{Candidate, CandidateKind, Inputs, InstructValues, Role};

use super::{Budget, Estimate, EvictionRun, Plan, Provenance, RequestType, Snapshot, Store, hash_context_content};

const CONTEXT_RECORD_VERSION: u64 = 0;

/// What a document in the store is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RecordKind {
    ContextRecord,
    SerializationInputs,
}

/// Entries keyed by their text less the opening brace and sequence number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemIndex {
    pub seqs: HashMap<String, u64>,
    pub next_seq: u64,
}

impl Default for ItemIndex {
    fn default() -> Self {
        ItemIndex { seqs: HashMap::new(), next_seq: 1 }
    }
}

fn make_item_log_line(seq: u64, tuple: &str) -> String {
    format!("{{\"seq\":{seq},{}", &tuple[1..])
}

/// The digits after its first colon.
fn item_log_line_seq(line: &str) -> Option<u64> {
    let rest = &line[line.find(':')? + 1..];
    let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    rest[..digits].parse().ok()
}

/// Its text after its first comma.
fn item_log_line_key(line: &str) -> &str {
    line.find(',').map_or("", |comma| &line[comma + 1..])
}

/// The next sequence number follows the greatest.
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

/// `cache` is absent while the log is written, so a failed append leaves it absent.
fn resolve_context_item_seqs(store: &Store, cache: &mut Option<ItemIndex>, tuples: &[String]) -> Result<Vec<u64>> {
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

/// An item log entry without its sequence number; a field it lacks reads as its default.
#[derive(Serialize, Deserialize)]
struct ItemEntry {
    kind: CandidateKind,
    role: Role,
    #[serde(default)]
    source_id: Option<String>,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    participant: Option<String>,
    #[serde(default)]
    priority: i32,
    #[serde(default)]
    content_hash: String,
    provenance: Provenance,
    #[serde(default)]
    estimate: Estimate,
}

impl ItemEntry {
    fn of(item: &Candidate, content_hash: String) -> ItemEntry {
        ItemEntry {
            kind: item.kind,
            role: item.role,
            source_id: item.source_id.clone(),
            parent_id: item.parent_id.clone(),
            participant: item.participant.clone(),
            priority: item.priority,
            content_hash,
            provenance: item.provenance.clone(),
            estimate: item.estimate,
        }
    }
}

fn collect_context_item_tuples(store: &Store, snapshot: &Snapshot) -> Result<Vec<String>> {
    (snapshot.plan.selected_items().iter())
        .map(|item| {
            let entry = ItemEntry::of(item, store.write_blob(&item.content)?);
            Ok(serde_json::to_string(&entry).expect("an item entry encodes as JSON"))
        })
        .collect()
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

#[derive(Serialize, Deserialize)]
struct RecordRow {
    section: ContextSection,
    #[serde(default)]
    prefix: String,
    #[serde(default)]
    enabled: bool,
}

/// What the prompt was rendered from but its items; a field it lacks reads as its default.
#[derive(Serialize, Deserialize)]
struct SerializationInputs {
    kind: RecordKind,
    version: u64,
    protocol: Protocol,
    provider_key: ProviderKey,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    instruct_template_name: Option<String>,
    #[serde(default)]
    persona_name: String,
    #[serde(default)]
    character_name: String,
    #[serde(default)]
    example_separator: String,
    #[serde(default)]
    chat_start: String,
    #[serde(default)]
    squash_system_messages: bool,
    #[serde(default)]
    prompt_post_processing: PromptPostProcessing,
    #[serde(default)]
    context_rows: Vec<RecordRow>,
    #[serde(default)]
    samplers: Map<String, Value>,
    #[serde(default)]
    routing: Map<String, Value>,
    /// Empty without an instruct template.
    #[serde(default)]
    instruct_values: Map<String, Value>,
}

impl SerializationInputs {
    fn of(inputs: &Inputs) -> SerializationInputs {
        let instruct_values = match &inputs.instruct {
            Some(values) => match serde_json::to_value(values) {
                Ok(Value::Object(values)) => values,
                _ => unreachable!("instruct values encode as an object"),
            },
            None => Map::new(),
        };
        SerializationInputs {
            kind: RecordKind::SerializationInputs,
            version: CONTEXT_RECORD_VERSION,
            protocol: inputs.protocol,
            provider_key: inputs.provider,
            model: inputs.model.clone(),
            instruct_template_name: inputs.instruct_template.clone(),
            persona_name: inputs.persona.clone(),
            character_name: inputs.character.clone(),
            example_separator: inputs.example_separator.clone(),
            chat_start: inputs.chat_start.clone(),
            squash_system_messages: inputs.squash_system_messages,
            prompt_post_processing: inputs.prompt_post_processing,
            context_rows: (inputs.rows.iter())
                .map(|row| RecordRow { section: row.section, prefix: row.prefix.clone(), enabled: row.enabled })
                .collect(),
            samplers: inputs.samplers.iter().cloned().collect(),
            routing: inputs.routing.iter().cloned().collect(),
            instruct_values,
        }
    }

    /// None when its instruct values do not decode.
    fn into_inputs(self) -> Option<Inputs> {
        let instruct = match self.instruct_values.is_empty() {
            true => None,
            false => Some(serde_json::from_value::<InstructValues>(Value::Object(self.instruct_values)).ok()?),
        };
        Some(Inputs {
            provider: self.provider_key,
            model: self.model,
            protocol: self.protocol,
            samplers: self.samplers.into_iter().collect(),
            routing: self.routing.into_iter().collect(),
            instruct_template: self.instruct_template_name,
            instruct,
            rows: (self.context_rows.into_iter())
                .map(|row| ContextRow { section: row.section, prefix: row.prefix, enabled: row.enabled })
                .collect(),
            example_separator: self.example_separator,
            chat_start: self.chat_start,
            squash_system_messages: self.squash_system_messages,
            prompt_post_processing: self.prompt_post_processing,
            persona: self.persona_name,
            character: self.character_name,
        })
    }
}

/// A message's prompt as planned; a field it lacks reads as its default, the budget absent as none.
#[derive(Serialize, Deserialize)]
struct ContextRecord {
    kind: RecordKind,
    version: u64,
    snapshot_id: String,
    message_id: String,
    turn_id: String,
    time_created: Timestamp,
    request_type: RequestType,
    #[serde(default)]
    skipped_turn_id: Option<String>,
    provider: ProviderKey,
    protocol: Protocol,
    #[serde(default)]
    model: Option<String>,
    inputs_hash: String,
    #[serde(default)]
    count: Option<Estimate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    budget: Option<Budget>,
    #[serde(default)]
    preflight_passes: usize,
    #[serde(default)]
    overflow_retry: Option<String>,
    #[serde(default)]
    backend_count: Option<i64>,
    #[serde(default)]
    served_model: Option<String>,
    #[serde(default)]
    served_provider: Option<String>,
    #[serde(default)]
    rejected: Vec<EvictionRun>,
    /// Ranges of item log sequence numbers, in prompt order.
    #[serde(default)]
    items: Vec<(u64, u64)>,
}

impl ContextRecord {
    fn of(message_id: &str, turn_id: &str, snapshot: &Snapshot, inputs_hash: String, items: Vec<(u64, u64)>) -> Self {
        let inputs = &snapshot.inputs;
        ContextRecord {
            kind: RecordKind::ContextRecord,
            version: CONTEXT_RECORD_VERSION,
            snapshot_id: snapshot.id.clone(),
            message_id: message_id.to_owned(),
            turn_id: turn_id.to_owned(),
            time_created: snapshot.time_created,
            request_type: snapshot.request_type,
            skipped_turn_id: snapshot.skipped_turn_id.clone(),
            provider: inputs.provider,
            protocol: inputs.protocol,
            model: inputs.model.clone(),
            inputs_hash,
            count: snapshot.measured_count,
            budget: snapshot.budget,
            preflight_passes: snapshot.preflight_passes,
            overflow_retry: snapshot.overflow_retry.clone(),
            backend_count: snapshot.backend_count,
            served_model: snapshot.served_model.clone(),
            served_provider: snapshot.served_provider.clone(),
            rejected: snapshot.plan.rejected.clone(),
            items,
        }
    }
}

/// A message in no turn of the chat is not recorded; the chat's item index is kept current.
pub fn persist_context_record(store: &Store, chat: &mut Chat, message_id: &str, snapshot: &Snapshot) -> Result<()> {
    let Ok(turn) = chat.message_turn(message_id) else {
        return Ok(());
    };
    let turn_id = turn.id.clone();
    let tuples = collect_context_item_tuples(store, snapshot)?;
    let seqs = resolve_context_item_seqs(store, &mut chat.context_item_index, &tuples)?;
    let inputs = serde_json::to_string(&SerializationInputs::of(&snapshot.inputs)).expect("inputs encode as JSON");
    let inputs_hash = store.write_blob(&inputs)?;
    let record = ContextRecord::of(message_id, &turn_id, snapshot, inputs_hash, collapse_context_item_ranges(&seqs));
    store.write_record(message_id, &serde_json::to_string(&record).expect("a record encodes as JSON"))
}

const UNAVAILABLE_CONTENT: &str = "[content unavailable]";

const DELETED_CONTENT: &str = "[content unavailable: message deleted]";

const SUPERSEDED_CONTENT: &str = "[content unavailable: superseded by a later edit]";

/// A missing blob reads as deleted if the chat lost it, superseded if edited, else unavailable.
fn resolve_context_item_content(store: &Store, chat: &Chat, entry: &ItemEntry) -> Result<String> {
    if let Some(content) = store.read_blob(&entry.content_hash)? {
        return Ok(content);
    }
    if entry.kind != CandidateKind::ChatMessage {
        return Ok(UNAVAILABLE_CONTENT.to_owned());
    }
    let message = entry.source_id.as_deref().and_then(|id| chat.find_message(id).ok());
    Ok(match message {
        None => DELETED_CONTENT,
        Some(message) if hash_context_content(message.content()) == entry.content_hash => UNAVAILABLE_CONTENT,
        Some(_) => SUPERSEDED_CONTENT,
    }
    .to_owned())
}

fn decode_context_item(store: &Store, chat: &Chat, entry: ItemEntry) -> Result<Candidate> {
    let content = resolve_context_item_content(store, chat, &entry)?;
    let collector = entry.provenance.collector;
    Ok(Candidate {
        source_id: entry.source_id,
        participant: entry.participant,
        parent_id: entry.parent_id,
        estimate: entry.estimate,
        provenance: entry.provenance,
        ..Candidate::new(entry.kind, entry.role, content, entry.priority, collector)
    })
}

/// Skips sequence numbers whose entry is absent or does not decode.
fn resolve_context_record_items(store: &Store, chat: &Chat, ranges: &[(u64, u64)]) -> Result<Vec<Candidate>> {
    let log: HashMap<u64, Value> =
        store.read_item_log()?.into_iter().filter_map(|entry| Some((entry.get("seq")?.as_u64()?, entry))).collect();
    let mut items = Vec::new();
    for &(from, to) in ranges {
        for seq in from..=to {
            if let Some(entry) = log.get(&seq)
                && let Ok(entry) = ItemEntry::deserialize(entry)
            {
                items.push(decode_context_item(store, chat, entry)?);
            }
        }
    }
    Ok(items)
}

/// Every item comes back selected; none unless version 0 with inputs, identity, request, time.
pub fn decode_context_record(store: &Store, chat: &Chat, record: &Value) -> Result<Option<Snapshot>> {
    let Ok(record) = ContextRecord::deserialize(record) else {
        return Ok(None);
    };
    if record.version != CONTEXT_RECORD_VERSION {
        return Ok(None);
    }
    let Some(blob) = store.read_blob(&record.inputs_hash)? else {
        return Ok(None);
    };
    let inputs = serde_json::from_str::<SerializationInputs>(&blob).ok().and_then(SerializationInputs::into_inputs);
    let Some(inputs) = inputs else {
        return Ok(None);
    };
    let items = resolve_context_record_items(store, chat, &record.items)?;
    Ok(Some(Snapshot {
        id: record.snapshot_id,
        plan: Plan { rejected: record.rejected, ..Plan::new(items) },
        inputs,
        budget: record.budget,
        measured_count: record.count,
        backend_count: record.backend_count,
        served_model: record.served_model,
        served_provider: record.served_provider,
        preflight_passes: record.preflight_passes,
        overflow_retry: record.overflow_retry,
        resent: false,
        request_type: record.request_type,
        skipped_turn_id: record.skipped_turn_id,
        time_created: record.time_created,
    }))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;
    use crate::chat::{HumanMessage, Message, ModelMessage, SettingsPatch, Turn};
    use crate::config::Config;
    use crate::context::{EvictionPolicy, EvictionStrategy, Method};

    /// Every document the store holds reads into its type and writes back byte for byte.
    #[test]
    fn the_stores_documents_round_trip_through_their_types() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("tmp").join("record-round-trip");
        let _ = fs::remove_dir_all(&dir);
        let store = Store::new(&dir);
        let mut config = Config::default();
        let mut chat = Chat::new(None);
        let provider = Some(ProviderKey::all().next());
        chat.update_settings(&mut config, &SettingsPatch { connection_provider: provider, ..Default::default() })
            .unwrap();
        chat.register_turn(Turn::new(Message::Human(HumanMessage::new(&chat, "Hello there.".to_owned()))));
        let inputs = Inputs::freeze(&chat, &config).unwrap();
        let budget = Some(Budget::new(1300, 1024, 0));
        let mut snapshot = Snapshot::new(&chat, &config, inputs, budget, RequestType::Completion, None).unwrap();
        snapshot.plan.rejected = vec![EvictionRun::new(&[], EvictionPolicy::Budget, EvictionStrategy::Priority)];
        snapshot.measured_count = Some(Estimate::measured(42, Method::TokenCount));
        let message = ModelMessage::new(&chat);
        let id = message.id.clone();
        chat.register_turn(Turn::new(Message::Model(message)));
        persist_context_record(&store, &mut chat, &id, &snapshot).unwrap();
        let text = fs::read_to_string(store.record_file(&id)).unwrap();
        let record: ContextRecord = serde_json::from_str(&text).unwrap();
        assert_eq!(serde_json::to_string(&record).unwrap(), text);
        let blob = store.read_blob(&record.inputs_hash).unwrap().unwrap();
        let inputs: SerializationInputs = serde_json::from_str(&blob).unwrap();
        assert_eq!(serde_json::to_string(&inputs).unwrap(), blob);
        let lines = store.read_item_log_lines().unwrap();
        assert!(!lines.is_empty());
        for line in lines {
            let entry: ItemEntry = serde_json::from_str(&line).unwrap();
            let tuple = serde_json::to_string(&entry).unwrap();
            assert_eq!(make_item_log_line(item_log_line_seq(&line).unwrap(), &tuple), line);
        }
    }
}
