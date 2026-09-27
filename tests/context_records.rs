use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ashyo::chat::{Chat, Message, ModelMessage, SettingsPatch, Turn};
use ashyo::config::{Config, Kind, ProviderKey};
use ashyo::context::{
    Estimator, ItemIndex, ProviderCounts, RequestType, Snapshot, Store, hash_context_content,
    index_context_item_log, persist_context_record, sweep_chat_context_records,
    sweep_chat_context_store,
};
use ashyo::prompt::Inputs;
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
    let vocabularies = Vocabularies::new(shipped_tokenizers_dir(), shipped_tokenizers_dir());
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

#[test]
fn record_writes_the_budget_and_evictions() {
    let (_, store) = scratch("record-budget");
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
    let vocabularies = Vocabularies::new(shipped_tokenizers_dir(), shipped_tokenizers_dir());
    let estimator = Estimator {
        provider: &NoCounts,
        vocabularies: &vocabularies,
        slugs: &ModelSlugs::default(),
    };
    estimator.estimate_prompt_snapshot(&mut snapshot);
    estimator
        .plan_prompt_snapshot(&mut snapshot, false)
        .unwrap();
    let run = snapshot.plan.rejected[0].clone();
    let message = model_message(&chat, "Done.");
    let id = message.id.clone();
    chat.register_turn(Turn::new(Message::Model(message)));
    persist_context_record(&store, &mut chat, &id, &snapshot).unwrap();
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
        record["rejected"],
        json!([{
            "first_source_id": run.first_source_id,
            "last_source_id": run.last_source_id,
            "count": run.count,
            "estimate_sum": run.estimate_sum,
            "strategy": "oldest_first",
        }])
    );
    assert_eq!(
        record_items(&store, &record).len(),
        snapshot.plan.selected.len()
    );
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
    let fourth = {
        add_user_turn(&mut chat, "Fourth question.");
        generate(&store, &config, &mut chat, "Fourth answer.")
    };
    assert_eq!(log_seqs(&store), [1, 3, 5, 6, 7, 8, 9, 10]);
    assert_eq!(
        record_ranges(&read_record(&store, &fourth)),
        [(1, 1), (5, 6), (8, 10)]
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
