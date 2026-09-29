use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ashyo::chat::{Chat, Message, Turn};
use ashyo::config::Protocol;
use ashyo::config::{Config, Kind};
use ashyo::context::{
    Budget, Category, Collector, Estimate, EvictionPolicy, EvictionStrategy, ItemIndex, Itemization, ItemizationStatus,
    ItemizedPrompt, Method, Overhead, Overview, OverviewKey, Provenance, ProviderCounts, RejectionKind, RequestType,
    Snapshot, Store, Tier, TreeNode, TreeNodeKind, Trigger, Unit, hash_context_content, index_context_item_log,
    persist_context_record, read_message_itemization, sweep_chat_context_records, sweep_chat_context_store,
};
use ashyo::prompt::{CandidateKind, Inputs};
use ashyo::provider::{koboldcpp, openrouter};
use ashyo::settings_patch;
use serde_json::{Map, Value, json};

#[path = "support/estimate.rs"]
mod estimate;
#[path = "support/json.rs"]
mod json;
#[path = "support/scratch.rs"]
mod scratch;
#[path = "support/transcript.rs"]
mod transcript;

use estimate::{NoCounts, estimator, vocabulary_knowing_no_slugs};
use json::map;
use transcript::{add_user_turn, model_message, populate_long_transcript};

const UNICODE_CONTENT: &str = "A naïve café — with an émoji 😀.\nSecond line.";

const NO_GRACE: Duration = Duration::ZERO;

fn scratch(name: &str) -> (PathBuf, Store) {
    let dir = scratch::dir(name);
    let store = Store::new(&dir);
    (dir, store)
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

fn stage_instruct(config: &mut Config, values: Value) {
    config.update_item(Kind::InstructTemplate, "Raw role labels", &map(values)).unwrap();
}

fn chat(config: &mut Config, system_prompt: &str) -> Chat {
    let mut chat = Chat::new(None);
    let patch = settings_patch!(
        connection_provider: Some(Some(koboldcpp::KEY)),
        system_prompt: Some(Some(system_prompt.to_owned())),
    );
    chat.update_settings(config, &patch).unwrap();
    chat
}

/// Estimated through the shipped vocabularies and planned as a generation does.
fn planned(mut snapshot: Snapshot, provider: &dyn ProviderCounts) -> Snapshot {
    let estimator = estimator(provider);
    estimator.estimate_prompt_snapshot(&mut snapshot);
    estimator.plan_prompt_snapshot(&mut snapshot, false).unwrap();
    snapshot
}

/// A snapshot of `chat` frozen, estimated, and planned as a generation does.
fn freeze(chat: &Chat, config: &Config, request_type: RequestType, skipped_turn: Option<&str>) -> Snapshot {
    let inputs = Inputs::freeze(chat, config).unwrap();
    let snapshot = Snapshot::new(chat, config, inputs, None, request_type, skipped_turn);
    planned(snapshot.unwrap(), &NoCounts)
}

/// Records the new reply as generated from `snapshot`; returns its id.
fn record_reply(store: &Store, chat: &mut Chat, content: &str, snapshot: &Snapshot) -> String {
    let message = model_message(chat, content);
    let id = message.id.clone();
    chat.register_turn(Turn::new(Message::Model(message)));
    persist_context_record(store, chat, &id, snapshot).unwrap();
    id
}

/// Generate a reply holding `content` in a new turn and record it; the reply's id.
fn generate(store: &Store, config: &Config, chat: &mut Chat, content: &str) -> String {
    let snapshot = freeze(chat, config, RequestType::Completion, None);
    record_reply(store, chat, content, &snapshot)
}

/// Generate another alternate of the last turn holding `content` and record it; its id.
fn generate_swipe(store: &Store, config: &Config, chat: &mut Chat, content: &str) -> String {
    let turn_id = chat.tail_turn().unwrap().id.clone();
    let snapshot = freeze(chat, config, RequestType::CompletionSwipe, Some(&turn_id));
    let message = model_message(chat, content);
    let id = message.id.clone();
    chat.append_message(&turn_id, Message::Model(message)).unwrap();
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
    store.read_item_log().unwrap().iter().map(|entry| entry["seq"].as_u64().unwrap()).collect()
}

fn count_log_entries(store: &Store) -> usize {
    store.read_item_log().unwrap().len()
}

fn log_lines(store: &Store) -> Vec<String> {
    fs::read_to_string(store.item_log_file()).unwrap().lines().map(str::to_owned).collect()
}

/// The item log entries `record` references, in order.
fn record_items(store: &Store, record: &Value) -> Vec<Value> {
    let entries = store.read_item_log().unwrap();
    record_ranges(record)
        .into_iter()
        .flat_map(|(from, to)| from..=to)
        .map(|seq| entries.iter().find(|entry| entry["seq"] == seq).unwrap().clone())
        .collect()
}

fn record_item_field(store: &Store, record: &Value, key: &str) -> Vec<Value> {
    record_items(store, record).iter().map(|item| item[key].clone()).collect()
}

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
    OpenOptions::new().create(true).append(true).open(file).unwrap().write_all(text.as_bytes()).unwrap();
}

fn write_temp_file(dir: &Path, name: &str) {
    write_raw(&dir.join(format!("{name}.tmp")), "half-written\n");
}

