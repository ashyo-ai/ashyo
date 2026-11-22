use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::chat::{Chat, ItemRow, Message, RECORD_VERSION, RecordRows, Records, Result, Timestamp, hash, hex};
use crate::config::GenerationType;
use crate::prompt::{Candidate, CandidateKind, Inputs};

use super::{Budget, Estimate, EvictionRun, EvictionStrategy, LoreReport, Plan, Snapshot, TimedEffects};

#[derive(Serialize, Deserialize)]
struct ItemEntry {
    content_hash: String,
    #[serde(flatten)]
    item: Candidate,
}

#[derive(Serialize, Deserialize)]
struct ContextRecord {
    version: u64,
    snapshot_id: String,
    message_id: String,
    time_created: Timestamp,
    request_type: GenerationType,
    skipped_turn_id: Option<String>,
    inputs_hash: String,
    count: Option<Estimate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    budget: Option<Budget>,
    #[serde(default, skip_serializing_if = "LoreReport::is_empty")]
    lore: LoreReport,
    overflow_retry: Option<String>,
    served_model: Option<String>,
    served_provider: Option<String>,
    rejected: Vec<EvictionRun>,
    items: Vec<(u64, u64)>,
}

impl ContextRecord {
    fn of(message_id: Uuid, snapshot: &Snapshot, inputs_hash: String) -> Self {
        ContextRecord {
            version: RECORD_VERSION,
            snapshot_id: snapshot.id.clone(),
            message_id: message_id.to_string(),
            time_created: snapshot.time_created,
            request_type: snapshot.request_type,
            skipped_turn_id: snapshot.skipped_turn_id.map(|id| id.to_string()),
            inputs_hash,
            count: snapshot.measured_count,
            budget: snapshot.budget,
            lore: snapshot.lore.clone(),
            overflow_retry: snapshot.overflow_retry.clone(),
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
    rejected.iter().any(|run| run.strategy == EvictionStrategy::OldestFirst)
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

    pub(crate) fn record_rows(&self, message_id: Uuid) -> RecordRows {
        let items = (self.plan.selected_items().into_iter())
            .map(|item| {
                let key = hash(&item.content);
                let held = item.kind != CandidateKind::ChatMessage;
                let entry = ItemEntry { content_hash: hex(&key), item };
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
        let Ok(Value::Object(record)) = serde_json::to_value(ContextRecord::of(message_id, self, hex(&inputs_key)))
        else {
            unreachable!("a record encodes as an object")
        };
        RecordRows { items, inputs, inputs_key, record }
    }
}

const UNAVAILABLE_CONTENT: &str = "[content unavailable]";

const DELETED_CONTENT: &str = "[content unavailable: message deleted]";

const SUPERSEDED_CONTENT: &str = "[content unavailable: superseded by a later edit]";

fn resolve_gone_content(entry: &ItemEntry, messages: &HashMap<Uuid, &Message>) -> &'static str {
    if entry.item.kind != CandidateKind::ChatMessage {
        return UNAVAILABLE_CONTENT;
    }
    match entry.item.source_id.as_deref().and_then(|id| messages.get(&Uuid::try_parse(id).ok()?)) {
        None => DELETED_CONTENT,
        Some(message) if message.content.hex() == entry.content_hash => UNAVAILABLE_CONTENT,
        Some(_) => SUPERSEDED_CONTENT,
    }
}

fn resolve_context_record_items(records: &Records, chat: &Chat, ranges: &[(u64, u64)]) -> Result<Vec<Candidate>> {
    let table = || chat.turns.iter().flat_map(|turn| &turn.alternates).map(|message| (message.id, message)).collect();
    let (mut messages, mut items) = (None, Vec::new());
    for &(from, to) in ranges {
        for (_, entry) in records.items(from, to)? {
            if let Ok(entry) = ItemEntry::deserialize(&entry) {
                let content = match records.text(&entry.content_hash)? {
                    Some(content) => content,
                    None => resolve_gone_content(&entry, messages.get_or_insert_with(table)).to_owned(),
                };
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
        served_model: record.served_model,
        served_provider: record.served_provider,
        streamed_reasoning: false,
        overflow_retry: record.overflow_retry,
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

pub fn read_timed_effects(records: Option<&Records>, chat: &Chat, skipped_turn: Option<Uuid>) -> Result<TimedEffects> {
    let mut recorded: Option<HashSet<Uuid>> = None;
    for turn in chat.turns.iter().rev().filter(|turn| Some(turn.id) != skipped_turn) {
        let message = turn.active();
        if message.reply.is_none() {
            continue;
        }
        let id = message.id;
        if let Some(snapshot) = chat.prompt_snapshots.get(&id) {
            return Ok(snapshot.lore.timed.clone());
        }
        let Some(records) = records else {
            continue;
        };
        if recorded.as_ref().is_none_or(|recorded| recorded.contains(&id))
            && let Some(record) = records.record(id)?
        {
            return Ok(match LoreRecord::deserialize(&record) {
                Ok(LoreRecord { version: RECORD_VERSION, lore }) => lore.timed,
                _ => TimedEffects::default(),
            });
        }
        if recorded.is_none() {
            recorded = Some(records.recorded_messages()?);
        }
    }
    Ok(TimedEffects::default())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::chat::tests::{committed, snapshot};
    use crate::chat::{Patch, SettingsPatch, Turn};
    use crate::config::{Config, ProviderKey};
    use crate::context::{LoreRolls, TimedEffect, Transcript};
    use crate::prompt::Macros;

    fn provided() -> (Config, Chat) {
        let mut config = Config::default();
        let mut chat = Chat::new(None);
        let provider = Patch::from(ProviderKey::all().next());
        chat.update_settings(&mut config, &SettingsPatch { connection_provider: provider, ..Default::default() })
            .unwrap();
        (config, chat)
    }

    #[test]
    fn a_recorded_reply_whose_text_is_gone_reads_unavailable_while_a_later_swipe_stands_over_it() {
        let (config, mut chat) = provided();
        chat.register_turn(Turn::new(Message::human(&chat, &config, "One.".to_owned())));
        let said = Turn::new(Message { content: Arc::new("Two.".to_owned().into()), ..Message::model(&chat, &config) });
        let (turn, said_id) = (said.id, said.active().id);
        chat.register_turn(said);
        chat.register_turn(Turn::new(Message::human(&chat, &config, "Three.".to_owned())));
        let prompt = snapshot(&chat, &config, GenerationType::Send);
        let reply = Message::model(&chat, &config);
        let id = reply.id;
        chat.register_turn(Turn::new(reply));
        chat.keep_snapshot(id, prompt);
        let (memory, store) = crate::support::scratch::stored();
        committed(&mut chat, &store);
        chat.append_message(turn, Message::model(&chat, &config)).unwrap();
        memory.connection("chat.db").execute("DELETE FROM text WHERE hash = unhex(?1)", [hex(&hash("Two."))]).unwrap();
        let records = store.records().unwrap().unwrap();
        let decoded = decode_context_record(&records, &chat, &records.record(id).unwrap().unwrap()).unwrap().unwrap();
        let item = decoded.plan.candidates.iter().find(|item| item.source_id == Some(said_id.to_string()));
        assert_eq!(item.unwrap().content, UNAVAILABLE_CONTENT);
    }

    #[test]
    fn the_nearest_recorded_reply_s_lore_periods_are_read_from_its_record() {
        let (config, mut chat) = provided();
        chat.register_turn(Turn::new(Message::human(&chat, &config, "One.".to_owned())));
        let inputs = Inputs::freeze(&chat, &config).unwrap();
        let transcript = Transcript::new(&chat, None, None);
        let macros = Macros::new(&inputs.persona, &inputs.character);
        let framed = (&chat, &transcript, &macros);
        let send = GenerationType::Send;
        let mut snapshot = Snapshot::frame(framed, &config, inputs, None, (send, None), LoreRolls::default()).unwrap();
        let sticky = TimedEffect { book: "World".to_owned(), uid: 0, start: 1, end: 5, protected: false };
        snapshot.lore.timed = TimedEffects { sticky: vec![sticky], cooldown: Vec::new() };
        let message = Message::model(&chat, &config);
        let reply = message.id;
        chat.register_turn(Turn::new(message));
        chat.keep_snapshot(reply, snapshot.clone());
        chat.register_turn(Turn::new(Message::human(&chat, &config, "Two.".to_owned())));
        chat.register_turn(Turn::new(Message::model(&chat, &config)));
        let store = crate::support::scratch::store();
        committed(&mut chat, &store);
        let chat = Chat::from_bundle(store.open().unwrap());
        let records = store.records().unwrap();
        assert_eq!(read_timed_effects(records.as_ref(), &chat, None).unwrap(), snapshot.lore.timed);
    }
}
