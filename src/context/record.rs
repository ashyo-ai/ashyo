use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::chat::{Chat, ItemRow, RECORD_VERSION, RecordRows, Records, Result, Timestamp, hash, hex};
use crate::config::{Protocol, ProviderKey};
use crate::prompt::{Candidate, CandidateKind, Inputs};

use super::{
    Budget, Estimate, EvictionRun, EvictionStrategy, LoreReport, Plan, RejectionKind, RequestType, Snapshot,
    TimedEffects,
};

#[derive(Serialize, Deserialize)]
struct ItemEntry {
    content_hash: String,
    #[serde(flatten)]
    item: Candidate,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    rewritten: bool,
}

#[derive(Serialize, Deserialize)]
struct ContextRecord {
    version: u64,
    snapshot_id: String,
    message_id: String,
    turn_id: String,
    time_created: Timestamp,
    request_type: RequestType,
    skipped_turn_id: Option<String>,
    provider: ProviderKey,
    protocol: Protocol,
    model: Option<String>,
    inputs_hash: String,
    count: Option<Estimate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    budget: Option<Budget>,
    #[serde(default, skip_serializing_if = "LoreReport::is_empty")]
    lore: LoreReport,
    preflight_passes: usize,
    overflow_retry: Option<String>,
    backend_count: Option<i64>,
    served_model: Option<String>,
    served_provider: Option<String>,
    rejected: Vec<EvictionRun>,
    items: Vec<(u64, u64)>,
}

