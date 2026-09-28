use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ashyo::chat::{Chat, Message, ModelMessage, SettingsPatch, Turn};
use ashyo::config::{Config, Kind, ProviderKey};
use ashyo::context::{
    Budget, Estimator, EvictionPolicy, EvictionStrategy, ItemIndex, Method, ProviderCounts,
    RequestType, Snapshot, Store, hash_context_content, index_context_item_log,
    persist_context_record, read_message_itemization, sweep_chat_context_records,
    sweep_chat_context_store,
};
use ashyo::prompt::Inputs;
use ashyo::provider::encode_request;
use ashyo::tokenizer::{ModelSlugs, Vocabularies, shipped_tokenizers_dir};
use serde_json::{Map, Value, json};

const UNICODE_CONTENT: &str = "A naïve café — with an émoji 😀.\nSecond line.";

const NO_GRACE: Duration = Duration::ZERO;

/// A fresh chat directory under a scratch root, and its store.
fn scratch(name: &str) -> (PathBuf, Store) {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("context-records")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    let store = Store::new(&dir);
    (dir, store)
}

fn map(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

/// The shipped config with the default context template rendering only the system prompt.
fn config() -> Config {
    let mut config = Config::default();
    config
        .update_item(
            Kind::ContextTemplate,
            "Default",
            &map(json!({"rows": [{"section": "system_prompt"}], "trim_spaces": false})),
        )
        .unwrap();
    config
}

/// Set `values` on the default instruct template.
fn stage_instruct(config: &mut Config, values: Value) {
    config
        .update_item(Kind::InstructTemplate, "Raw role labels", &map(values))
        .unwrap();
}

/// A koboldcpp chat with the system prompt overridden to `system_prompt`.
fn chat(config: &mut Config, system_prompt: &str) -> Chat {
    let mut chat = Chat::new(None);
    let patch = SettingsPatch {
        connection_provider: Some(Some(ProviderKey::Koboldcpp)),
        system_prompt: Some(Some(system_prompt.to_owned())),
        ..Default::default()
    };
    chat.update_settings(config, &patch).unwrap();
    chat
}

/// Add a turn of one user message holding `content`; the message's id.
fn add_user_turn(chat: &mut Chat, content: &str) -> String {
    let message = ashyo::chat::HumanMessage::new(chat, content.to_owned());
    let id = message.id.clone();
    chat.register_turn(Turn::new(Message::Human(message)));
    id
}

/// A provider counting nothing itself.
struct NoCounts;

impl ProviderCounts for NoCounts {}

/// A snapshot of `chat` frozen, estimated, and planned as a generation does.
fn freeze(
    chat: &Chat,
    config: &Config,
    request_type: RequestType,
    skipped_turn: Option<&str>,
) -> Snapshot {
    let inputs = Inputs::freeze(chat, config).unwrap();
    let mut snapshot =
        Snapshot::new(chat, config, inputs, None, request_type, skipped_turn).unwrap();
    let vocabularies = Vocabularies::new(shipped_tokenizers_dir());
    let estimator = Estimator {
        provider: &NoCounts,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    estimator.estimate_prompt_snapshot(&mut snapshot);
    estimator
        .plan_prompt_snapshot(&mut snapshot, false)
        .unwrap();
    snapshot
}

fn model_message(chat: &Chat, content: &str) -> ModelMessage {
    let mut message = ModelMessage::new(chat);
    message.content = content.to_owned();
    message
}

/// Generate a reply holding `content` in a new turn and record it; the reply's id.
fn generate(store: &Store, config: &Config, chat: &mut Chat, content: &str) -> String {
    let snapshot = freeze(chat, config, RequestType::Completion, None);
    let message = model_message(chat, content);
    let id = message.id.clone();
    chat.register_turn(Turn::new(Message::Model(message)));
    persist_context_record(store, chat, &id, &snapshot).unwrap();
    id
}

/// Generate another alternate of the last turn holding `content` and record it; its id.
fn generate_swipe(store: &Store, config: &Config, chat: &mut Chat, content: &str) -> String {
    let turn_id = chat.tail_turn().unwrap().id.clone();
    let snapshot = freeze(chat, config, RequestType::CompletionSwipe, Some(&turn_id));
    let message = model_message(chat, content);
    let id = message.id.clone();
    chat.append_message(&turn_id, Message::Model(message))
        .unwrap();
    persist_context_record(store, chat, &id, &snapshot).unwrap();
    id
}

fn read_record(store: &Store, message_id: &str) -> Value {
    store.read_record(message_id).unwrap().unwrap()
}

fn record_ranges(record: &Value) -> Vec<(u64, u64)> {
    record["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|range| (range[0].as_u64().unwrap(), range[1].as_u64().unwrap()))
        .collect()
}

fn log_seqs(store: &Store) -> Vec<u64> {
    store
        .read_item_log()
        .unwrap()
        .iter()
        .map(|entry| entry["seq"].as_u64().unwrap())
        .collect()
}

fn count_log_entries(store: &Store) -> usize {
    store.read_item_log().unwrap().len()
}

fn log_lines(store: &Store) -> Vec<String> {
    fs::read_to_string(store.item_log_file())
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The item log entries `record` references, in order.
fn record_items(store: &Store, record: &Value) -> Vec<Value> {
    let entries = store.read_item_log().unwrap();
    record_ranges(record)
        .into_iter()
        .flat_map(|(from, to)| from..=to)
        .map(|seq| {
            entries
                .iter()
                .find(|entry| entry["seq"] == seq)
                .unwrap()
                .clone()
        })
        .collect()
}

fn record_item_field(store: &Store, record: &Value, key: &str) -> Vec<Value> {
    record_items(store, record)
        .iter()
        .map(|item| item[key].clone())
        .collect()
}

/// Rewrite each item log entry as `rewrite` changes it.
fn rewrite_item_log(store: &Store, rewrite: impl Fn(&mut Map<String, Value>)) {
    let text: String = store
        .read_item_log()
        .unwrap()
        .into_iter()
        .map(|mut entry| {
            rewrite(entry.as_object_mut().unwrap());
            format!("{entry}\n")
        })
        .collect();
    fs::write(store.item_log_file(), text).unwrap();
}

fn count_blobs(store: &Store) -> usize {
    store.list_blob_hashes().unwrap().len()
}

fn count_records(store: &Store) -> usize {
    store.list_record_ids().unwrap().len()
}

fn record_ids(store: &Store) -> Vec<String> {
    let mut ids = store.list_record_ids().unwrap();
    ids.sort();
    ids
}

fn sorted(mut ids: Vec<&str>) -> Vec<String> {
    ids.sort();
    ids.into_iter().map(str::to_owned).collect()
}

fn find_content_blob(store: &Store, content: &str) -> Option<String> {
    store.read_blob(&hash_context_content(content)).unwrap()
}

fn format_log_entry_line(seq: u64, hash: &str) -> String {
    format!("{{\"seq\":{seq},\"kind\":\"chat_message\",\"content_hash\":\"{hash}\"}}")
}

fn write_raw(file: &Path, text: &str) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}

fn write_temp_file(dir: &Path, name: &str) {
    write_raw(&dir.join(format!("{name}.tmp")), "half-written\n");
}

fn write_torn_log_line(store: &Store, seq: u64) {
    write_raw(
        &store.item_log_file(),
        &format!("{{\"seq\":{seq},\"kind\":\"chat_mes"),
    );
}

fn list_temp_files(store: &Store) -> Vec<PathBuf> {
    fn collect(dir: &Path, files: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                collect(&path, files);
            } else if path.extension().is_some_and(|extension| extension == "tmp") {
                files.push(path);
            }
        }
    }
    let mut files = Vec::new();
    collect(store.dir(), &mut files);
    files
}

fn delete_message(chat: &mut Chat, id: &str) {
    chat.delete_message(id).unwrap();
}

// The store.

#[test]
fn store_hash_known_vectors() {
    assert_eq!(
        hash_context_content(""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        hash_context_content("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn store_blob_round_trip() {
    let (_, store) = scratch("blob-round-trip");
    let hash = store.write_blob(UNICODE_CONTENT).unwrap();
    assert_eq!(hash.len(), 64);
    assert_eq!(hash, hash_context_content(UNICODE_CONTENT));
    assert_eq!(store.read_blob(&hash).unwrap().unwrap(), UNICODE_CONTENT);
    assert_eq!(
        fs::metadata(store.blob_file(&hash)).unwrap().len(),
        UNICODE_CONTENT.len() as u64
    );
    assert_eq!(store.read_blob(&"a".repeat(64)).unwrap(), None);
}

#[test]
fn store_blob_write_if_absent() {
    let (_, store) = scratch("blob-write-if-absent");
    let hash = store.write_blob(UNICODE_CONTENT).unwrap();
    fs::write(store.blob_file(&hash), "SENTINEL").unwrap();
    assert_eq!(store.write_blob(UNICODE_CONTENT).unwrap(), hash);
    assert_eq!(store.read_blob(&hash).unwrap().unwrap(), "SENTINEL");
    assert_eq!(store.list_blob_hashes().unwrap().len(), 1);
}

#[test]
fn store_blob_list_excludes_temp_files() {
    let (_, store) = scratch("blob-list");
    let first = store.write_blob(UNICODE_CONTENT).unwrap();
    let second = store.write_blob("Another item entirely.").unwrap();
    write_temp_file(&store.blobs_dir(), "stray");
    let mut hashes = store.list_blob_hashes().unwrap();
    hashes.sort();
    assert_eq!(hashes, sorted(vec![&first, &second]));
}

#[test]
fn store_blob_delete() {
    let (_, store) = scratch("blob-delete");
    let kept = store.write_blob(UNICODE_CONTENT).unwrap();
    let doomed = store.write_blob("Another item entirely.").unwrap();
    store.delete_blob(&doomed).unwrap();
    assert_eq!(store.read_blob(&doomed).unwrap(), None);
    assert_eq!(store.list_blob_hashes().unwrap(), [kept]);
}

#[test]
fn store_record_round_trip() {
    let (_, store) = scratch("record-round-trip");
    let record_id = "00000000-0000-4000-8000-0000000000aa";
    let hash = hash_context_content(UNICODE_CONTENT);
    let data =
        format!("{{\"version\":0,\"message_id\":\"{record_id}\",\"inputs_hash\":\"{hash}\"}}");
    store.write_record(record_id, &data).unwrap();
    let record = read_record(&store, record_id);
    assert_eq!(record["version"], 0);
    assert_eq!(record["message_id"], record_id);
    assert_eq!(record["inputs_hash"], hash.as_str());
    assert_eq!(store.list_record_ids().unwrap(), [record_id]);
}

#[test]
fn store_record_tolerates_truncation() {
    let (_, store) = scratch("record-truncation");
    let record_id = "00000000-0000-4000-8000-0000000000bb";
    write_raw(
        &store.record_file(record_id),
        "{\"version\":0,\"message_id\":\"00000000",
    );
    assert_eq!(store.read_record(record_id).unwrap(), None);
    assert_eq!(store.list_record_ids().unwrap(), [record_id]);
}

#[test]
fn store_record_delete() {
    let (_, store) = scratch("record-delete");
    let record_id = "00000000-0000-4000-8000-0000000000aa";
    store.write_record(record_id, "{\"version\":0}").unwrap();
    store.delete_record(record_id).unwrap();
    assert_eq!(store.read_record(record_id).unwrap(), None);
    assert!(store.list_record_ids().unwrap().is_empty());
}

#[test]
fn store_record_rejects_empty_data() {
    let (_, store) = scratch("record-empty");
    let error = store
        .write_record("00000000-0000-4000-8000-0000000000aa", "")
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Context record data for message \"00000000-0000-4000-8000-0000000000aa\" is empty."
    );
    assert!(!store.dir().exists());
}

#[test]
fn store_log_rejects_empty_lines() {
    let (_, store) = scratch("log-empty");
    assert!(
        store
            .append_item_log(&[format_log_entry_line(1, "h"), String::new()])
            .is_err()
    );
    assert!(!store.item_log_file().exists());
}

#[test]
fn store_log_append_preserves_order() {
    let (_, store) = scratch("log-order");
    let hash = store.write_blob(UNICODE_CONTENT).unwrap();
    store
        .append_item_log(&[
            format_log_entry_line(1, &hash),
            format_log_entry_line(2, &hash),
        ])
        .unwrap();
    store
        .append_item_log(&[format_log_entry_line(3, &hash)])
        .unwrap();
    assert_eq!(log_seqs(&store), [1, 2, 3]);
}

#[test]
fn store_log_skips_torn_tail() {
    let (_, store) = scratch("log-torn");
    let hash = store.write_blob(UNICODE_CONTENT).unwrap();
    store
        .append_item_log(&[
            format_log_entry_line(1, &hash),
            format_log_entry_line(2, &hash),
            format_log_entry_line(3, &hash),
        ])
        .unwrap();
    write_torn_log_line(&store, 4);
    assert_eq!(log_lines(&store).len(), 4);
    assert_eq!(log_seqs(&store), [1, 2, 3]);
}

#[test]
fn store_log_append_after_a_torn_tail_keeps_the_new_lines() {
    let (_, store) = scratch("log-append-after-torn");
    let hash = store.write_blob(UNICODE_CONTENT).unwrap();
    store
        .append_item_log(&[format_log_entry_line(1, &hash)])
        .unwrap();
    write_torn_log_line(&store, 2);
    store
        .append_item_log(&[format_log_entry_line(2, &hash)])
        .unwrap();
    assert_eq!(log_lines(&store).len(), 3);
    assert_eq!(log_seqs(&store), [1, 2]);
}

#[test]
fn store_log_compaction_preserves_seqs() {
    let (_, store) = scratch("log-compaction");
    let hash = store.write_blob(UNICODE_CONTENT).unwrap();
    store
        .append_item_log(&[
            format_log_entry_line(1, &hash),
            format_log_entry_line(2, &hash),
            format_log_entry_line(3, &hash),
        ])
        .unwrap();
    write_torn_log_line(&store, 4);
    let kept = store
        .compact_item_log(|entry| [1, 3].contains(&entry["seq"].as_u64().unwrap()))
        .unwrap();
    assert_eq!(kept, 2);
    assert_eq!(log_seqs(&store), [1, 3]);
    assert_eq!(log_lines(&store)[1], format_log_entry_line(3, &hash));
    store
        .append_item_log(&[format_log_entry_line(4, &hash)])
        .unwrap();
    assert_eq!(log_seqs(&store), [1, 3, 4]);
}

#[test]
fn store_sweep_respects_grace() {
    let (_, store) = scratch("sweep-grace");
    write_temp_file(&store.records_dir(), "orphan");
    assert_eq!(
        store
            .sweep_temp_files(ashyo::context::CONTEXT_SWEEP_GRACE)
            .unwrap(),
        0
    );
    assert_eq!(list_temp_files(&store).len(), 1);
}

#[test]
fn store_sweep_collects_stale_temps() {
    let (_, store) = scratch("sweep-stale");
    let hash = store.write_blob(UNICODE_CONTENT).unwrap();
    store
        .append_item_log(&[format_log_entry_line(1, &hash)])
        .unwrap();
    write_temp_file(&store.records_dir(), "orphan");
    write_temp_file(&store.blobs_dir(), "stray");
    assert_eq!(store.sweep_temp_files(NO_GRACE).unwrap(), 2);
    assert!(list_temp_files(&store).is_empty());
    assert_eq!(store.list_blob_hashes().unwrap(), [hash]);
    assert_eq!(log_seqs(&store), [1]);
}

#[test]
fn store_absent_reads_empty() {
    let (dir, store) = scratch("absent");
    assert!(store.read_item_log().unwrap().is_empty());
    assert!(store.list_blob_hashes().unwrap().is_empty());
    assert!(store.list_record_ids().unwrap().is_empty());
    assert_eq!(
        store
            .read_record("00000000-0000-4000-8000-0000000000aa")
            .unwrap(),
        None
    );
    assert_eq!(store.read_blob(&hash_context_content("")).unwrap(), None);
    assert_eq!(store.sweep_temp_files(NO_GRACE).unwrap(), 0);
    assert_eq!(store.compact_item_log(|_| true).unwrap(), 0);
    assert!(!dir.exists());
}

// Records.

#[test]
fn record_send_first_generation() {
    let (_, store) = scratch("record-first");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    let user = add_user_turn(&mut chat, "Hello there.");
    let message = generate(&store, &config, &mut chat, "Well met, traveler.");
    let record = read_record(&store, &message);
    assert_eq!(record["kind"], "context_record");
    assert_eq!(record["version"], 0);
    assert_eq!(record["message_id"], message.as_str());
    assert_eq!(record["turn_id"], chat.tail_turn().unwrap().id.as_str());
    assert_eq!(record["provider"], "koboldcpp");
    assert_eq!(record["protocol"], "text_completions");
    assert_eq!(record["request_type"], "completion");
    assert_eq!(record["skipped_turn_id"], Value::Null);
    assert_eq!(record_ranges(&record), [(1, 2)]);
    assert_eq!(count_log_entries(&store), 2);
    assert_eq!(
        record_item_field(&store, &record, "kind"),
        ["system_prompt", "chat_message"]
    );
    assert_eq!(
        record_item_field(&store, &record, "source_id"),
        [chat.id.as_str(), user.as_str()]
    );
    assert_eq!(count_blobs(&store), 3);
    let item = &record_items(&store, &record)[1];
    assert_eq!(
        store
            .read_blob(item["content_hash"].as_str().unwrap())
            .unwrap()
            .unwrap(),
        "Hello there."
    );
    assert!(item["estimate"]["value"].as_i64().unwrap() > 0);
    assert_eq!(item["estimate"]["method"], "byte_classes");
}

#[test]
fn record_writes_the_snapshot_and_its_frozen_inputs() {
    let (_, store) = scratch("record-snapshot");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let mut snapshot = freeze(&chat, &config, RequestType::Completion, None);
    snapshot.backend_count = Some(42);
    snapshot.served_model = Some("served".to_owned());
    snapshot.overflow_retry = Some("The prompt is too long.".to_owned());
    let message = model_message(&chat, "Well met.");
    let id = message.id.clone();
    chat.register_turn(Turn::new(Message::Model(message)));
    persist_context_record(&store, &mut chat, &id, &snapshot).unwrap();
    let record = read_record(&store, &id);
    assert_eq!(record["snapshot_id"], snapshot.id.as_str());
    assert_eq!(
        record["time_created"],
        snapshot.time_created.to_string().as_str()
    );
    assert_eq!(record["backend_count"], 42);
    assert_eq!(record["served_model"], "served");
    assert_eq!(record["served_provider"], Value::Null);
    assert_eq!(record["overflow_retry"], "The prompt is too long.");
    assert_eq!(record["preflight_passes"], 0);
    assert_eq!(record["count"], Value::Null);
    assert!(record.get("budget").is_none());
    assert_eq!(record["rejected"], json!([]));
    let inputs: Value = serde_json::from_str(
        &store
            .read_blob(record["inputs_hash"].as_str().unwrap())
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(inputs["kind"], "serialization_inputs");
    assert_eq!(inputs["version"], 0);
    assert_eq!(inputs["provider_key"], "koboldcpp");
    assert_eq!(inputs["instruct_template_name"], "Raw role labels");
    assert_eq!(inputs["persona_name"], "User");
    assert_eq!(inputs["character_name"], "Assistant");
    assert_eq!(
        inputs["context_rows"],
        json!([{"section": "system_prompt", "prefix": "", "enabled": true}])
    );
    let instruct = snapshot.inputs.instruct.as_ref().unwrap();
    assert_eq!(inputs["instruct_values"].as_object().unwrap().len(), 16);
    assert_eq!(
        inputs["instruct_values"]["user_prefix"],
        instruct.user_prefix.as_str()
    );
}

/// A chat of six long user turns over a 1300-token context, and the record of a model message
/// generated from its planned snapshot, which evicted a run.
fn generate_with_evictions(store: &Store) -> (Chat, String, Snapshot) {
    let mut config = config();
    let mut chat = chat(&mut config, "Be brief.");
    for index in 0..6 {
        add_user_turn(
            &mut chat,
            &format!("Message {index} {}", "word ".repeat(40)),
        );
    }
    chat.set_setting(&config, Kind::Connection, "context_size", &json!(1300))
        .unwrap();
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    let budget = ashyo::context::freeze_context_budget(
        &chat,
        &config,
        &inputs,
        &ashyo::context::ParityDeltas::default(),
    )
    .unwrap();
    let mut snapshot = Snapshot::new(
        &chat,
        &config,
        inputs,
        budget,
        RequestType::Completion,
        None,
    )
    .unwrap();
    let vocabularies = Vocabularies::new(shipped_tokenizers_dir());
    let estimator = Estimator {
        provider: &NoCounts,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    estimator.estimate_prompt_snapshot(&mut snapshot);
    estimator
        .plan_prompt_snapshot(&mut snapshot, false)
        .unwrap();
    let message = model_message(&chat, "Done.");
    let id = message.id.clone();
    chat.register_turn(Turn::new(Message::Model(message)));
    persist_context_record(store, &mut chat, &id, &snapshot).unwrap();
    (chat, id, snapshot)
}

/// Rewrite the record of the message with `message_id` as `rewrite` changes it.
fn rewrite_record(store: &Store, message_id: &str, rewrite: impl Fn(&mut Map<String, Value>)) {
    let mut record = read_record(store, message_id);
    rewrite(record.as_object_mut().unwrap());
    store.write_record(message_id, &record.to_string()).unwrap();
}

#[test]
fn record_writes_the_budget_and_evictions() {
    let (_, store) = scratch("record-budget");
    let (chat, id, snapshot) = generate_with_evictions(&store);
    let run = snapshot.plan.rejected[0].clone();
    assert_eq!(run.policy, EvictionPolicy::Budget);
    assert_eq!(run.strategy, EvictionStrategy::OldestFirst);
    let record = read_record(&store, &id);
    let budget = snapshot.budget.unwrap();
    assert_eq!(
        record["budget"],
        json!({
            "context_size": 1300,
            "generation_reserve": budget.generation_reserve,
            "margin": budget.margin,
            "effective": budget.effective,
        })
    );
    assert_eq!(
        record["rejected"].to_string(),
        json!([{
            "kind": "evicted_range",
            "first_source_id": run.first_source_id,
            "last_source_id": run.last_source_id,
            "count": run.count,
            "estimate_sum": run.estimate_sum,
            "policy": "budget",
            "strategy": "oldest_first",
        }])
        .to_string()
    );
    assert_eq!(
        record_items(&store, &record).len(),
        snapshot.plan.selected.len()
    );
    let payload = itemize(&store, &chat, &id);
    assert_eq!(payload["status"], "recorded");
    assert_eq!(
        payload["rejected"].to_string(),
        json!([{
            "kind": "evicted_range",
            "kind_label": "Evicted messages",
            "first_source_id": run.first_source_id,
            "last_source_id": run.last_source_id,
            "count": run.count,
            "estimate_sum": run.estimate_sum,
            "policy": "budget",
            "policy_label": "Evicted oldest-first to fit the context budget.",
            "strategy": "oldest_first",
        }])
        .to_string()
    );
    assert_eq!(payload["preflight_passes"], snapshot.preflight_passes);
}

#[test]
fn a_recorded_eviction_reads_back_its_policy_and_strategy() {
    let (_, store) = scratch("record-eviction-read-back");
    let (chat, id, _) = generate_with_evictions(&store);
    rewrite_record(&store, &id, |record| {
        let row = &mut record["rejected"][0];
        row["strategy"] = json!("priority");
    });
    let payload = itemize(&store, &chat, &id);
    let row = &payload["rejected"][0];
    assert_eq!(row["policy"], "budget");
    assert_eq!(row["strategy"], "priority");
    assert_eq!(
        row["policy_label"],
        "Evicted by priority to fit the context budget."
    );
}

#[test]
fn a_recorded_eviction_missing_its_kind_policy_or_strategy_reads_back_the_default() {
    for key in ["kind", "policy", "strategy"] {
        let (_, store) = scratch(&format!("record-eviction-missing-{key}"));
        let (chat, id, snapshot) = generate_with_evictions(&store);
        rewrite_record(&store, &id, |record| {
            record["rejected"][0].as_object_mut().unwrap().remove(key);
        });
        let payload = itemize(&store, &chat, &id);
        let row = &payload["rejected"][0];
        assert_eq!(payload["status"], "recorded", "{key}");
        assert_eq!(row["kind"], "evicted_range", "{key}");
        assert_eq!(row["kind_label"], "Evicted messages", "{key}");
        assert_eq!(row["policy"], "budget", "{key}");
        assert_eq!(row["strategy"], "oldest_first", "{key}");
        assert_eq!(row["count"], snapshot.plan.rejected[0].count, "{key}");
    }
}

#[test]
fn record_send_overlapping_window_appends_only_new() {
    let (_, store) = scratch("record-overlap");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let first = generate(&store, &config, &mut chat, "Well met, traveler.");
    add_user_turn(&mut chat, "Tell me a story.");
    let second = generate(&store, &config, &mut chat, "Once upon a time.");
    let record_1 = read_record(&store, &first);
    let record_2 = read_record(&store, &second);
    assert_eq!(count_log_entries(&store), 4);
    assert_eq!(record_ranges(&record_2), [(1, 4)]);
    assert_eq!(record_1["inputs_hash"], record_2["inputs_hash"]);
    assert_eq!(count_blobs(&store), 5);
}

#[test]
fn record_swipe_skips_its_own_turn() {
    let (_, store) = scratch("record-swipe");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    generate(&store, &config, &mut chat, "Well met, traveler.");
    add_user_turn(&mut chat, "Tell me a story.");
    generate(&store, &config, &mut chat, "Once upon a time.");
    let skipped = chat.tail_turn().unwrap().clone();
    let message = generate_swipe(&store, &config, &mut chat, "In a land far away.");
    let record = read_record(&store, &message);
    assert_eq!(record["request_type"], "completion_swipe");
    assert_eq!(record["skipped_turn_id"], skipped.id.as_str());
    assert_eq!(record["turn_id"], skipped.id.as_str());
    assert!(
        !record_item_field(&store, &record, "source_id")
            .contains(&json!(skipped.alternates[0].id()))
    );
    assert_eq!(count_log_entries(&store), 4);
}

#[test]
fn record_settings_change_forks_affected_items() {
    let (_, store) = scratch("record-settings-change");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let first = generate(&store, &config, &mut chat, "Well met, traveler.");
    add_user_turn(&mut chat, "Tell me a story.");
    let second = generate(&store, &config, &mut chat, "Once upon a time.");
    generate_swipe(&store, &config, &mut chat, "In a land far away.");
    stage_instruct(&mut config, json!({"user_prefix": "### User\n"}));
    let fourth = generate(&store, &config, &mut chat, "The end.");
    let record = read_record(&store, &fourth);
    let tail = &chat.turns[3];
    assert_eq!(count_log_entries(&store), 7);
    assert_eq!(record_ranges(&record), [(1, 1), (5, 5), (3, 3), (6, 7)]);
    assert_ne!(
        record["inputs_hash"],
        read_record(&store, &second)["inputs_hash"]
    );
    assert_eq!(
        record_item_field(&store, &record, "source_id"),
        [
            chat.id.as_str(),
            chat.turns[0].alternates[0].id(),
            chat.turns[1].alternates[0].id(),
            chat.turns[2].alternates[0].id(),
            tail.active().unwrap().id(),
        ]
    );
    assert_eq!(record_ranges(&read_record(&store, &first)), [(1, 2)]);
}

#[test]
fn record_index_cached_matches_full_scan() {
    let (_, store) = scratch("record-index-cached");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    generate(&store, &config, &mut chat, "Well met, traveler.");
    assert_eq!(chat.context_item_index, None);
    chat.context_item_index = Some(index_context_item_log(&store).unwrap());
    add_user_turn(&mut chat, "Tell me a story.");
    let second = generate(&store, &config, &mut chat, "Once upon a time.");
    assert_eq!(count_log_entries(&store), 4);
    assert_eq!(record_ranges(&read_record(&store, &second)), [(1, 4)]);
    let cached = chat.context_item_index.unwrap();
    assert_eq!(cached, index_context_item_log(&store).unwrap());
    assert_eq!(cached.next_seq, 5);
}

#[test]
fn record_index_swipe_dedups_against_cache() {
    let (_, store) = scratch("record-index-swipe");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    chat.context_item_index = Some(ItemIndex::default());
    add_user_turn(&mut chat, "Hello there.");
    generate(&store, &config, &mut chat, "Well met, traveler.");
    let message = generate_swipe(&store, &config, &mut chat, "In a land far away.");
    assert_eq!(count_log_entries(&store), 2);
    assert_eq!(record_ranges(&read_record(&store, &message)), [(1, 2)]);
    assert_eq!(chat.context_item_index.unwrap().next_seq, 3);
}

#[test]
fn record_index_fallback_resumes_without_cache() {
    let (_, store) = scratch("record-index-fallback");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    chat.context_item_index = Some(ItemIndex::default());
    add_user_turn(&mut chat, "Hello there.");
    generate(&store, &config, &mut chat, "Well met, traveler.");
    chat.context_item_index = None;
    add_user_turn(&mut chat, "Tell me a story.");
    let second = generate(&store, &config, &mut chat, "Once upon a time.");
    assert_eq!(chat.context_item_index, None);
    assert_eq!(count_log_entries(&store), 4);
    assert_eq!(record_ranges(&read_record(&store, &second)), [(1, 4)]);
}

#[test]
fn record_of_a_message_in_no_turn_writes_nothing() {
    let (_, store) = scratch("record-no-turn");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let snapshot = freeze(&chat, &config, RequestType::Completion, None);
    persist_context_record(&store, &mut chat, "nowhere", &snapshot).unwrap();
    assert!(!store.dir().exists());
}

// Sweeping.

#[test]
fn gc_record_collects_deleted_messages() {
    let (_, store) = scratch("gc-records");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let first = generate(&store, &config, &mut chat, "Well met, traveler.");
    add_user_turn(&mut chat, "Tell me a story.");
    let second = generate(&store, &config, &mut chat, "Once upon a time.");
    add_user_turn(&mut chat, "And then?");
    let third = generate(&store, &config, &mut chat, "The dragon woke.");
    assert_eq!(log_seqs(&store), [1, 2, 3, 4, 5, 6]);
    assert_eq!(count_blobs(&store), 7);
    assert_eq!(count_records(&store), 3);
    assert_eq!(find_content_blob(&store, "The dragon woke."), None);
    delete_message(&mut chat, &second);
    assert_eq!(sweep_chat_context_records(&store, &chat).unwrap(), 1);
    assert_eq!(record_ids(&store), sorted(vec![&first, &third]));
    assert_eq!(sweep_chat_context_records(&store, &chat).unwrap(), 0);
}

#[test]
fn gc_blob_scrubs_deleted_message_content() {
    let (_, store) = scratch("gc-deleted-content");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    generate(&store, &config, &mut chat, "Well met, traveler.");
    add_user_turn(&mut chat, "Tell me a story.");
    let second = generate(&store, &config, &mut chat, "Once upon a time.");
    add_user_turn(&mut chat, "And then?");
    let third = generate(&store, &config, &mut chat, "The dragon woke.");
    delete_message(&mut chat, &second);
    sweep_chat_context_store(&store, &mut chat, NO_GRACE).unwrap();
    assert_eq!(count_blobs(&store), 6);
    assert_eq!(find_content_blob(&store, "Once upon a time."), None);
    assert_eq!(log_seqs(&store), [1, 2, 3, 4, 5, 6]);
    assert_eq!(record_ranges(&read_record(&store, &third)), [(1, 6)]);
    assert_eq!(
        itemized_contents(&store, &chat, &third),
        [
            "You are a concise storyteller.",
            "Hello there.",
            "Well met, traveler.",
            "Tell me a story.",
            "[content unavailable: message deleted]",
            "And then?"
        ]
    );
}

#[test]
fn gc_blob_scrubs_superseded_content() {
    let (_, store) = scratch("gc-superseded-content");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    let user = add_user_turn(&mut chat, "Hello there.");
    generate(&store, &config, &mut chat, "Well met, traveler.");
    add_user_turn(&mut chat, "Tell me a story.");
    let second = generate(&store, &config, &mut chat, "Once upon a time.");
    add_user_turn(&mut chat, "And then?");
    let third = generate(&store, &config, &mut chat, "The dragon woke.");
    delete_message(&mut chat, &second);
    sweep_chat_context_store(&store, &mut chat, NO_GRACE).unwrap();
    chat.edit_message(&config, &user, "Hello there, friend.")
        .unwrap();
    sweep_chat_context_store(&store, &mut chat, NO_GRACE).unwrap();
    assert_eq!(count_blobs(&store), 5);
    assert_eq!(find_content_blob(&store, "Hello there."), None);
    assert_eq!(record_items(&store, &read_record(&store, &third)).len(), 6);
    assert_eq!(
        itemized_contents(&store, &chat, &third)[1],
        "[content unavailable: superseded by a later edit]"
    );
    let payload = itemize(&store, &chat, &third);
    assert_eq!(payload["status"], "recorded");
    let items = payload["items"].as_array().unwrap();
    assert_eq!(items.len(), 6);
    assert!(
        items
            .iter()
            .all(|item| item["estimate"]["value"].as_i64().unwrap() > 0)
    );
}

#[test]
fn gc_compaction_preserves_sparse_seqs() {
    let (_, store) = scratch("gc-compaction");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a terse chronicler.");
    add_user_turn(&mut chat, "First question.");
    let first = generate(&store, &config, &mut chat, "First answer.");
    add_user_turn(&mut chat, "Second question.");
    let second = generate(&store, &config, &mut chat, "Second answer.");
    stage_instruct(&mut config, json!({"user_prefix": "### User\n"}));
    add_user_turn(&mut chat, "Third question.");
    let third = generate(&store, &config, &mut chat, "Third answer.");
    assert_eq!(log_seqs(&store), [1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(
        record_ranges(&read_record(&store, &third)),
        [(1, 1), (5, 5), (3, 3), (6, 8)]
    );
    write_torn_log_line(&store, 9);
    delete_message(&mut chat, &first);
    delete_message(&mut chat, &second);
    sweep_chat_context_store(&store, &mut chat, NO_GRACE).unwrap();
    assert_eq!(log_seqs(&store), [1, 3, 5, 6, 7, 8]);
    assert_eq!(log_lines(&store).len(), 6);
    assert_eq!(count_blobs(&store), 5);
    assert!(find_content_blob(&store, "First question.").is_some());
    assert_eq!(find_content_blob(&store, "First answer."), None);
    assert_eq!(
        itemized_contents(&store, &chat, &third),
        [
            "You are a terse chronicler.",
            "First question.",
            "[content unavailable: message deleted]",
            "Second question.",
            "[content unavailable: message deleted]",
            "Third question."
        ]
    );
    let fourth = {
        add_user_turn(&mut chat, "Fourth question.");
        generate(&store, &config, &mut chat, "Fourth answer.")
    };
    assert_eq!(log_seqs(&store), [1, 3, 5, 6, 7, 8, 9, 10]);
    assert_eq!(
        record_ranges(&read_record(&store, &fourth)),
        [(1, 1), (5, 6), (8, 10)]
    );
    assert_eq!(
        itemized_contents(&store, &chat, &fourth),
        [
            "You are a terse chronicler.",
            "First question.",
            "Second question.",
            "Third question.",
            "Third answer.",
            "Fourth question."
        ]
    );
}

#[test]
fn gc_compaction_invalidates_item_log_index() {
    let (_, store) = scratch("gc-compaction-index");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a terse chronicler.");
    add_user_turn(&mut chat, "First question.");
    let first = generate(&store, &config, &mut chat, "First answer.");
    chat.context_item_index = Some(index_context_item_log(&store).unwrap());
    assert_eq!(chat.context_item_index.as_ref().unwrap().next_seq, 3);
    delete_message(&mut chat, &first);
    sweep_chat_context_store(&store, &mut chat, NO_GRACE).unwrap();
    assert_eq!(chat.context_item_index, None);
    assert!(log_seqs(&store).is_empty());
    add_user_turn(&mut chat, "Second question.");
    let second = generate(&store, &config, &mut chat, "Second answer.");
    assert_eq!(log_seqs(&store), [1, 2, 3]);
    assert_eq!(record_ranges(&read_record(&store, &second)), [(1, 3)]);
}

#[test]
fn gc_crash_uninterpretable_record_aborts_blob_gc() {
    let (_, store) = scratch("gc-crash");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a stern archivist.");
    add_user_turn(&mut chat, "One.");
    let first = generate(&store, &config, &mut chat, "Two.");
    add_user_turn(&mut chat, "Three.");
    let second = generate(&store, &config, &mut chat, "Four.");
    add_user_turn(&mut chat, "Five.");
    let third = generate(&store, &config, &mut chat, "Six.");
    let orphan = store
        .write_blob("Written by a process that then died.")
        .unwrap();
    let blobs = count_blobs(&store);
    write_temp_file(&store.records_dir(), "orphan");
    store
        .write_record(&first, "{\"version\":0,\"items\":[[1,")
        .unwrap();
    store
        .write_record(&third, "{\"kind\":\"context_record\",\"version\":99}")
        .unwrap();
    sweep_chat_context_store(&store, &mut chat, NO_GRACE).unwrap();
    assert_eq!(count_blobs(&store), blobs);
    assert_eq!(log_seqs(&store), [1, 2, 3, 4, 5, 6]);
    assert!(store.read_blob(&orphan).unwrap().is_some());
    assert_eq!(record_ids(&store), sorted(vec![&second, &third]));
    assert!(list_temp_files(&store).is_empty());
    store.delete_record(&third).unwrap();
    sweep_chat_context_store(&store, &mut chat, NO_GRACE).unwrap();
    assert_eq!(store.read_blob(&orphan).unwrap(), None);
    assert_eq!(log_seqs(&store), [1, 2, 3, 4]);
    assert_eq!(count_blobs(&store), 5);
    assert_eq!(find_content_blob(&store, "Five."), None);
    assert_eq!(record_ranges(&read_record(&store, &second)), [(1, 4)]);
    assert_eq!(
        itemized_contents(&store, &chat, &second),
        ["You are a stern archivist.", "One.", "Two.", "Three."]
    );
}

#[test]
fn gc_malformed_ranges_abort_blob_gc() {
    let (_, store) = scratch("gc-malformed-ranges");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a stern archivist.");
    add_user_turn(&mut chat, "One.");
    let first = generate(&store, &config, &mut chat, "Two.");
    let orphan = store.write_blob("Unreferenced.").unwrap();
    store
        .write_record(&first, "{\"version\":0,\"items\":[[1]]}")
        .unwrap();
    sweep_chat_context_store(&store, &mut chat, NO_GRACE).unwrap();
    assert!(store.read_blob(&orphan).unwrap().is_some());
    assert_eq!(log_seqs(&store), [1, 2]);
    assert_eq!(record_ids(&store), [first]);
}

#[test]
fn gc_only_version_zero_is_understood() {
    let (_, store) = scratch("gc-version");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a stern archivist.");
    add_user_turn(&mut chat, "One.");
    let first = generate(&store, &config, &mut chat, "Two.");
    let orphan = store.write_blob("Unreferenced.").unwrap();
    store
        .write_record(&first, "{\"version\":1,\"items\":[[1,2]]}")
        .unwrap();
    sweep_chat_context_store(&store, &mut chat, NO_GRACE).unwrap();
    assert!(store.read_blob(&orphan).unwrap().is_some());
    store
        .write_record(&first, "{\"version\":0,\"items\":[[1,2]]}")
        .unwrap();
    sweep_chat_context_store(&store, &mut chat, NO_GRACE).unwrap();
    assert_eq!(store.read_blob(&orphan).unwrap(), None);
    assert_eq!(log_seqs(&store), [1, 2]);
}

#[test]
fn gc_grace_protects_fresh_blobs() {
    let (_, store) = scratch("gc-grace");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a stern archivist.");
    add_user_turn(&mut chat, "One.");
    generate(&store, &config, &mut chat, "Two.");
    let orphan = store.write_blob("Written seconds ago.").unwrap();
    sweep_chat_context_store(&store, &mut chat, ashyo::context::CONTEXT_SWEEP_GRACE).unwrap();
    assert!(store.read_blob(&orphan).unwrap().is_some());
    sweep_chat_context_store(&store, &mut chat, NO_GRACE).unwrap();
    assert_eq!(store.read_blob(&orphan).unwrap(), None);
}

#[test]
fn gc_empty_store_sweeps_cleanly() {
    let (dir, store) = scratch("gc-empty");
    let mut config = config();
    let mut chat = chat(&mut config, "Nothing here.");
    assert_eq!(sweep_chat_context_records(&store, &chat).unwrap(), 0);
    sweep_chat_context_store(&store, &mut chat, NO_GRACE).unwrap();
    assert!(store.list_record_ids().unwrap().is_empty());
    assert!(!dir.exists());
}

// Itemization.

/// A provider counting every prompt as `tokens` by `method`.
struct Counts(i64, Method);

impl ProviderCounts for Counts {
    fn count_prompt(&self, _snapshot: &Snapshot) -> Option<(i64, Method)> {
        Some((self.0, self.1))
    }
}

fn vocabularies() -> Vocabularies {
    Vocabularies::new(shipped_tokenizers_dir())
}

/// A snapshot of `chat` under `budget` frozen, estimated through the shipped vocabularies, and
/// planned, `provider` counting.
fn freeze_priced(
    chat: &Chat,
    config: &Config,
    provider: &dyn ProviderCounts,
    budget: Option<Budget>,
) -> Snapshot {
    let inputs = Inputs::freeze(chat, config).unwrap();
    let mut snapshot =
        Snapshot::new(chat, config, inputs, budget, RequestType::Completion, None).unwrap();
    let vocabularies = vocabularies();
    let estimator = Estimator {
        provider,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    estimator.estimate_prompt_snapshot(&mut snapshot);
    estimator
        .plan_prompt_snapshot(&mut snapshot, false)
        .unwrap();
    snapshot
}

/// Generate a reply holding `content` from a snapshot frozen as [`freeze_priced`] freezes it,
/// and record it; the reply's id and the snapshot.
fn generate_priced(
    store: &Store,
    config: &Config,
    chat: &mut Chat,
    content: &str,
    provider: &dyn ProviderCounts,
    budget: Option<Budget>,
) -> (String, Snapshot) {
    let snapshot = freeze_priced(chat, config, provider, budget);
    let message = model_message(chat, content);
    let id = message.id.clone();
    chat.register_turn(Turn::new(Message::Model(message)));
    persist_context_record(store, chat, &id, &snapshot).unwrap();
    (id, snapshot)
}

/// The total of the snapshot's prompt as it was estimated.
fn estimate_total(snapshot: &Snapshot) -> i64 {
    let vocabularies = vocabularies();
    let estimator = Estimator {
        provider: &NoCounts,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    estimator.build_prompt_estimate(snapshot).total
}

/// The prompt a request sent from `snapshot`: the text-completions prompt, or the
/// chat-completions messages.
fn request_prompt(snapshot: &Snapshot) -> Value {
    let body: Value = serde_json::from_str(&encode_request(snapshot)).unwrap();
    match body.get("prompt") {
        Some(prompt) => prompt.clone(),
        None => body["messages"].clone(),
    }
}

/// The prompt an itemization shows, a chat-completions artifact decoded.
fn artifact(payload: &Value) -> Value {
    match payload["kind"].as_str().unwrap() {
        "chat_completions_messages" => {
            serde_json::from_str(payload["artifact"].as_str().unwrap()).unwrap()
        }
        _ => payload["artifact"].clone(),
    }
}

fn itemize(store: &Store, chat: &Chat, message_id: &str) -> Value {
    let vocabularies = vocabularies();
    let estimator = Estimator {
        provider: &NoCounts,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    let payload = read_message_itemization(store, chat, message_id, &estimator).unwrap();
    serde_json::from_str(&payload).unwrap()
}

fn payload_contents(payload: &Value) -> Vec<String> {
    payload["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["content"].as_str().unwrap().to_owned())
        .collect()
}

fn itemized_contents(store: &Store, chat: &Chat, message_id: &str) -> Vec<String> {
    payload_contents(&itemize(store, chat, message_id))
}

fn sum_children(node: &Value) -> i64 {
    node["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|child| child["total"].as_i64().unwrap())
        .sum()
}

fn tree_child<'a>(tree: &'a Value, name: &str) -> Option<&'a Value> {
    tree["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|child| child["name"] == name)
}

fn tree_children<'a>(tree: &'a Value, kind: &str) -> Vec<&'a Value> {
    tree["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|child| child["kind"] == kind)
        .collect()
}

fn field_list<'a>(values: &'a Value, key: &str) -> Vec<&'a Value> {
    values
        .as_array()
        .unwrap()
        .iter()
        .map(|value| &value[key])
        .collect()
}

fn budget_row(payload: &Value, key: &str) -> i64 {
    let rows = payload["budget"]["rows"].as_array().unwrap();
    let row = rows.iter().find(|row| row["key"] == key).unwrap();
    row["value"].as_i64().unwrap()
}

/// An OpenRouter chat on the model `model` with the system prompt overridden to
/// `system_prompt`.
fn openrouter_chat(config: &mut Config, model: &str, system_prompt: &str) -> Chat {
    let mut chat = Chat::new(None);
    let patch = SettingsPatch {
        connection_provider: Some(Some(ProviderKey::Openrouter)),
        system_prompt: Some(Some(system_prompt.to_owned())),
        ..Default::default()
    };
    chat.update_settings(config, &patch).unwrap();
    let patch = SettingsPatch {
        connection_overrides: map(json!({"model": model})),
        ..Default::default()
    };
    chat.update_settings(config, &patch).unwrap();
    chat
}

#[test]
fn itemization_reads_the_record_back_after_a_settings_change() {
    let (_, store) = scratch("itemization-settings-change");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let (first, first_snapshot) = generate_priced(
        &store,
        &config,
        &mut chat,
        "Well met, traveler.",
        &NoCounts,
        None,
    );
    add_user_turn(&mut chat, "Tell me a story.");
    let (second, second_snapshot) = generate_priced(
        &store,
        &config,
        &mut chat,
        "Once upon a time.",
        &NoCounts,
        None,
    );
    stage_instruct(
        &mut config,
        json!({"user_prefix": "### Instruction:\n", "assistant_prefix": "### Response:\n"}),
    );
    let rows = json!([
        {"section": "system_prompt"},
        {"section": "persona", "prefix": "Rewritten persona prefix: "},
    ]);
    config
        .update_item(
            Kind::ContextTemplate,
            "Default",
            &map(json!({"rows": rows})),
        )
        .unwrap();
    let payload_1 = itemize(&store, &chat, &first);
    let payload_2 = itemize(&store, &chat, &second);
    assert_eq!(payload_1["status"], "recorded");
    assert_eq!(payload_1["message_id"], first.as_str());
    assert_eq!(payload_1["turn_id"], chat.turns[1].id.as_str());
    assert_eq!(payload_1["request_type"], "completion");
    assert_eq!(payload_1["provider"], "koboldcpp");
    assert_eq!(payload_1["protocol"], "text_completions");
    assert_eq!(artifact(&payload_1), request_prompt(&first_snapshot));
    assert_eq!(artifact(&payload_2), request_prompt(&second_snapshot));
    let text = payload_2["artifact"].as_str().unwrap();
    assert!(text.contains("User:"));
    assert!(text.contains("You are a concise storyteller."));
    assert!(!text.contains("### Instruction:"));
    assert!(!text.contains("Rewritten persona prefix:"));
    let tree = &payload_2["tree"];
    let group = tree_child(tree, "items").unwrap();
    assert_eq!(tree["total"], estimate_total(&second_snapshot));
    assert_eq!(sum_children(tree), tree["total"].as_i64().unwrap());
    assert_eq!(sum_children(group), group["total"].as_i64().unwrap());
    assert_eq!(tree["method"], "byte_classes");
    assert_eq!(
        field_list(&tree["children"], "name"),
        [
            "items",
            "story_string",
            "filler_message",
            "generation_prefix"
        ]
    );
    assert_eq!(
        payload_contents(&payload_2),
        [
            "You are a concise storyteller.",
            "Hello there.",
            "Well met, traveler.",
            "Tell me a story."
        ]
    );
    let items = payload_2["items"].as_array().unwrap();
    assert_eq!(items.len(), 4);
    for item in items {
        let estimate = &item["estimate"];
        assert_eq!(estimate["unit"], "tokens");
        assert!(estimate["value"].as_i64().unwrap() > 0);
        assert_eq!(estimate["method"], "byte_classes");
    }
    let sum: i64 = items
        .iter()
        .map(|item| item["estimate"]["value"].as_i64().unwrap())
        .sum();
    assert_eq!(sum, group["total"].as_i64().unwrap());
    assert_eq!(payload_2["status_label"], "Recorded");
    assert_eq!(payload_2["request_type_label"], "Send");
    assert_eq!(payload_2["provider_label"], "KoboldCPP");
    assert_eq!(payload_2["protocol_label"], "Text Completions");
    assert_eq!(tree["method_label"], "Byte classes");
    assert_eq!(
        tree_children(tree, "overhead")
            .iter()
            .map(|node| &node["label"])
            .collect::<Vec<_>>(),
        ["Story string", "Filler message", "Generation prefix"]
    );
    assert_eq!(
        field_list(&payload_2["items"], "header"),
        [
            "System prompt",
            "Turn 1 · User",
            "Turn 2 · Assistant",
            "Turn 3 · User"
        ]
    );
    assert!(payload_2["samplers"]["max_length"].is_number());
}

#[test]
fn itemization_marks_content_whose_blob_is_gone() {
    let (_, store) = scratch("itemization-markers");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    let user = add_user_turn(&mut chat, "Hello there.");
    generate(&store, &config, &mut chat, "Well met, traveler.");
    add_user_turn(&mut chat, "Tell me a story.");
    let (message, snapshot) = generate_priced(
        &store,
        &config,
        &mut chat,
        "Once upon a time.",
        &NoCounts,
        None,
    );
    store
        .delete_blob(&hash_context_content("Hello there."))
        .unwrap();
    chat.edit_message(&config, &user, "Hello there, friend.")
        .unwrap();
    assert_eq!(
        itemized_contents(&store, &chat, &message)[1],
        "[content unavailable: superseded by a later edit]"
    );
    delete_message(&mut chat, &user);
    assert_eq!(
        itemized_contents(&store, &chat, &message)[1],
        "[content unavailable: message deleted]"
    );
    let payload = itemize(&store, &chat, &message);
    assert_eq!(payload["items"].as_array().unwrap().len(), 4);
    assert_eq!(payload["tree"]["total"], estimate_total(&snapshot));
    store
        .delete_blob(&hash_context_content("You are a concise storyteller."))
        .unwrap();
    assert_eq!(
        itemized_contents(&store, &chat, &message)[0],
        "[content unavailable]"
    );
}

#[test]
fn itemization_is_unavailable_for_a_human_message() {
    let (_, store) = scratch("itemization-human");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    let user = add_user_turn(&mut chat, "Hello there.");
    generate(&store, &config, &mut chat, "Well met, traveler.");
    let payload = itemize(&store, &chat, &user);
    assert_eq!(payload["status"], "unavailable");
    assert_eq!(payload["status_label"], "Not recorded");
    assert_eq!(payload["turn_id"], Value::Null);
    assert!(payload.get("artifact").is_none());
    assert!(payload.get("items").is_none());
}

#[test]
fn itemization_shows_an_unrecorded_prompt_held_in_memory() {
    let (_, store) = scratch("itemization-in-memory");
    let mut config = config();
    let mut chat = chat(&mut config, "Temporary.");
    add_user_turn(&mut chat, "No record for this one.");
    let snapshot = freeze(&chat, &config, RequestType::Completion, None);
    let message = model_message(&chat, "Held in memory only.");
    let id = message.id.clone();
    chat.register_turn(Turn::new(Message::Model(message)));
    chat.prompt_snapshots.insert(id.clone(), snapshot.clone());
    let payload = itemize(&store, &chat, &id);
    assert_eq!(payload["status"], "in_memory");
    assert_eq!(payload["status_label"], "This session only");
    assert_eq!(payload["turn_id"], chat.turns[1].id.as_str());
    assert_eq!(artifact(&payload), request_prompt(&snapshot));
    assert_eq!(payload["items"].as_array().unwrap().len(), 2);
    delete_message(&mut chat, &id);
    assert!(chat.prompt_snapshots.is_empty());
    assert_eq!(itemize(&store, &chat, &id)["status"], "unavailable");
}

#[test]
fn itemization_falls_back_to_memory_when_the_record_does_not_read_back() {
    let (_, store) = scratch("itemization-unreadable");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let (message, snapshot) = generate_priced(
        &store,
        &config,
        &mut chat,
        "Well met, traveler.",
        &NoCounts,
        None,
    );
    chat.prompt_snapshots
        .insert(message.clone(), snapshot.clone());
    let unknown = "00000000-0000-4000-8000-0000000000ff";
    store
        .write_record(
            unknown,
            "{\"kind\":\"context_record\",\"version\":99,\"items\":[[1,2]]}",
        )
        .unwrap();
    assert_eq!(itemize(&store, &chat, unknown)["status"], "unavailable");
    assert_eq!(itemize(&store, &chat, &message)["status"], "recorded");
    let record = read_record(&store, &message);
    store
        .delete_blob(record["inputs_hash"].as_str().unwrap())
        .unwrap();
    let payload = itemize(&store, &chat, &message);
    assert_eq!(payload["status"], "in_memory");
    assert_eq!(payload["turn_id"], chat.turns[1].id.as_str());
    assert_eq!(artifact(&payload), request_prompt(&snapshot));
    chat.prompt_snapshots.clear();
    assert_eq!(itemize(&store, &chat, &message)["status"], "unavailable");
}

/// A chat of a user turn and a model turn of two alternates, each alternate's prompt snapshot
/// held in memory; the model turn's id and its alternates' ids.
fn chat_holding_snapshots(config: &mut Config) -> (Chat, String, [String; 2]) {
    let mut chat = chat(config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let snapshot = freeze(&chat, config, RequestType::Completion, None);
    let first = model_message(&chat, "Well met.");
    let second = model_message(&chat, "Greetings.");
    let ids = [first.id.clone(), second.id.clone()];
    let mut turn = Turn::new(Message::Model(first));
    let turn_id = turn.id.clone();
    turn.append_item(Message::Model(second));
    chat.register_turn(turn);
    for id in &ids {
        chat.prompt_snapshots.insert(id.clone(), snapshot.clone());
    }
    (chat, turn_id, ids)
}

fn held(chat: &Chat) -> Vec<String> {
    let mut ids: Vec<String> = chat.prompt_snapshots.keys().cloned().collect();
    ids.sort();
    ids
}

#[test]
fn a_held_snapshot_leaves_with_its_deleted_message() {
    let mut config = config();
    let (mut chat, _, [first, second]) = chat_holding_snapshots(&mut config);
    delete_message(&mut chat, &first);
    assert_eq!(held(&chat), std::slice::from_ref(&second));
    delete_message(&mut chat, &second);
    assert!(held(&chat).is_empty());
}

#[test]
fn held_snapshots_leave_with_their_unregistered_turns() {
    let mut config = config();
    let (mut chat, turn_id, _) = chat_holding_snapshots(&mut config);
    chat.unregister_turn(&turn_id).unwrap();
    assert!(held(&chat).is_empty());
    let (mut chat, turn_id, _) = chat_holding_snapshots(&mut config);
    chat.unregister_turns(&[turn_id.as_str()]);
    assert!(held(&chat).is_empty());
}

#[test]
fn a_held_snapshot_leaves_with_its_replaced_message() {
    let mut config = config();
    let (mut chat, _, [first, second]) = chat_holding_snapshots(&mut config);
    let replacement = model_message(&chat, "Hail.");
    chat.change_message(&first, |message| *message = Message::Model(replacement))
        .unwrap();
    assert_eq!(held(&chat), std::slice::from_ref(&second));
    chat.change_message(&second, |message| {
        if let Message::Model(message) = message {
            message.content = "Greetings, friend.".to_owned();
        }
    })
    .unwrap();
    assert_eq!(held(&chat), [second]);
}

#[test]
fn itemization_reads_back_a_chat_completions_record() {
    let (_, store) = scratch("itemization-chat-completions");
    let mut config = config();
    let mut chat = openrouter_chat(&mut config, "test/model-1", "Answer in one sentence.");
    add_user_turn(&mut chat, "What is the tallest mountain?");
    let (message, snapshot) = generate_priced(
        &store,
        &config,
        &mut chat,
        "Mount Everest.",
        &NoCounts,
        None,
    );
    let payload = itemize(&store, &chat, &message);
    let tree = &payload["tree"];
    let envelope = tree_child(tree, "message_envelope").unwrap();
    assert_eq!(payload["status"], "recorded");
    assert_eq!(payload["kind"], "chat_completions_messages");
    assert_eq!(payload["protocol_label"], "Chat Completions");
    assert_eq!(payload["provider_label"], "OpenRouter");
    assert_eq!(payload["model"], "test/model-1");
    assert_eq!(payload["instruct_template_name"], Value::Null);
    assert_eq!(artifact(&payload), request_prompt(&snapshot));
    assert_eq!(
        payload_contents(&payload),
        ["Answer in one sentence.", "What is the tallest mountain?"]
    );
    assert_eq!(tree_children(tree, "overhead").len(), 1);
    assert_eq!(envelope["label"], "Message envelope");
    assert_eq!(envelope["method_label"], "Fixed template overhead");
    assert_eq!(tree["method_label"], "Mixed");
}

#[test]
fn a_chat_completions_record_freezes_no_instruct_values() {
    let (_, store) = scratch("itemization-no-instruct-values");
    let mut config = config();
    let mut chat = openrouter_chat(&mut config, "test/model-1", "Answer in one sentence.");
    add_user_turn(&mut chat, "What is the tallest mountain?");
    let message = generate(&store, &config, &mut chat, "Mount Everest.");
    let record = read_record(&store, &message);
    let blob = store
        .read_blob(record["inputs_hash"].as_str().unwrap())
        .unwrap()
        .unwrap();
    let inputs: Value = serde_json::from_str(&blob).unwrap();
    assert_eq!(inputs["instruct_values"], json!({}));
    assert!(!inputs["context_rows"].as_array().unwrap().is_empty());
    assert_eq!(inputs["squash_system_messages"], true);
    assert_eq!(inputs["prompt_post_processing"], "none");
    assert_eq!(inputs["instruct_template_name"], Value::Null);
}

#[test]
fn chat_completions_inputs_are_immune_to_instruct_template_edits() {
    let (_, store) = scratch("itemization-template-edits");
    let mut config = config();
    let mut chat = openrouter_chat(&mut config, "test/model-1", "Answer in one sentence.");
    add_user_turn(&mut chat, "What is the tallest mountain?");
    let first = generate(&store, &config, &mut chat, "Mount Everest.");
    add_user_turn(&mut chat, "And the deepest ocean trench?");
    stage_instruct(&mut config, json!({"assistant_prefix": "### Reply:\n"}));
    let second = generate(&store, &config, &mut chat, "The Mariana Trench.");
    assert_eq!(
        read_record(&store, &second)["inputs_hash"],
        read_record(&store, &first)["inputs_hash"]
    );
}

#[test]
fn a_measured_root_reconciles_through_a_remainder() {
    let (_, store) = scratch("itemization-measured-root");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let counts = Counts(1234, Method::TokenCount);
    let (message, _) = generate_priced(
        &store,
        &config,
        &mut chat,
        "Well met, traveler.",
        &counts,
        None,
    );
    let payload = itemize(&store, &chat, &message);
    let tree = &payload["tree"];
    let remainder = tree_child(tree, "encoding_remainder").unwrap();
    assert_eq!(tree["total"], 1234);
    assert_eq!(tree["method"], "token_count");
    assert_eq!(tree["tier"], "measured");
    assert_eq!(tree["tier_label"], "Measured");
    assert!(
        tree["description"]
            .as_str()
            .unwrap()
            .contains("backend counted 1234")
    );
    assert_eq!(tree["confidence"], 1.0);
    assert_eq!(sum_children(tree), 1234);
    assert_eq!(remainder["kind"], "remainder");
    assert_eq!(remainder["method"], "remainder");
    assert_eq!(remainder["method_label"], "Remainder");
    assert_eq!(remainder["label"], "Envelope overhead");
    assert_eq!(remainder["tier"], "measured");
    assert_eq!(remainder["confidence"], 1.0);
    let group = tree_child(tree, "items").unwrap();
    assert_eq!(sum_children(group), group["total"].as_i64().unwrap());
    for child in tree_children(group, "item") {
        let index = child["item_index"].as_u64().unwrap() as usize;
        assert_eq!(child["total"], payload["items"][index]["estimate"]["value"]);
    }
}

#[test]
fn the_estimate_path_carries_no_remainder() {
    let (_, store) = scratch("itemization-estimate-path");
    let mut config = config();
    let mut chat = openrouter_chat(&mut config, "test/model-1", "Answer in one sentence.");
    add_user_turn(&mut chat, "What is the tallest mountain?");
    let message = generate(&store, &config, &mut chat, "Mount Everest.");
    let tree = &itemize(&store, &chat, &message)["tree"];
    assert!(tree_child(tree, "encoding_remainder").is_none());
    assert!(tree.get("description").is_none());
    assert_eq!(sum_children(tree), tree["total"].as_i64().unwrap());
    assert_eq!(tree["tier"], "estimated");
    assert_eq!(tree["confidence"], 0.5);
    assert!(tree_child(tree, "message_envelope").is_some());
}

#[test]
fn tokenized_items_carry_a_bounded_remainder() {
    let (_, store) = scratch("itemization-tokenized");
    let mut config = config();
    let mut chat = openrouter_chat(
        &mut config,
        "meta-llama/llama-3.1-8b-instruct",
        "You are a concise, imaginative storyteller.",
    );
    add_user_turn(&mut chat, "Hello there.");
    let counts = Counts(40, Method::Tokenizer);
    let (message, _) = generate_priced(&store, &config, &mut chat, "Well met.", &counts, None);
    let tree = &itemize(&store, &chat, &message)["tree"];
    let remainder = tree_child(tree, "encoding_remainder").unwrap();
    assert_eq!(tree["method"], "tokenizer");
    assert_eq!(tree["tier"], "counted");
    assert!(
        tree["description"]
            .as_str()
            .unwrap()
            .contains("Ashyo counted")
    );
    assert_eq!(tree["confidence"], 0.9);
    assert_eq!(sum_children(tree), tree["total"].as_i64().unwrap());
    assert_eq!(remainder["confidence"], 0.9);
    let group = tree_child(tree, "items").unwrap();
    assert_eq!(group["tier"], "counted");
    for item in tree_children(group, "item") {
        assert_eq!(item["method"], "tokenizer");
    }
    assert_eq!(
        tree_child(tree, "message_envelope").unwrap()["tier"],
        "estimated"
    );
}

#[test]
fn the_overview_categorizes_the_prompt() {
    let (_, store) = scratch("itemization-overview");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    let counts = Counts(1234, Method::TokenCount);
    add_user_turn(&mut chat, "Hello there.");
    generate(&store, &config, &mut chat, "Well met, traveler.");
    add_user_turn(&mut chat, "Tell me a story.");
    let (message, _) = generate_priced(
        &store,
        &config,
        &mut chat,
        "Once upon a time.",
        &counts,
        None,
    );
    let overview = &itemize(&store, &chat, &message)["overview"];
    let categories = overview["categories"].as_array().unwrap();
    assert_eq!(overview["label"], "Total tokens in prompt");
    assert_eq!(overview["total"], 1234);
    assert_eq!(overview["tier"], "measured");
    assert_eq!(
        field_list(&overview["categories"], "key"),
        [
            "template_scaffolding",
            "system_prompt",
            "injections",
            "chat_history"
        ]
    );
    assert_eq!(
        field_list(&overview["categories"], "label"),
        [
            "Envelope overhead",
            "System prompt",
            "Injections",
            "Chat history"
        ]
    );
    assert_eq!(categories[2]["count"], 0);
    assert_eq!(categories[3]["count"], 3);
    assert_eq!(categories[1]["count"], Value::Null);
    assert!(
        categories
            .iter()
            .all(|category| category["tier"] == "estimated")
    );
    let sum: i64 = categories
        .iter()
        .map(|category| category["total"].as_i64().unwrap())
        .sum();
    assert_eq!(sum, 1234);
}

#[test]
fn an_item_log_entry_writes_its_provenance() {
    let (_, store) = scratch("record-provenance");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let message = generate(&store, &config, &mut chat, "Well met, traveler.");
    let provenances: Vec<String> =
        record_item_field(&store, &read_record(&store, &message), "provenance")
            .iter()
            .map(Value::to_string)
            .collect();
    assert_eq!(
        provenances,
        [
            r#"{"collector":"system_prompt","tier":null,"trigger":{"kind":"always"},"dependencies":[]}"#,
            r#"{"collector":"transcript","tier":null,"trigger":{"kind":"always"},"dependencies":[]}"#,
        ]
    );
}

#[test]
fn an_item_log_entrys_provenance_reads_back() {
    let (_, store) = scratch("record-provenance-read-back");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let message = generate(&store, &config, &mut chat, "Well met, traveler.");
    rewrite_item_log(&store, |entry| {
        let provenance = entry["provenance"].as_object_mut().unwrap();
        provenance.insert("tier".to_owned(), json!("early"));
        provenance.insert("dependencies".to_owned(), json!(["lore-1", "lore-2"]));
    });
    let payload = itemize(&store, &chat, &message);
    assert_eq!(payload["status"], "recorded");
    let items = payload["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    for item in items {
        let provenance = &item["provenance"];
        assert_eq!(provenance["tier"], "early");
        assert_eq!(provenance["trigger"]["kind"], "always");
        assert_eq!(provenance["dependencies"], json!(["lore-1", "lore-2"]));
    }
}

#[test]
fn an_item_log_entry_missing_a_provenance_field_does_not_read_back() {
    for key in ["collector", "tier", "trigger", "dependencies"] {
        let (_, store) = scratch(&format!("record-provenance-missing-{key}"));
        let mut config = config();
        let mut chat = chat(&mut config, "You are a concise storyteller.");
        add_user_turn(&mut chat, "Hello there.");
        let message = generate(&store, &config, &mut chat, "Well met, traveler.");
        rewrite_item_log(&store, |entry| {
            if entry["provenance"]["collector"] == "transcript" {
                entry["provenance"].as_object_mut().unwrap().remove(key);
            }
        });
        let payload = itemize(&store, &chat, &message);
        assert_eq!(payload["status"], "recorded", "{key}");
        let collectors: Vec<&Value> = payload["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| &item["provenance"]["collector"])
            .collect();
        assert_eq!(collectors, [&json!("system_prompt")], "{key}");
    }
}

#[test]
fn an_item_log_entry_with_an_unknown_trigger_does_not_read_back() {
    let (_, store) = scratch("record-provenance-unknown-trigger");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let message = generate(&store, &config, &mut chat, "Well met, traveler.");
    rewrite_item_log(&store, |entry| {
        if entry["provenance"]["collector"] == "transcript" {
            entry["provenance"]["trigger"] = json!({"kind": "keyword"});
        }
    });
    let payload = itemize(&store, &chat, &message);
    assert_eq!(payload["items"].as_array().unwrap().len(), 1);
}

#[test]
fn provenance_labels_its_collector_and_trigger() {
    let (_, store) = scratch("itemization-provenance");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let message = generate(&store, &config, &mut chat, "Well met, traveler.");
    let payload = itemize(&store, &chat, &message);
    let system = &payload["items"][0]["provenance"];
    let transcript = &payload["items"][1]["provenance"];
    assert_eq!(payload["status"], "recorded");
    assert_eq!(
        system.to_string(),
        json!({
            "collector": "system_prompt",
            "collector_label": "System prompt",
            "tier": null,
            "trigger": {"kind": "always", "kind_label": "Always included"},
            "dependencies": [],
        })
        .to_string()
    );
    assert_eq!(transcript["collector"], "transcript");
    assert_eq!(transcript["collector_label"], "Chat history");
    assert_eq!(transcript["trigger"]["kind_label"], "Always included");
}

#[test]
fn the_recorded_budget_survives_reconfiguration() {
    let (_, store) = scratch("itemization-budget");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let budget = Some(Budget::new(8192, 512, 0));
    let (message, _) = generate_priced(
        &store,
        &config,
        &mut chat,
        "Well met, traveler.",
        &NoCounts,
        budget,
    );
    chat.set_setting(&config, Kind::Connection, "context_size", &json!(2048))
        .unwrap();
    let payload = itemize(&store, &chat, &message);
    assert_eq!(payload["status"], "recorded");
    assert_eq!(budget_row(&payload, "context_size"), 8192);
    assert_eq!(budget_row(&payload, "generation_reserve"), 512);
    assert_eq!(budget_row(&payload, "margin"), 0);
    assert_eq!(budget_row(&payload, "effective"), 7680);
    let rows = &payload["budget"]["rows"];
    assert_eq!(
        field_list(rows, "key"),
        [
            "context_size",
            "generation_reserve",
            "margin",
            "effective",
            "remaining"
        ]
    );
    assert_eq!(
        field_list(rows, "label"),
        [
            "Context size",
            "Generation reserve",
            "Estimator margin",
            "Effective budget",
            "Remaining"
        ]
    );
    assert!(
        field_list(rows, "description")
            .iter()
            .all(|description| description.is_string())
    );
    let used = payload["budget"]["used"].as_i64().unwrap();
    assert_eq!(used, payload["tree"]["total"].as_i64().unwrap());
    assert_eq!(budget_row(&payload, "remaining"), 7680 - used);
    assert_eq!(payload["budget"]["over"], false);
}

#[test]
fn an_absent_budget_reads_back_null() {
    let (_, store) = scratch("itemization-no-budget");
    let mut config = config();
    let mut chat = chat(&mut config, "No budget here.");
    add_user_turn(&mut chat, "Anything at all.");
    let message = generate(&store, &config, &mut chat, "A reply.");
    let payload = itemize(&store, &chat, &message);
    assert_eq!(payload["status"], "recorded");
    assert_eq!(payload["budget"], Value::Null);
    assert!(payload["tree"]["total"].as_i64().unwrap() > 0);
}

#[test]
fn the_measured_count_round_trips_through_the_record() {
    let (_, store) = scratch("itemization-count");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let counts = Counts(4321, Method::TokenCount);
    let (message, _) = generate_priced(&store, &config, &mut chat, "A reply.", &counts, None);
    let payload = itemize(&store, &chat, &message);
    assert_eq!(payload["status"], "recorded");
    let count = &payload["count"];
    assert_eq!(count["value"], 4321);
    assert_eq!(count["method"], "token_count");
    assert_eq!(count["method_label"], "Backend token count");
    assert_eq!(count["confidence"], 1.0);
    assert_eq!(count["unit"], "tokens");
    assert_eq!(
        read_record(&store, &message)["count"].to_string(),
        r#"{"unit":"tokens","value":4321,"method":"token_count","confidence":1.0}"#
    );
}

#[test]
fn an_item_log_entry_writes_its_estimate_with_its_unit() {
    let (_, store) = scratch("record-estimate-unit");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let message = generate(&store, &config, &mut chat, "Well met, traveler.");
    let estimates = record_item_field(&store, &read_record(&store, &message), "estimate");
    assert_eq!(estimates.len(), 2);
    for estimate in &estimates {
        let keys: Vec<&String> = estimate.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["unit", "value", "method", "confidence"]);
        assert_eq!(estimate["unit"], "tokens");
    }
    let payload = itemize(&store, &chat, &message);
    for item in payload["items"].as_array().unwrap() {
        assert_eq!(item["estimate"]["unit"], "tokens");
    }
}

#[test]
fn an_estimate_missing_its_unit_reads_back_in_tokens() {
    let (_, store) = scratch("record-estimate-missing-unit");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let counts = Counts(4321, Method::TokenCount);
    let (message, _) = generate_priced(&store, &config, &mut chat, "A reply.", &counts, None);
    rewrite_item_log(&store, |entry| {
        entry["estimate"].as_object_mut().unwrap().remove("unit");
    });
    rewrite_record(&store, &message, |record| {
        record["count"].as_object_mut().unwrap().remove("unit");
    });
    let payload = itemize(&store, &chat, &message);
    assert_eq!(payload["status"], "recorded");
    assert_eq!(payload["count"]["unit"], "tokens");
    assert_eq!(payload["count"]["value"], 4321);
    let items = payload["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    for item in items {
        assert_eq!(item["estimate"]["unit"], "tokens");
        assert!(item["estimate"]["value"].as_i64().unwrap() > 0);
    }
}

#[test]
fn example_messages_itemize_with_their_eviction_and_overview() {
    let (_, store) = scratch("itemization-examples");
    let mut config = config();
    let rows = json!([{"section": "system_prompt"}, {"section": "character"}]);
    config
        .update_item(
            Kind::ContextTemplate,
            "Default",
            &map(json!({"rows": rows})),
        )
        .unwrap();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    chat.set_setting(
        &config,
        Kind::Character,
        "example_messages",
        &json!(["{{user}}: An example?"]),
    )
    .unwrap();
    add_user_turn(&mut chat, "Hello.");
    let message = generate(&store, &config, &mut chat, "A reply.");
    let payload = itemize(&store, &chat, &message);
    let items = payload["items"].as_array().unwrap();
    let item = |kind: &str| items.iter().find(|item| item["kind"] == kind).unwrap();
    let example = item("character_example_messages");
    assert_eq!(example["eviction_label"], "Eviction: On overflow");
    assert_eq!(example["header"], "Character · Example Messages · User");
    assert_eq!(example["origin_label"], "Context Template");
    assert_eq!(
        item("chat_message")["eviction_label"],
        "Eviction: On overflow"
    );
    assert_eq!(item("chat_message")["origin_label"], "Chat history");
    assert_eq!(item("system_prompt")["eviction_label"], "Eviction: Never");
    let categories = payload["overview"]["categories"].as_array().unwrap();
    let injections = categories
        .iter()
        .find(|category| category["key"] == "injections")
        .unwrap();
    assert_eq!(injections["count"], 2);
    assert_eq!(
        field_list(&injections["children"], "label"),
        ["Character description", "Example messages"]
    );
    assert_eq!(
        injections["total"].as_i64().unwrap(),
        sum_children(injections)
    );
}

/// Add `pairs` exchanges about the road, each a user turn and a model turn, then a closing
/// question.
fn populate_long_transcript(chat: &mut Chat, pairs: usize) {
    for index in 1..=pairs {
        add_user_turn(
            chat,
            &format!("Question {index} about the road past the old mill."),
        );
        let answer = format!("Answer {index}: it climbs toward the quiet village.");
        let message = model_message(chat, &answer);
        chat.register_turn(Turn::new(Message::Model(message)));
    }
    add_user_turn(chat, "And what lies beyond the village?");
}

#[test]
fn a_priority_eviction_round_trips_through_the_record() {
    let (_, store) = scratch("record-priority-eviction");
    let mut config = config();
    let rows = json!([{"section": "system_prompt"}, {"section": "character"}]);
    config
        .update_item(
            Kind::ContextTemplate,
            "Default",
            &map(json!({"rows": rows})),
        )
        .unwrap();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    let example = "User: Any rooms left?\nNyx: One, upstairs, with a window over the pass. It \
                   creaks in the wind, but the stove is good and the blankets are thick.";
    chat.set_setting(
        &config,
        Kind::Character,
        "example_messages",
        &json!([example]),
    )
    .unwrap();
    populate_long_transcript(&mut chat, 4);
    let total = estimate_total(&freeze_priced(&chat, &config, &NoCounts, None));
    let budget = Budget::new(total + 1024 - 20, 1024, 0);
    let (message, snapshot) = generate_priced(
        &store,
        &config,
        &mut chat,
        "A reply.",
        &NoCounts,
        Some(budget),
    );
    let run = &snapshot.plan.rejected[0];
    let text = fs::read_to_string(store.record_file(&message)).unwrap();
    let record: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        record["rejected"].to_string(),
        json!([{
            "kind": "evicted_range",
            "first_source_id": run.first_source_id,
            "last_source_id": run.last_source_id,
            "count": 1,
            "estimate_sum": run.estimate_sum,
            "policy": "budget",
            "strategy": "priority",
        }])
        .to_string()
    );
    assert!(text.contains(r#""strategy":"priority""#));
    let payload = itemize(&store, &chat, &message);
    assert_eq!(payload["status"], "recorded");
    let rows = payload["rejected"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["strategy"], "priority");
    assert_eq!(
        rows[0]["policy_label"],
        "Evicted by priority to fit the context budget."
    );
}

/// A provider counting every prompt as one token per `per` characters of its text-completions
/// rendering, rounded up.
struct PromptCounter(usize);

impl ProviderCounts for PromptCounter {
    fn count_prompt(&self, snapshot: &Snapshot) -> Option<(i64, Method)> {
        let prompt = snapshot
            .inputs
            .render_text_completions_prompt(&snapshot.plan.selected_items(), false)?;
        let count = prompt.chars().count().div_ceil(self.0) as i64;
        Some((count, Method::TokenCount))
    }
}

#[test]
fn the_preflight_passes_reach_the_itemization() {
    let (_, store) = scratch("record-preflight-passes");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    populate_long_transcript(&mut chat, 6);
    chat.set_setting(&config, Kind::Connection, "context_size", &json!(1200))
        .unwrap();
    chat.set_setting(&config, Kind::TextCompletions, "max_tokens", &json!(1024))
        .unwrap();
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    let budget = ashyo::context::freeze_context_budget(
        &chat,
        &config,
        &inputs,
        &ashyo::context::ParityDeltas::default(),
    )
    .unwrap();
    let (message, snapshot) = generate_priced(
        &store,
        &config,
        &mut chat,
        "A reply.",
        &PromptCounter(3),
        budget,
    );
    assert!(snapshot.preflight_passes >= 2);
    let record = read_record(&store, &message);
    assert_eq!(record["preflight_passes"], snapshot.preflight_passes);
    let payload = itemize(&store, &chat, &message);
    assert_eq!(payload["status"], "recorded");
    assert_eq!(payload["preflight_passes"], snapshot.preflight_passes);
}
