use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::chat::{Chat, Database, Done, Result, Texts, Timestamp, hash, hex};
use crate::config::{ContextRow, ContextSection, PromptPostProcessing, Protocol, ProviderKey};
use crate::prompt::{Candidate, CandidateKind, Inputs, InstructValues, Lore, Role};

use super::{Budget, Estimate, EvictionRun, Plan, Provenance, RequestType, Snapshot, hash_context_content};

const CONTEXT_RECORD_VERSION: u64 = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RecordKind {
    ContextRecord,
    SerializationInputs,
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lore: Option<Lore>,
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
            lore: item.lore.clone(),
            estimate: item.estimate,
        }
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

#[derive(Serialize, Deserialize)]
struct RecordRow {
    section: ContextSection,
    #[serde(default)]
    prefix: String,
    #[serde(default)]
    enabled: bool,
}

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

pub(crate) fn write_context_record(
    connection: &Connection,
    texts: &mut Texts,
    message_id: &str,
    turn_id: &str,
    snapshot: &Snapshot,
) -> Done<i64> {
    let mut seqs = Vec::new();
    for item in snapshot.plan.selected_items() {
        let key = hash(&item.content);
        texts.put_hashed(connection, &item.content, key)?;
        let entry = ItemEntry::of(&item, hex(&key));
        seqs.push(item_seq(connection, &serde_json::to_string(&entry).expect("an item entry encodes as JSON"))?);
    }
    let inputs = serde_json::to_string(&SerializationInputs::of(&snapshot.inputs)).expect("inputs encode as JSON");
    let key = hash(&inputs);
    texts.put_hashed(connection, &inputs, key)?;
    let ranges = collapse_context_item_ranges(&seqs);
    let record = ContextRecord::of(message_id, turn_id, snapshot, hex(&key), ranges);
    let data = serde_json::to_string(&record).expect("a record encodes as JSON");
    connection.execute("INSERT INTO record (data) VALUES (?1)", [data])?;
    Ok(connection.last_insert_rowid())
}

const UNAVAILABLE_CONTENT: &str = "[content unavailable]";

const DELETED_CONTENT: &str = "[content unavailable: message deleted]";

const SUPERSEDED_CONTENT: &str = "[content unavailable: superseded by a later edit]";

fn resolve_context_item_content(database: &Database, chat: &Chat, entry: &ItemEntry) -> Result<String> {
    if let Some(content) = database.text(&entry.content_hash)? {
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

fn decode_context_item(database: &Database, chat: &Chat, entry: ItemEntry) -> Result<Candidate> {
    let content = resolve_context_item_content(database, chat, &entry)?;
    let collector = entry.provenance.collector;
    Ok(Candidate {
        source_id: entry.source_id,
        participant: entry.participant,
        parent_id: entry.parent_id,
        lore: entry.lore,
        estimate: entry.estimate,
        provenance: entry.provenance,
        ..Candidate::new(entry.kind, entry.role, content, entry.priority, collector)
    })
}

fn resolve_context_record_items(database: &Database, chat: &Chat, ranges: &[(u64, u64)]) -> Result<Vec<Candidate>> {
    let mut items = Vec::new();
    for &(from, to) in ranges {
        for (_, entry) in database.items(from, to)? {
            if let Ok(entry) = ItemEntry::deserialize(&entry) {
                items.push(decode_context_item(database, chat, entry)?);
            }
        }
    }
    Ok(items)
}

pub(crate) fn decode_context_record(database: &Database, chat: &Chat, record: &Value) -> Result<Option<Snapshot>> {
    let Ok(record) = ContextRecord::deserialize(record) else {
        return Ok(None);
    };
    if record.version != CONTEXT_RECORD_VERSION {
        return Ok(None);
    }
    let Some(blob) = database.text(&record.inputs_hash)? else {
        return Ok(None);
    };
    let inputs = serde_json::from_str::<SerializationInputs>(&blob).ok().and_then(SerializationInputs::into_inputs);
    let Some(inputs) = inputs else {
        return Ok(None);
    };
    let items = resolve_context_record_items(database, chat, &record.items)?;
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
    use crate::context::{EvictionPolicy, EvictionStrategy, Method, Transcript};

    #[test]
    fn the_stores_documents_round_trip_through_their_types() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("tmp").join("record-round-trip");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut config = Config::default();
        let mut chat = Chat::new(None);
        let provider = Some(ProviderKey::all().next());
        chat.update_settings(&mut config, &SettingsPatch { connection_provider: provider, ..Default::default() })
            .unwrap();
        chat.register_turn(Turn::new(Message::Human(HumanMessage::new(&chat, &config, "Hello there.".to_owned()))));
        let inputs = Inputs::freeze(&chat, &config).unwrap();
        let budget = Some(Budget::new(1300, 1024, 0));
        let transcript = Transcript::new(&chat, None, None);
        let mut snapshot =
            Snapshot::frame((&chat, &transcript), &config, inputs, budget, RequestType::Completion, None).unwrap();
        snapshot.plan.rejected = vec![EvictionRun::new(&[], EvictionPolicy::Budget, EvictionStrategy::Priority)];
        snapshot.measured_count = Some(Estimate::measured(42, Method::TokenCount));
        let message = ModelMessage::new(&chat, &config);
        let id = message.id.clone();
        chat.register_turn(Turn::new(Message::Model(message)));
        chat.keep_snapshot(&id, snapshot);
        let path = dir.join("chat.db");
        chat.save(&path).unwrap();
        let database = Database::open(&path).unwrap().unwrap();
        let connection = Connection::open(&path).unwrap();
        let text: String = connection.query_row("SELECT data FROM record", [], |row| row.get(0)).unwrap();
        let record: ContextRecord = serde_json::from_str(&text).unwrap();
        assert_eq!(serde_json::to_string(&record).unwrap(), text);
        assert_eq!(database.record(&id).unwrap(), Some(serde_json::from_str(&text).unwrap()));
        let blob = database.text(&record.inputs_hash).unwrap().unwrap();
        let inputs: SerializationInputs = serde_json::from_str(&blob).unwrap();
        assert_eq!(serde_json::to_string(&inputs).unwrap(), blob);
        let entries = database.items(0, u64::MAX >> 1).unwrap();
        assert!(!entries.is_empty());
        for (_, entry) in entries {
            let decoded = ItemEntry::deserialize(&entry).unwrap();
            assert_eq!(serde_json::to_value(&decoded).unwrap(), entry);
        }
    }
}