impl ContextRecord {
    fn of(message_id: Uuid, turn_id: Uuid, snapshot: &Snapshot, inputs_hash: String) -> Self {
        let inputs = &snapshot.inputs;
        ContextRecord {
            version: RECORD_VERSION,
            snapshot_id: snapshot.id.clone(),
            message_id: message_id.to_string(),
            turn_id: turn_id.to_string(),
            time_created: snapshot.time_created,
            request_type: snapshot.request_type,
            skipped_turn_id: snapshot.skipped_turn_id.map(|id| id.to_string()),
            provider: inputs.provider,
            protocol: inputs.protocol,
            model: inputs.model.clone(),
            inputs_hash,
            count: snapshot.measured_count,
            budget: snapshot.budget,
            lore: snapshot.lore.clone(),
            preflight_passes: snapshot.preflight_passes,
            overflow_retry: snapshot.overflow_retry.clone(),
            backend_count: snapshot.backend_count,
            served_model: snapshot.served_model.clone(),
            served_provider: snapshot.served_provider.clone(),
            rejected: snapshot.plan.rejected.clone(),
            items: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextMarker {
    Reading(Uuid),
    Read(Uuid, Option<Uuid>),
}

fn evicts_history(rejected: &[EvictionRun]) -> bool {
    rejected.iter().any(|run| run.kind == RejectionKind::EvictedRange && run.strategy == EvictionStrategy::OldestFirst)
}

fn history_turn(parent_id: Option<&str>) -> Option<Uuid> {
    Uuid::try_parse(parent_id?).ok()
}

impl Snapshot {
    pub(crate) fn history_start(&self) -> Option<Uuid> {
        if !evicts_history(&self.plan.rejected) {
            return None;
        }
        let plan = &self.plan;
        let mut selected = plan.selected.iter().map(|&index| &plan.candidates[index]);
        history_turn(selected.find(|item| item.kind == CandidateKind::ChatMessage)?.parent_id.as_deref())
    }

    pub(crate) fn record_rows(&self, message_id: Uuid, turn_id: Uuid) -> RecordRows {
        let items = (self.plan.selected_items().into_iter())
            .map(|item| {
                let key = hash(&item.content);
                let rewritten = item.rewritten();
                let held = item.kind != CandidateKind::ChatMessage || rewritten;
                let entry = ItemEntry { content_hash: hex(&key), item, rewritten };
                ItemRow {
                    entry: serde_json::to_string(&entry).expect("an item entry encodes as JSON"),
                    held,
                    key,
                    content: entry.item.content,
                }
            })
            .collect();
        let inputs = serde_json::to_string(&self.inputs).expect("inputs encode as JSON");
        let inputs_key = hash(&inputs);
        let record = match serde_json::to_value(ContextRecord::of(message_id, turn_id, self, hex(&inputs_key))) {
            Ok(Value::Object(record)) => record,
            _ => unreachable!("a record encodes as an object"),
        };
        RecordRows { items, inputs, inputs_key, record }
    }
}

const UNAVAILABLE_CONTENT: &str = "[content unavailable]";

const DELETED_CONTENT: &str = "[content unavailable: message deleted]";

const SUPERSEDED_CONTENT: &str = "[content unavailable: superseded by a later edit]";

fn resolve_context_item_content(records: &Records, chat: &Chat, entry: &ItemEntry) -> Result<String> {
    if let Some(content) = records.text(&entry.content_hash)? {
        return Ok(content);
    }
    if entry.item.kind != CandidateKind::ChatMessage {
        return Ok(UNAVAILABLE_CONTENT.to_owned());
    }
    let message = entry.item.source_id.as_deref().and_then(|id| chat.find_message(Uuid::try_parse(id).ok()?).ok());
    Ok(match message {
        None => DELETED_CONTENT,
        Some(message) if message.content.hex() == entry.content_hash => UNAVAILABLE_CONTENT,
        Some(_) => SUPERSEDED_CONTENT,
    }
    .to_owned())
}

fn resolve_context_record_items(records: &Records, chat: &Chat, ranges: &[(u64, u64)]) -> Result<Vec<Candidate>> {
    let mut items = Vec::new();
    for &(from, to) in ranges {
        for (_, entry) in records.items(from, to)? {
            if let Ok(entry) = ItemEntry::deserialize(&entry) {
                let content = resolve_context_item_content(records, chat, &entry)?;
                items.push(Candidate { content, ..entry.item });
            }
        }
    }
    Ok(items)
}

pub(crate) fn decode_context_record(records: &Records, chat: &Chat, record: &Value) -> Result<Option<Snapshot>> {
    let Ok(record) = ContextRecord::deserialize(record) else {
        return Ok(None);
    };
    if record.version != RECORD_VERSION {
        return Ok(None);
    }
    let Some(blob) = records.text(&record.inputs_hash)? else {
        return Ok(None);
    };
    let Ok(inputs) = serde_json::from_str::<Inputs>(&blob) else {
        return Ok(None);
    };
    let items = resolve_context_record_items(records, chat, &record.items)?;
    Ok(Some(Snapshot {
        id: record.snapshot_id,
        plan: Plan { rejected: record.rejected, ..Plan::new(items) },
        inputs,
        budget: record.budget,
        lore: record.lore,
        measured_count: record.count,
        backend_count: record.backend_count,
        served_model: record.served_model,
        served_provider: record.served_provider,
        streamed_reasoning: false,
        preflight_passes: record.preflight_passes,
        overflow_retry: record.overflow_retry,
        resent: false,
        request_type: record.request_type,
        skipped_turn_id: record.skipped_turn_id.and_then(|id| Uuid::try_parse(&id).ok()),
        time_created: record.time_created,
    }))
}

#[derive(Deserialize)]
struct HistoryRecord {
    version: u64,
    rejected: Vec<EvictionRun>,
    items: Vec<(u64, u64)>,
}

pub(crate) fn read_history_start(records: &Records, record: &Value) -> Result<Option<Uuid>> {
    let Ok(HistoryRecord { version: RECORD_VERSION, rejected, items }) = HistoryRecord::deserialize(record) else {
        return Ok(None);
    };
    if !evicts_history(&rejected) {
        return Ok(None);
    }
    for (from, to) in items {
        for (_, entry) in records.items(from, to)? {
            if let Ok(ItemEntry { item, .. }) = ItemEntry::deserialize(&entry)
                && item.kind == CandidateKind::ChatMessage
            {
                return Ok(history_turn(item.parent_id.as_deref()));
            }
        }
    }
    Ok(None)
}

#[derive(Deserialize)]
struct LoreRecord {
    version: u64,
    #[serde(default)]
    lore: LoreReport,
}

fn recorded_timed_effects(record: &Value) -> TimedEffects {
    match LoreRecord::deserialize(record) {
        Ok(LoreRecord { version: RECORD_VERSION, lore }) => lore.timed,
        _ => TimedEffects::default(),
    }
}

pub fn read_timed_effects(records: Option<&Records>, chat: &Chat, skipped_turn: Option<Uuid>) -> Result<TimedEffects> {
    let mut recorded: Option<HashSet<Uuid>> = None;
    for turn in chat.path().into_iter().rev().filter(|turn| Some(turn.id) != skipped_turn) {
        let Some(message) = turn.active().filter(|message| message.reply.is_some()) else {
            continue;
        };
        let id = message.id;
        if let Some(snapshot) = chat.prompt_snapshots.get(&id) {
            return Ok(snapshot.lore.timed.clone());
        }
        let Some(records) = records else {
            continue;
        };
        for source in chat.unsaved.origins(id) {
            if recorded.as_ref().is_none_or(|recorded| recorded.contains(&source))
                && let Some(record) = records.record(source)?
            {
                return Ok(recorded_timed_effects(&record));
            }
        }
        if recorded.is_none() {
            recorded = Some(records.recorded_messages()?);
        }
    }
    Ok(TimedEffects::default())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;
    use crate::chat::{Message, SettingsPatch, Store, Turn};
    use crate::config::Config;
    use crate::context::{EvictionPolicy, EvictionStrategy, LoreRolls, Method, TimedEffect, Transcript};
    use crate::prompt::Macros;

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
        chat.register_turn(Turn::new(Message::human(&chat, &config, "Hello there.".to_owned())));
        let inputs = Inputs::freeze(&chat, &config).unwrap();
        let budget = Some(Budget::new(1300, 1024, 0));
        let transcript = Transcript::new(&chat, None, None);
        let macros = Macros::new(&inputs.persona, &inputs.character, &chat.id, transcript.messages());
        let framed = (&chat, &transcript, &macros);
        let rolls = LoreRolls::default();
        let mut snapshot =
            Snapshot::frame(framed, &config, inputs, budget, (RequestType::Completion, None), rolls, None).unwrap().0;
        snapshot.plan.rejected = vec![EvictionRun::new(&[], EvictionPolicy::Budget, EvictionStrategy::Priority)];
        snapshot.measured_count = Some(Estimate::measured(42, Method::TokenCount));
        let message = Message::model(&chat, &config);
        let id = message.id;
        chat.register_turn(Turn::new(message));
        chat.keep_snapshot(id, snapshot);
        let store = Store::new(dir.join("chat.db"));
        chat.save(&store).unwrap();
        let records = store.records().unwrap().unwrap();
        let text = records.record(id).unwrap().unwrap().to_string();
        let record: ContextRecord = serde_json::from_str(&text).unwrap();
        assert_eq!(serde_json::to_string(&record).unwrap(), text);
        let blob = records.text(&record.inputs_hash).unwrap().unwrap();
        let inputs: Inputs = serde_json::from_str(&blob).unwrap();
        assert_eq!(serde_json::to_string(&inputs).unwrap(), blob);
        let entries = records.items(0, u64::MAX >> 1).unwrap();
        assert!(!entries.is_empty());
        for (_, entry) in entries {
            let decoded = ItemEntry::deserialize(&entry).unwrap();
            assert_eq!(serde_json::to_value(&decoded).unwrap(), entry);
        }
    }

    #[test]
    fn the_nearest_recorded_reply_is_read_and_one_copied_since_the_last_save_reads_its_origin_s_record() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("tmp").join("record-timed-copy");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut config = Config::default();
        let mut chat = Chat::new(None);
        let provider = Some(ProviderKey::all().next());
        chat.update_settings(&mut config, &SettingsPatch { connection_provider: provider, ..Default::default() })
            .unwrap();
        chat.register_turn(Turn::new(Message::human(&chat, &config, "One.".to_owned())));
        let inputs = Inputs::freeze(&chat, &config).unwrap();
        let transcript = Transcript::new(&chat, None, None);
        let macros = Macros::new(&inputs.persona, &inputs.character, &chat.id, transcript.messages());
        let framed = (&chat, &transcript, &macros);
        let completion = RequestType::Completion;
        let mut snapshot =
            Snapshot::frame(framed, &config, inputs, None, (completion, None), LoreRolls::default(), None).unwrap().0;
        let sticky = TimedEffect { book: "World".to_owned(), uid: 0, start: 1, end: 5, protected: false };
        snapshot.lore.timed = TimedEffects { sticky: vec![sticky], cooldown: Vec::new() };
        let message = Message::model(&chat, &config);
        let reply = message.id;
        chat.register_turn(Turn::new(message));
        chat.keep_snapshot(reply, snapshot.clone());
        chat.register_turn(Turn::new(Message::human(&chat, &config, "Two.".to_owned())));
        chat.register_turn(Turn::new(Message::model(&chat, &config)));
        let store = Store::new(dir.join("chat.db"));
        chat.save(&store).unwrap();
        let mut chat = Chat::from_bundle(store.open().unwrap());
        let turn = chat.message_turn(reply).unwrap().id;
        chat.move_turns(&[turn], 0).unwrap();
        assert_ne!(chat.path()[0].alternates[0].id, reply, "a copy");
        let records = store.records().unwrap();
        let read = |chat: &Chat| read_timed_effects(records.as_ref(), chat, None).unwrap();
        assert_eq!(read(&chat), snapshot.lore.timed, "before its save");
        let commit = chat.take_commit(&store);
        assert_eq!(read(&chat), snapshot.lore.timed, "while its save is under way");
        let copy = chat.path()[0].alternates[0].id;
        chat.move_turns(&[chat.path()[0].id], 1).unwrap();
        let again = chat.path()[1].alternates[0].id;
        assert!(![reply, copy].contains(&again), "a copy of the copy");
        assert_eq!(read(&chat), snapshot.lore.timed, "and a copy of it made meanwhile");
        store.commit(&commit).unwrap();
        chat.land_commit(&commit);
        assert_eq!(read(&chat), snapshot.lore.timed, "once the first save landed");
        chat.save(&store).unwrap();
        assert_eq!(read(&chat), snapshot.lore.timed, "and once the second did");
    }
}