fn write_torn_log_line(store: &Store, seq: u64) {
    write_raw(&store.item_log_file(), &format!("{{\"seq\":{seq},\"kind\":\"chat_mes"));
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
    assert_eq!(hash_context_content(""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    assert_eq!(hash_context_content("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
}

#[test]
fn store_blob_round_trip() {
    let (_, store) = scratch("blob-round-trip");
    let hash = store.write_blob(UNICODE_CONTENT).unwrap();
    assert_eq!(hash.len(), 64);
    assert_eq!(hash, hash_context_content(UNICODE_CONTENT));
    assert_eq!(store.read_blob(&hash).unwrap().unwrap(), UNICODE_CONTENT);
    assert_eq!(fs::metadata(store.blob_file(&hash)).unwrap().len(), UNICODE_CONTENT.len() as u64);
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
    let data = format!("{{\"version\":0,\"message_id\":\"{record_id}\",\"inputs_hash\":\"{hash}\"}}");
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
    write_raw(&store.record_file(record_id), "{\"version\":0,\"message_id\":\"00000000");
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
    let error = store.write_record("00000000-0000-4000-8000-0000000000aa", "").unwrap_err();
    assert_eq!(error.to_string(), "Context record data for message \"00000000-0000-4000-8000-0000000000aa\" is empty.");
    assert!(!store.dir().exists());
}

#[test]
fn store_log_rejects_empty_lines() {
    let (_, store) = scratch("log-empty");
    assert!(store.append_item_log(&[format_log_entry_line(1, "h"), String::new()]).is_err());
    assert!(!store.item_log_file().exists());
}

#[test]
fn store_log_append_preserves_order() {
    let (_, store) = scratch("log-order");
    let hash = store.write_blob(UNICODE_CONTENT).unwrap();
    store.append_item_log(&[format_log_entry_line(1, &hash), format_log_entry_line(2, &hash)]).unwrap();
    store.append_item_log(&[format_log_entry_line(3, &hash)]).unwrap();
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
    store.append_item_log(&[format_log_entry_line(1, &hash)]).unwrap();
    write_torn_log_line(&store, 2);
    store.append_item_log(&[format_log_entry_line(2, &hash)]).unwrap();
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
    let kept = store.compact_item_log(|entry| [1, 3].contains(&entry["seq"].as_u64().unwrap())).unwrap();
    assert_eq!(kept, 2);
    assert_eq!(log_seqs(&store), [1, 3]);
    assert_eq!(log_lines(&store)[1], format_log_entry_line(3, &hash));
    store.append_item_log(&[format_log_entry_line(4, &hash)]).unwrap();
    assert_eq!(log_seqs(&store), [1, 3, 4]);
}

#[test]
fn store_sweep_respects_grace() {
    let (_, store) = scratch("sweep-grace");
    write_temp_file(&store.records_dir(), "orphan");
    assert_eq!(store.sweep_temp_files(ashyo::context::CONTEXT_SWEEP_GRACE).unwrap(), 0);
    assert_eq!(list_temp_files(&store).len(), 1);
}

#[test]
fn store_sweep_collects_stale_temps() {
    let (_, store) = scratch("sweep-stale");
    let hash = store.write_blob(UNICODE_CONTENT).unwrap();
    store.append_item_log(&[format_log_entry_line(1, &hash)]).unwrap();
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
    assert_eq!(store.read_record("00000000-0000-4000-8000-0000000000aa").unwrap(), None);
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
    assert_eq!(record_item_field(&store, &record, "kind"), ["system_prompt", "chat_message"]);
    assert_eq!(record_item_field(&store, &record, "source_id"), [chat.id.as_str(), user.as_str()]);
    assert_eq!(count_blobs(&store), 3);
    let item = &record_items(&store, &record)[1];
    assert_eq!(store.read_blob(item["content_hash"].as_str().unwrap()).unwrap().unwrap(), "Hello there.");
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
    let id = record_reply(&store, &mut chat, "Well met.", &snapshot);
    let record = read_record(&store, &id);
    assert_eq!(record["snapshot_id"], snapshot.id.as_str());
    assert_eq!(record["time_created"], snapshot.time_created.to_string().as_str());
    assert_eq!(record["backend_count"], 42);
    assert_eq!(record["served_model"], "served");
    assert_eq!(record["served_provider"], Value::Null);
    assert_eq!(record["overflow_retry"], "The prompt is too long.");
    assert_eq!(record["preflight_passes"], 0);
    assert_eq!(record["count"], Value::Null);
    assert!(record.get("budget").is_none());
    assert_eq!(record["rejected"], json!([]));
    let inputs: Value =
        serde_json::from_str(&store.read_blob(record["inputs_hash"].as_str().unwrap()).unwrap().unwrap()).unwrap();
    assert_eq!(inputs["kind"], "serialization_inputs");
    assert_eq!(inputs["version"], 0);
    assert_eq!(inputs["provider_key"], "koboldcpp");
    assert_eq!(inputs["instruct_template_name"], "Raw role labels");
    assert_eq!(inputs["persona_name"], "User");
    assert_eq!(inputs["character_name"], "Assistant");
    assert_eq!(inputs["context_rows"], json!([{"section": "system_prompt", "prefix": "", "enabled": true}]));
    let instruct = snapshot.inputs.instruct.as_ref().unwrap();
    assert_eq!(inputs["instruct_values"].as_object().unwrap().len(), 16);
    assert_eq!(inputs["instruct_values"]["user_prefix"], instruct.user_prefix.as_str());
}

/// Six long user turns over a 1300-token context, so the planned snapshot evicts a run.
fn generate_with_evictions(store: &Store) -> (Chat, String, Snapshot) {
    let mut config = config();
    let mut chat = chat(&mut config, "Be brief.");
    for index in 0..6 {
        add_user_turn(&mut chat, &format!("Message {index} {}", "word ".repeat(40)));
    }
    chat.set_setting(&config, Kind::Connection, "context_size", &json!(1300)).unwrap();
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    let budget =
        ashyo::context::freeze_context_budget(&chat, &config, &inputs, &ashyo::context::ParityDeltas::default())
            .unwrap();
    let snapshot = Snapshot::new(&chat, &config, inputs, budget, RequestType::Completion, None);
    let snapshot = planned(snapshot.unwrap(), &NoCounts);
    let id = record_reply(store, &mut chat, "Done.", &snapshot);
    (chat, id, snapshot)
}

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
    assert_eq!(record_items(&store, &record).len(), snapshot.plan.selected.len());
    let itemization = itemize(&store, &chat, &id);
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let prompt = itemization.prompt.unwrap();
    assert_eq!(prompt.snapshot.plan.rejected, [run.clone()]);
    assert_eq!(RejectionKind::EvictedRange.label(), "Evicted messages");
    assert_eq!(run.strategy.label(), "Evicted oldest-first to fit the context budget.");
    assert_eq!(prompt.snapshot.preflight_passes, snapshot.preflight_passes);
}

#[test]
fn a_recorded_eviction_reads_back_its_policy_and_strategy() {
    let (_, store) = scratch("record-eviction-read-back");
    let (chat, id, _) = generate_with_evictions(&store);
    rewrite_record(&store, &id, |record| {
        let row = &mut record["rejected"][0];
        row["strategy"] = json!("priority");
    });
    let prompt = itemized(&store, &chat, &id);
    let run = &prompt.snapshot.plan.rejected[0];
    assert_eq!((run.policy, run.strategy), (EvictionPolicy::Budget, EvictionStrategy::Priority));
    assert_eq!(run.strategy.label(), "Evicted by priority to fit the context budget.");
}

#[test]
fn a_recorded_eviction_missing_its_kind_policy_or_strategy_reads_back_the_default() {
    for key in ["kind", "policy", "strategy"] {
        let (_, store) = scratch(&format!("record-eviction-missing-{key}"));
        let (chat, id, snapshot) = generate_with_evictions(&store);
        rewrite_record(&store, &id, |record| {
            record["rejected"][0].as_object_mut().unwrap().remove(key);
        });
        let itemization = itemize(&store, &chat, &id);
        assert_eq!(itemization.status, ItemizationStatus::Recorded, "{key}");
        let prompt = itemization.prompt.unwrap();
        let run = &prompt.snapshot.plan.rejected[0];
        assert_eq!((run.policy, run.strategy), (EvictionPolicy::Budget, EvictionStrategy::OldestFirst), "{key}");
        assert_eq!(run.count, snapshot.plan.rejected[0].count, "{key}");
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
    assert!(!record_item_field(&store, &record, "source_id").contains(&json!(skipped.alternates[0].id())));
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
    assert_ne!(record["inputs_hash"], read_record(&store, &second)["inputs_hash"]);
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
    chat.edit_message(&config, &user, "Hello there, friend.").unwrap();
    sweep_chat_context_store(&store, &mut chat, NO_GRACE).unwrap();
    assert_eq!(count_blobs(&store), 5);
    assert_eq!(find_content_blob(&store, "Hello there."), None);
    assert_eq!(record_items(&store, &read_record(&store, &third)).len(), 6);
    assert_eq!(itemized_contents(&store, &chat, &third)[1], "[content unavailable: superseded by a later edit]");
    let itemization = itemize(&store, &chat, &third);
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let items = itemization.prompt.unwrap().items;
    assert_eq!(items.len(), 6);
    assert!(items.iter().all(|item| item.candidate.estimate.value.unwrap() > 0));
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
    assert_eq!(record_ranges(&read_record(&store, &third)), [(1, 1), (5, 5), (3, 3), (6, 8)]);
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
    assert_eq!(record_ranges(&read_record(&store, &fourth)), [(1, 1), (5, 6), (8, 10)]);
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
    let orphan = store.write_blob("Written by a process that then died.").unwrap();
    let blobs = count_blobs(&store);
    write_temp_file(&store.records_dir(), "orphan");
    store.write_record(&first, "{\"version\":0,\"items\":[[1,").unwrap();
    store.write_record(&third, "{\"kind\":\"context_record\",\"version\":99}").unwrap();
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
    assert_eq!(itemized_contents(&store, &chat, &second), ["You are a stern archivist.", "One.", "Two.", "Three."]);
}

#[test]
fn gc_malformed_ranges_abort_blob_gc() {
    let (_, store) = scratch("gc-malformed-ranges");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a stern archivist.");
    add_user_turn(&mut chat, "One.");
    let first = generate(&store, &config, &mut chat, "Two.");
    let orphan = store.write_blob("Unreferenced.").unwrap();
    store.write_record(&first, "{\"version\":0,\"items\":[[1]]}").unwrap();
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
    store.write_record(&first, "{\"version\":1,\"items\":[[1,2]]}").unwrap();
    sweep_chat_context_store(&store, &mut chat, NO_GRACE).unwrap();
    assert!(store.read_blob(&orphan).unwrap().is_some());
    store.write_record(&first, "{\"version\":0,\"items\":[[1,2]]}").unwrap();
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

struct Counts(i64, Method);

impl ProviderCounts for Counts {
    fn count_prompt(&self, _snapshot: &Snapshot) -> Option<(i64, Method)> {
        Some((self.0, self.1))
    }

    fn tokenizer_vocabulary(&self, inputs: &Inputs) -> Option<&'static str> {
        vocabulary_knowing_no_slugs(inputs)
    }
}

/// Estimated through the shipped vocabularies, `provider` counting.
fn freeze_priced(chat: &Chat, config: &Config, provider: &dyn ProviderCounts, budget: Option<Budget>) -> Snapshot {
    let inputs = Inputs::freeze(chat, config).unwrap();
    let snapshot = Snapshot::new(chat, config, inputs, budget, RequestType::Completion, None);
    planned(snapshot.unwrap(), provider)
}

/// Frozen as [`freeze_priced`] freezes it; returns the reply's id and the snapshot.
fn generate_priced(
    store: &Store,
    config: &Config,
    chat: &mut Chat,
    content: &str,
    provider: &dyn ProviderCounts,
    budget: Option<Budget>,
) -> (String, Snapshot) {
    let snapshot = freeze_priced(chat, config, provider, budget);
    (record_reply(store, chat, content, &snapshot), snapshot)
}

fn estimate_total(snapshot: &Snapshot) -> i64 {
    let estimator = estimator(&NoCounts);
    estimator.build_prompt_estimate(snapshot).total
}

/// The text-completions prompt, or the chat-completions messages.
fn request_prompt(snapshot: &Snapshot) -> Value {
    let body: Value = serde_json::from_str(&snapshot.inputs.provider.adapter().encode_request(snapshot)).unwrap();
    match body.get("prompt") {
        Some(prompt) => prompt.clone(),
        None => body["messages"].clone(),
    }
}

/// The prompt an itemization shows, a chat-completions artifact decoded.
fn artifact(prompt: &ItemizedPrompt) -> Value {
    match prompt.snapshot.inputs.protocol {
        Protocol::ChatCompletions => serde_json::from_str(&prompt.artifact).unwrap(),
        Protocol::TextCompletions => json!(prompt.artifact),
    }
}

fn itemize(store: &Store, chat: &Chat, message_id: &str) -> Itemization {
    read_message_itemization(store, chat, message_id, &estimator(&NoCounts)).unwrap()
}

/// The itemized prompt of `message_id`, which must have one.
fn itemized(store: &Store, chat: &Chat, message_id: &str) -> ItemizedPrompt {
    itemize(store, chat, message_id).prompt.unwrap()
}

fn contents(prompt: &ItemizedPrompt) -> Vec<String> {
    prompt.items.iter().map(|item| item.candidate.content.clone()).collect()
}

fn itemized_contents(store: &Store, chat: &Chat, message_id: &str) -> Vec<String> {
    contents(&itemized(store, chat, message_id))
}

fn sum_children(node: &TreeNode) -> i64 {
    node.children.iter().map(|child| child.total).sum()
}

fn tree_child(tree: &TreeNode, kind: TreeNodeKind) -> Option<&TreeNode> {
    tree.children.iter().find(|child| child.kind == kind)
}

fn overheads(tree: &TreeNode) -> Vec<&TreeNode> {
    tree.children.iter().filter(|child| matches!(child.kind, TreeNodeKind::Overhead(_))).collect()
}

fn openrouter_chat(config: &mut Config, model: &str, system_prompt: &str) -> Chat {
    let mut chat = Chat::new(None);
    let patch = settings_patch!(
        connection_provider: Some(Some(openrouter::KEY)),
        system_prompt: Some(Some(system_prompt.to_owned())),
    );
    chat.update_settings(config, &patch).unwrap();
    let patch = settings_patch!(connection_overrides: map(json!({"model": model})));
    chat.update_settings(config, &patch).unwrap();
    chat
}

#[test]
fn itemization_reads_the_record_back_after_a_settings_change() {
    let (_, store) = scratch("itemization-settings-change");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let (first, first_snapshot) = generate_priced(&store, &config, &mut chat, "Well met, traveler.", &NoCounts, None);
    add_user_turn(&mut chat, "Tell me a story.");
    let (second, second_snapshot) = generate_priced(&store, &config, &mut chat, "Once upon a time.", &NoCounts, None);
    stage_instruct(&mut config, json!({"user_prefix": "### Instruction:\n", "assistant_prefix": "### Response:\n"}));
    let rows = json!([
        {"section": "system_prompt"},
        {"section": "persona", "prefix": "Rewritten persona prefix: "},
    ]);
    config.update_item(Kind::ContextTemplate, "Default", &map(json!({"rows": rows}))).unwrap();
    let itemization_1 = itemize(&store, &chat, &first);
    let itemization_2 = itemize(&store, &chat, &second);
    assert_eq!(itemization_1.status, ItemizationStatus::Recorded);
    assert_eq!(itemization_1.message_id, first);
    assert_eq!(itemization_1.turn_id.as_deref(), Some(chat.turns[1].id.as_str()));
    let prompt_1 = itemization_1.prompt.unwrap();
    let prompt_2 = itemization_2.prompt.unwrap();
    assert_eq!(prompt_1.snapshot.request_type, RequestType::Completion);
    assert_eq!(prompt_1.snapshot.inputs.provider, koboldcpp::KEY);
    assert_eq!(prompt_1.snapshot.inputs.protocol, Protocol::TextCompletions);
    assert_eq!(artifact(&prompt_1), request_prompt(&first_snapshot));
    assert_eq!(artifact(&prompt_2), request_prompt(&second_snapshot));
    let text = &prompt_2.artifact;
    assert!(text.contains("User:"));
    assert!(text.contains("You are a concise storyteller."));
    assert!(!text.contains("### Instruction:"));
    assert!(!text.contains("Rewritten persona prefix:"));
    let tree = &prompt_2.tree;
    let group = tree_child(tree, TreeNodeKind::Items).unwrap();
    assert_eq!(tree.total, estimate_total(&second_snapshot));
    assert_eq!(sum_children(tree), tree.total);
    assert_eq!(sum_children(group), group.total);
    assert_eq!(tree.method, Method::ByteClasses);
    let kinds: Vec<&TreeNodeKind> = tree.children.iter().map(|child| &child.kind).collect();
    assert_eq!(
        kinds,
        [
            &TreeNodeKind::Items,
            &TreeNodeKind::Overhead(Overhead::StoryString),
            &TreeNodeKind::Overhead(Overhead::FillerMessage),
            &TreeNodeKind::Overhead(Overhead::GenerationPrefix)
        ]
    );
    assert_eq!(
        contents(&prompt_2),
        ["You are a concise storyteller.", "Hello there.", "Well met, traveler.", "Tell me a story."]
    );
    assert_eq!(prompt_2.items.len(), 4);
    for item in &prompt_2.items {
        let estimate = item.candidate.estimate;
        assert_eq!(estimate.unit, Unit::Tokens);
        assert!(estimate.value.unwrap() > 0);
        assert_eq!(estimate.method, Method::ByteClasses);
    }
    let sum: i64 = prompt_2.items.iter().map(|item| item.candidate.estimate.value.unwrap()).sum();
    assert_eq!(sum, group.total);
    assert_eq!(itemization_2.status.label(), "Recorded");
    assert_eq!(prompt_2.snapshot.request_type.label(), "Send");
    assert_eq!(prompt_2.snapshot.inputs.provider.label(), "KoboldCPP");
    assert_eq!(prompt_2.snapshot.inputs.protocol.label(), "Text Completions");
    assert_eq!(tree.method.label(), "Byte classes");
    let labels: Vec<&str> = overheads(tree).iter().map(|node| node.kind.label()).collect();
    assert_eq!(labels, ["Story string", "Filler message", "Generation prefix"]);
    let headers: Vec<&str> = prompt_2.items.iter().map(|item| item.presentation.header.as_str()).collect();
    assert_eq!(headers, ["System prompt", "Turn 1 · User", "Turn 2 · Assistant", "Turn 3 · User"]);
    let samplers = &prompt_2.snapshot.inputs.samplers;
    assert!(samplers.iter().any(|(key, value)| key == "max_length" && value.is_number()));
}

#[test]
fn itemization_marks_content_whose_blob_is_gone() {
    let (_, store) = scratch("itemization-markers");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    let user = add_user_turn(&mut chat, "Hello there.");
    generate(&store, &config, &mut chat, "Well met, traveler.");
    add_user_turn(&mut chat, "Tell me a story.");
    let (message, snapshot) = generate_priced(&store, &config, &mut chat, "Once upon a time.", &NoCounts, None);
    store.delete_blob(&hash_context_content("Hello there.")).unwrap();
    chat.edit_message(&config, &user, "Hello there, friend.").unwrap();
    assert_eq!(itemized_contents(&store, &chat, &message)[1], "[content unavailable: superseded by a later edit]");
    delete_message(&mut chat, &user);
    assert_eq!(itemized_contents(&store, &chat, &message)[1], "[content unavailable: message deleted]");
    let prompt = itemized(&store, &chat, &message);
    assert_eq!(prompt.items.len(), 4);
    assert_eq!(prompt.tree.total, estimate_total(&snapshot));
    store.delete_blob(&hash_context_content("You are a concise storyteller.")).unwrap();
    assert_eq!(itemized_contents(&store, &chat, &message)[0], "[content unavailable]");
}

#[test]
fn itemization_is_unavailable_for_a_human_message() {
    let (_, store) = scratch("itemization-human");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    let user = add_user_turn(&mut chat, "Hello there.");
    generate(&store, &config, &mut chat, "Well met, traveler.");
    let itemization = itemize(&store, &chat, &user);
    assert_eq!(itemization.status, ItemizationStatus::Unavailable);
    assert_eq!(itemization.status.label(), "Not recorded");
    assert_eq!(itemization.turn_id, None);
    assert!(itemization.prompt.is_none());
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
    let itemization = itemize(&store, &chat, &id);
    assert_eq!(itemization.status, ItemizationStatus::InMemory);
    assert_eq!(itemization.status.label(), "This session only");
    assert_eq!(itemization.turn_id.as_deref(), Some(chat.turns[1].id.as_str()));
    let prompt = itemization.prompt.unwrap();
    assert_eq!(artifact(&prompt), request_prompt(&snapshot));
    assert_eq!(prompt.items.len(), 2);
    delete_message(&mut chat, &id);
    assert!(chat.prompt_snapshots.is_empty());
    assert_eq!(itemize(&store, &chat, &id).status, ItemizationStatus::Unavailable);
}

#[test]
fn itemization_falls_back_to_memory_when_the_record_does_not_read_back() {
    let (_, store) = scratch("itemization-unreadable");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let (message, snapshot) = generate_priced(&store, &config, &mut chat, "Well met, traveler.", &NoCounts, None);
    chat.prompt_snapshots.insert(message.clone(), snapshot.clone());
    let unknown = "00000000-0000-4000-8000-0000000000ff";
    store.write_record(unknown, "{\"kind\":\"context_record\",\"version\":99,\"items\":[[1,2]]}").unwrap();
    assert_eq!(itemize(&store, &chat, unknown).status, ItemizationStatus::Unavailable);
    assert_eq!(itemize(&store, &chat, &message).status, ItemizationStatus::Recorded);
    let record = read_record(&store, &message);
    store.delete_blob(record["inputs_hash"].as_str().unwrap()).unwrap();
    let itemization = itemize(&store, &chat, &message);
    assert_eq!(itemization.status, ItemizationStatus::InMemory);
    assert_eq!(itemization.turn_id.as_deref(), Some(chat.turns[1].id.as_str()));
    assert_eq!(artifact(&itemization.prompt.unwrap()), request_prompt(&snapshot));
    chat.prompt_snapshots.clear();
    assert_eq!(itemize(&store, &chat, &message).status, ItemizationStatus::Unavailable);
}

/// Each alternate's prompt snapshot is held in memory; returns the turn's and alternates' ids.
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
    chat.change_message(&first, |message| *message = Message::Model(replacement)).unwrap();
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
    let (message, snapshot) = generate_priced(&store, &config, &mut chat, "Mount Everest.", &NoCounts, None);
    let itemization = itemize(&store, &chat, &message);
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let prompt = itemization.prompt.unwrap();
    let inputs = &prompt.snapshot.inputs;
    let tree = &prompt.tree;
    let envelope = tree_child(tree, TreeNodeKind::Overhead(Overhead::MessageEnvelope)).unwrap();
    assert_eq!(inputs.protocol, Protocol::ChatCompletions);
    assert_eq!(inputs.protocol.label(), "Chat Completions");
    assert_eq!(inputs.provider.label(), "OpenRouter");
    assert_eq!(inputs.model.as_deref(), Some("test/model-1"));
    assert_eq!(inputs.instruct_template, None);
    assert_eq!(artifact(&prompt), request_prompt(&snapshot));
    assert_eq!(contents(&prompt), ["Answer in one sentence.", "What is the tallest mountain?"]);
    assert_eq!(overheads(tree).len(), 1);
    assert_eq!(envelope.kind.label(), "Message envelope");
    assert_eq!(TreeNodeKind::Overhead(Overhead::RequestOverhead).label(), "Request overhead");
    assert_eq!(envelope.method.label(), "Fixed template overhead");
    assert_eq!(tree.method.label(), "Mixed");
}

#[test]
fn a_chat_completions_record_freezes_no_instruct_values() {
    let (_, store) = scratch("itemization-no-instruct-values");
    let mut config = config();
    let mut chat = openrouter_chat(&mut config, "test/model-1", "Answer in one sentence.");
    add_user_turn(&mut chat, "What is the tallest mountain?");
    let message = generate(&store, &config, &mut chat, "Mount Everest.");
    let record = read_record(&store, &message);
    let blob = store.read_blob(record["inputs_hash"].as_str().unwrap()).unwrap().unwrap();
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
    assert_eq!(read_record(&store, &second)["inputs_hash"], read_record(&store, &first)["inputs_hash"]);
}

#[test]
fn a_measured_root_reconciles_through_a_remainder() {
    let (_, store) = scratch("itemization-measured-root");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let counts = Counts(1234, Method::TokenCount);
    let (message, _) = generate_priced(&store, &config, &mut chat, "Well met, traveler.", &counts, None);
    let prompt = itemized(&store, &chat, &message);
    let tree = &prompt.tree;
    let remainder = tree_child(tree, TreeNodeKind::Remainder).unwrap();
    assert_eq!(tree.total, 1234);
    assert_eq!(tree.method, Method::TokenCount);
    assert_eq!(tree.tier, Tier::Measured);
    assert_eq!(tree.tier.label(), "Measured");
    let TreeNodeKind::Root { description: Some(description) } = &tree.kind else {
        panic!("a measured root describes its reconciliation");
    };
    assert!(description.contains("backend counted 1234"));
    assert_eq!(tree.confidence, 1.0);
    assert_eq!(sum_children(tree), 1234);
    assert_eq!(remainder.method, Method::Remainder);
    assert_eq!(remainder.method.label(), "Remainder");
    assert_eq!(remainder.kind.label(), "Envelope overhead");
    assert_eq!(remainder.tier, Tier::Measured);
    assert_eq!(remainder.confidence, 1.0);
    let group = tree_child(tree, TreeNodeKind::Items).unwrap();
    assert_eq!(sum_children(group), group.total);
    for child in &group.children {
        let TreeNodeKind::Item { index, .. } = child.kind else {
            panic!("the items group holds items");
        };
        assert_eq!(Some(child.total), prompt.items[index].candidate.estimate.value);
    }
}

#[test]
fn the_estimate_path_carries_no_remainder() {
    let (_, store) = scratch("itemization-estimate-path");
    let mut config = config();
    let mut chat = openrouter_chat(&mut config, "test/model-1", "Answer in one sentence.");
    add_user_turn(&mut chat, "What is the tallest mountain?");
    let message = generate(&store, &config, &mut chat, "Mount Everest.");
    let tree = itemized(&store, &chat, &message).tree;
    assert!(tree_child(&tree, TreeNodeKind::Remainder).is_none());
    assert_eq!(tree.kind, TreeNodeKind::Root { description: None });
    assert_eq!(sum_children(&tree), tree.total);
    assert_eq!(tree.tier, Tier::Estimated);
    assert_eq!(tree.confidence, 0.5);
    assert!(tree_child(&tree, TreeNodeKind::Overhead(Overhead::MessageEnvelope)).is_some());
}

#[test]
fn tokenized_items_carry_a_bounded_remainder() {
    let (_, store) = scratch("itemization-tokenized");
    let mut config = config();
    let mut chat =
        openrouter_chat(&mut config, "meta-llama/llama-3.1-8b-instruct", "You are a concise, imaginative storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let counts = Counts(40, Method::Tokenizer);
    let (message, _) = generate_priced(&store, &config, &mut chat, "Well met.", &counts, None);
    let tree = itemized(&store, &chat, &message).tree;
    let remainder = tree_child(&tree, TreeNodeKind::Remainder).unwrap();
    assert_eq!(tree.method, Method::Tokenizer);
    assert_eq!(tree.tier, Tier::Counted);
    let TreeNodeKind::Root { description: Some(description) } = &tree.kind else {
        panic!("a counted root describes its reconciliation");
    };
    assert!(description.contains("Ashyo counted"));
    assert_eq!(tree.confidence, 0.9);
    assert_eq!(sum_children(&tree), tree.total);
    assert_eq!(remainder.confidence, 0.9);
    let group = tree_child(&tree, TreeNodeKind::Items).unwrap();
    assert_eq!(group.tier, Tier::Counted);
    for item in &group.children {
        assert_eq!(item.method, Method::Tokenizer);
    }
    assert_eq!(tree_child(&tree, TreeNodeKind::Overhead(Overhead::MessageEnvelope)).unwrap().tier, Tier::Estimated);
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
    let (message, _) = generate_priced(&store, &config, &mut chat, "Once upon a time.", &counts, None);
    let overview = itemized(&store, &chat, &message).overview;
    let categories = &overview.categories;
    assert_eq!(Overview::LABEL, "Total tokens in prompt");
    assert_eq!(overview.total, 1234);
    assert_eq!(overview.tier, Tier::Measured);
    let keys: Vec<OverviewKey> = categories.iter().map(|category| category.key).collect();
    assert_eq!(
        keys,
        [
            OverviewKey::TemplateScaffolding,
            OverviewKey::Category(Category::SystemPrompt),
            OverviewKey::Category(Category::Injections),
            OverviewKey::Category(Category::ChatHistory)
        ]
    );
    let labels: Vec<&str> = keys.iter().map(|key| key.label()).collect();
    assert_eq!(labels, ["Envelope overhead", "System prompt", "Injections", "Chat history"]);
    assert_eq!((categories[1].count, categories[2].count, categories[3].count), (None, Some(0), Some(3)));
    assert!(categories.iter().all(|category| category.tier == Tier::Estimated));
    let sum: i64 = categories.iter().map(|category| category.total).sum();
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
        record_item_field(&store, &read_record(&store, &message), "provenance").iter().map(Value::to_string).collect();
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
    let itemization = itemize(&store, &chat, &message);
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let items = itemization.prompt.unwrap().items;
    assert_eq!(items.len(), 2);
    for item in &items {
        let provenance = &item.candidate.provenance;
        assert_eq!(provenance.tier.as_deref(), Some("early"));
        assert_eq!(provenance.trigger, Trigger::Always);
        assert_eq!(provenance.dependencies, ["lore-1", "lore-2"]);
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
        let itemization = itemize(&store, &chat, &message);
        assert_eq!(itemization.status, ItemizationStatus::Recorded, "{key}");
        let collectors: Vec<Collector> =
            itemization.prompt.unwrap().items.iter().map(|item| item.candidate.provenance.collector).collect();
        assert_eq!(collectors, [Collector::SystemPrompt], "{key}");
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
    assert_eq!(itemized(&store, &chat, &message).items.len(), 1);
}

#[test]
fn provenance_labels_its_collector_and_trigger() {
    let (_, store) = scratch("itemization-provenance");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let message = generate(&store, &config, &mut chat, "Well met, traveler.");
    let itemization = itemize(&store, &chat, &message);
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let items = itemization.prompt.unwrap().items;
    let system = &items[0].candidate.provenance;
    let transcript = &items[1].candidate.provenance;
    assert_eq!(
        *system,
        Provenance {
            collector: Collector::SystemPrompt,
            trigger: Trigger::Always,
            tier: None,
            dependencies: Vec::new()
        }
    );
    assert_eq!(system.collector.label(), "System prompt");
    assert_eq!(system.trigger.label(), "Always included");
    assert_eq!(transcript.collector, Collector::Transcript);
    assert_eq!(transcript.collector.label(), "Chat history");
}

#[test]
fn the_recorded_budget_survives_reconfiguration() {
    let (_, store) = scratch("itemization-budget");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let budget = Some(Budget::new(8192, 512, 0));
    let (message, _) = generate_priced(&store, &config, &mut chat, "Well met, traveler.", &NoCounts, budget);
    chat.set_setting(&config, Kind::Connection, "context_size", &json!(2048)).unwrap();
    let itemization = itemize(&store, &chat, &message);
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let prompt = itemization.prompt.unwrap();
    let budget = prompt.budget.unwrap();
    assert_eq!(budget.budget, Budget::new(8192, 512, 0));
    assert_eq!(budget.budget.effective, 7680);
    let rows = budget.rows();
    let labels: Vec<&str> = rows.iter().map(|row| row.label).collect();
    assert_eq!(labels, ["Context size", "Generation reserve", "Estimator margin", "Effective budget", "Remaining"]);
    assert!(rows.iter().all(|row| !row.description.is_empty()));
    assert_eq!(budget.used, prompt.tree.total);
    assert_eq!(budget.remaining, 7680 - budget.used);
    assert_eq!(rows[4].value, budget.remaining);
    assert!(!budget.over);
}

#[test]
fn an_absent_budget_reads_back_as_none() {
    let (_, store) = scratch("itemization-no-budget");
    let mut config = config();
    let mut chat = chat(&mut config, "No budget here.");
    add_user_turn(&mut chat, "Anything at all.");
    let message = generate(&store, &config, &mut chat, "A reply.");
    let itemization = itemize(&store, &chat, &message);
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let prompt = itemization.prompt.unwrap();
    assert_eq!(prompt.budget, None);
    assert!(prompt.tree.total > 0);
}

#[test]
fn the_measured_count_round_trips_through_the_record() {
    let (_, store) = scratch("itemization-count");
    let mut config = config();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    add_user_turn(&mut chat, "Hello there.");
    let counts = Counts(4321, Method::TokenCount);
    let (message, _) = generate_priced(&store, &config, &mut chat, "A reply.", &counts, None);
    let itemization = itemize(&store, &chat, &message);
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let count = itemization.prompt.unwrap().snapshot.measured_count.unwrap();
    assert_eq!(count, Estimate::measured(4321, Method::TokenCount));
    assert_eq!(count.method.label(), "Backend token count");
    assert_eq!((count.confidence, count.unit), (1.0, Unit::Tokens));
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
    for item in &itemized(&store, &chat, &message).items {
        assert_eq!(item.candidate.estimate.unit, Unit::Tokens);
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
    let itemization = itemize(&store, &chat, &message);
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let prompt = itemization.prompt.unwrap();
    let count = prompt.snapshot.measured_count.unwrap();
    assert_eq!((count.unit, count.value), (Unit::Tokens, Some(4321)));
    assert_eq!(prompt.items.len(), 2);
    for item in &prompt.items {
        assert_eq!(item.candidate.estimate.unit, Unit::Tokens);
        assert!(item.candidate.estimate.value.unwrap() > 0);
    }
}

#[test]
fn example_messages_itemize_with_their_eviction_and_overview() {
    let (_, store) = scratch("itemization-examples");
    let mut config = config();
    let rows = json!([{"section": "system_prompt"}, {"section": "character"}]);
    config.update_item(Kind::ContextTemplate, "Default", &map(json!({"rows": rows}))).unwrap();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    chat.set_setting(&config, Kind::Character, "example_messages", &json!(["{{user}}: An example?"])).unwrap();
    add_user_turn(&mut chat, "Hello.");
    let message = generate(&store, &config, &mut chat, "A reply.");
    let prompt = itemized(&store, &chat, &message);
    let item =
        |kind: CandidateKind| &prompt.items.iter().find(|item| item.candidate.kind == kind).unwrap().presentation;
    let example = item(CandidateKind::CharacterExampleMessages);
    assert_eq!(example.eviction.label(), "Eviction: On overflow");
    assert_eq!(example.header, "Character · Example Messages · User");
    assert_eq!(example.origin.label(), "Context Template");
    assert_eq!(item(CandidateKind::ChatMessage).eviction.label(), "Eviction: On overflow");
    assert_eq!(item(CandidateKind::ChatMessage).origin.label(), "Chat history");
    assert_eq!(item(CandidateKind::SystemPrompt).eviction.label(), "Eviction: Never");
    let categories = &prompt.overview.categories;
    let injections =
        categories.iter().find(|category| category.key == OverviewKey::Category(Category::Injections)).unwrap();
    assert_eq!(injections.count, Some(2));
    let labels: Vec<&str> = injections.children.iter().map(|child| child.kind.overview_label()).collect();
    assert_eq!(labels, ["Character description", "Example messages"]);
    assert_eq!(injections.total, injections.children.iter().map(|child| child.total).sum::<i64>());
}

#[test]
fn a_priority_eviction_round_trips_through_the_record() {
    let (_, store) = scratch("record-priority-eviction");
    let mut config = config();
    let rows = json!([{"section": "system_prompt"}, {"section": "character"}]);
    config.update_item(Kind::ContextTemplate, "Default", &map(json!({"rows": rows}))).unwrap();
    let mut chat = chat(&mut config, "You are a concise storyteller.");
    let example = "User: Any rooms left?\nNyx: One, upstairs, with a window over the pass. It \
                   creaks in the wind, but the stove is good and the blankets are thick.";
    chat.set_setting(&config, Kind::Character, "example_messages", &json!([example])).unwrap();
    populate_long_transcript(&mut chat, 4);
    let total = estimate_total(&freeze_priced(&chat, &config, &NoCounts, None));
    let budget = Budget::new(total + 1024 - 20, 1024, 0);
    let (message, snapshot) = generate_priced(&store, &config, &mut chat, "A reply.", &NoCounts, Some(budget));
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
    let itemization = itemize(&store, &chat, &message);
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let rejected = itemization.prompt.unwrap().snapshot.plan.rejected;
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0].strategy, EvictionStrategy::Priority);
    assert_eq!(rejected[0].strategy.label(), "Evicted by priority to fit the context budget.");
}

/// One token per `per` characters of the text-completions rendering, rounded up.
struct PromptCounter(usize);

impl ProviderCounts for PromptCounter {
    fn count_prompt(&self, snapshot: &Snapshot) -> Option<(i64, Method)> {
        let prompt = snapshot.inputs.render_text_completions_prompt(&snapshot.plan.selected_items(), false)?;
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
    chat.set_setting(&config, Kind::Connection, "context_size", &json!(1200)).unwrap();
    chat.set_setting(&config, Kind::TextCompletions, "max_tokens", &json!(1024)).unwrap();
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    let budget =
        ashyo::context::freeze_context_budget(&chat, &config, &inputs, &ashyo::context::ParityDeltas::default())
            .unwrap();
    let (message, snapshot) = generate_priced(&store, &config, &mut chat, "A reply.", &PromptCounter(3), budget);
    assert!(snapshot.preflight_passes >= 2);
    let record = read_record(&store, &message);
    assert_eq!(record["preflight_passes"], snapshot.preflight_passes);
    let itemization = itemize(&store, &chat, &message);
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    assert_eq!(itemization.prompt.unwrap().snapshot.preflight_passes, snapshot.preflight_passes);
}
