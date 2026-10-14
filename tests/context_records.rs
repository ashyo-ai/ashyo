use std::fs;
use std::path::{Path, PathBuf};

use ashyo::chat::{Chat, Database, Message, Turn};
use ashyo::config::Protocol;
use ashyo::config::{Config, Kind};
use ashyo::context::{
    Budget, Category, Collector, Estimate, EvictionPolicy, EvictionStrategy, Itemization, ItemizationStatus,
    ItemizedPrompt, Method, OverviewKey, Provenance, ProviderCounts, RejectionKind, RequestType, Snapshot, Transcript,
    Trigger, Unit, hash_context_content, read_message_itemization,
};
use ashyo::prompt::{CandidateKind, Inputs};
use ashyo::provider::koboldcpp;
use rusqlite::params;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::chats;
use crate::estimate;
use crate::json;
use crate::scratch;
use crate::transcript;

use chats::{chat, openrouter_chat, stage_instruct};
use estimate::{NoCounts, estimator, vocabulary_knowing_no_slugs};
use json::map;
use transcript::{add_user_turn, model_message, populate_long_transcript};

fn scratch(name: &str) -> PathBuf {
    let dir = scratch::dir(name);
    fs::create_dir_all(&dir).unwrap();
    dir.join("chat.db")
}

fn config() -> Config {
    chats::config(json!([{"section": "system_prompt"}]))
}

fn planned(
    chat: &Chat,
    config: &Config,
    (request_type, skipped_turn): (RequestType, Option<&str>),
    provider: &dyn ProviderCounts,
    budget: Option<Budget>,
) -> Snapshot {
    let inputs = Inputs::freeze(chat, config).unwrap();
    let transcript = Transcript::new(chat, skipped_turn, None);
    let mut snapshot =
        Snapshot::frame((chat, &transcript), config, inputs, budget, request_type, skipped_turn).unwrap();
    estimator(provider).plan_prompt_snapshot(&mut snapshot, &transcript, None, false).unwrap();
    snapshot
}

fn freeze(chat: &Chat, config: &Config, request_type: RequestType, skipped_turn: Option<&str>) -> Snapshot {
    planned(chat, config, (request_type, skipped_turn), &NoCounts, None)
}

fn database(store: &Path) -> Database {
    Database::open(store).unwrap().unwrap()
}

fn connection(store: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(store).unwrap()
}

fn record_reply(store: &Path, chat: &mut Chat, content: &str, snapshot: &Snapshot) -> String {
    let message = model_message(chat, content);
    let id = message.id.clone();
    chat.register_turn(Turn::new(Message::Model(message)));
    chat.keep_snapshot(&id, snapshot.clone());
    chat.save(store).unwrap();
    id
}

fn generate(store: &Path, config: &Config, chat: &mut Chat, content: &str) -> String {
    let snapshot = freeze(chat, config, RequestType::Completion, None);
    record_reply(store, chat, content, &snapshot)
}

fn generate_swipe(store: &Path, config: &Config, chat: &mut Chat, content: &str) -> String {
    let turn_id = chat.tail_turn().unwrap().id.clone();
    let snapshot = freeze(chat, config, RequestType::CompletionSwipe, Some(&turn_id));
    let message = model_message(chat, content);
    let id = message.id.clone();
    chat.append_message(&turn_id, Message::Model(message)).unwrap();
    chat.keep_snapshot(&id, snapshot);
    chat.save(store).unwrap();
    id
}

fn delete_message(chat: &mut Chat, id: &str) {
    chat.delete_message(id).unwrap();
}

fn delete_and_sweep(store: &Path, chat: &mut Chat, ids: &[&str]) {
    for id in ids {
        delete_message(chat, id);
    }
    chat.save(store).unwrap();
    ashyo::chat::sweep(store, &chat.id).unwrap();
}

fn orphan_text(store: &Path, chat: &mut Chat, text: &str) -> String {
    let id = add_user_turn(chat, text);
    chat.save(store).unwrap();
    delete_message(chat, &id);
    chat.save(store).unwrap();
    hash_context_content(text)
}

fn read_record(store: &Path, message_id: &str) -> Value {
    database(store).record(message_id).unwrap().unwrap()
}

fn record_data(store: &Path, message_id: &str) -> String {
    let sql = "SELECT data FROM record WHERE id = (SELECT record FROM message WHERE id = ?1)";
    let id = Uuid::parse_str(message_id).unwrap();
    connection(store).query_row(sql, [id.as_bytes()], |row| row.get(0)).unwrap()
}

fn write_record(store: &Path, message_id: &str, data: &str) {
    let sql = "UPDATE record SET data = ?2 WHERE id = (SELECT record FROM message WHERE id = ?1)";
    let id = Uuid::parse_str(message_id).unwrap();
    assert_eq!(connection(store).execute(sql, params![id.as_bytes(), data]).unwrap(), 1);
}

fn delete_record(store: &Path, message_id: &str) {
    let sql = "DELETE FROM record WHERE id = (SELECT record FROM message WHERE id = ?1)";
    let id = Uuid::parse_str(message_id).unwrap();
    assert_eq!(connection(store).execute(sql, [id.as_bytes()]).unwrap(), 1);
}

fn rewrite_record(store: &Path, message_id: &str, rewrite: impl Fn(&mut Map<String, Value>)) {
    let mut record = read_record(store, message_id);
    rewrite(record.as_object_mut().unwrap());
    write_record(store, message_id, &record.to_string());
}

fn record_ranges(record: &Value) -> Vec<(u64, u64)> {
    record["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|range| (range[0].as_u64().unwrap(), range[1].as_u64().unwrap()))
        .collect()
}

fn all_items(store: &Path) -> Vec<(u64, Value)> {
    database(store).items(1, i64::MAX as u64).unwrap()
}

fn log_seqs(store: &Path) -> Vec<u64> {
    all_items(store).into_iter().map(|(seq, _)| seq).collect()
}

fn count_log_entries(store: &Path) -> usize {
    all_items(store).len()
}

fn record_items(store: &Path, record: &Value) -> Vec<Value> {
    let database = database(store);
    let items = record_ranges(record).into_iter().flat_map(|(from, to)| database.items(from, to).unwrap());
    items.map(|(_, entry)| entry).collect()
}

fn record_item_field(store: &Path, record: &Value, key: &str) -> Vec<Value> {
    record_items(store, record).iter().map(|item| item[key].clone()).collect()
}

fn rewrite_item_log(store: &Path, rewrite: impl Fn(&mut Map<String, Value>)) {
    let connection = connection(store);
    for (seq, mut entry) in all_items(store) {
        rewrite(entry.as_object_mut().unwrap());
        let sql = "UPDATE item SET entry = ?2 WHERE seq = ?1";
        connection.execute(sql, params![seq as i64, entry.to_string()]).unwrap();
    }
}

fn count_rows(store: &Path, table: &str) -> usize {
    let sql = format!("SELECT count(*) FROM {table}");
    connection(store).query_row(&sql, [], |row| row.get::<_, i64>(0)).unwrap() as usize
}

fn count_texts(store: &Path) -> usize {
    count_rows(store, "text")
}

fn record_ids(store: &Path) -> Vec<String> {
    let connection = connection(store);
    let mut statement = connection.prepare("SELECT id FROM message WHERE record IN (SELECT id FROM record)").unwrap();
    let ids = statement.query_map([], |row| row.get::<_, Vec<u8>>(0)).unwrap();
    let mut ids: Vec<String> = ids.map(|id| Uuid::from_slice(&id.unwrap()).unwrap().to_string()).collect();
    ids.sort();
    ids
}

fn sorted(mut ids: Vec<&str>) -> Vec<String> {
    ids.sort();
    ids.into_iter().map(str::to_owned).collect()
}

fn text(store: &Path, hash: &str) -> Option<String> {
    database(store).text(hash).unwrap()
}

fn find_content_blob(store: &Path, content: &str) -> Option<String> {
    text(store, &hash_context_content(content))
}

fn delete_text(store: &Path, hash: &str) {
    let sql = "DELETE FROM text WHERE hash = unhex(?1)";
    assert_eq!(connection(store).execute(sql, [hash]).unwrap(), 1);
}

#[test]
fn the_content_hash_is_sha256() {
    assert_eq!(hash_context_content(""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    assert_eq!(hash_context_content("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
}

#[test]
fn record_send_first_generation() {
    let store = scratch("record-first");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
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
    assert_eq!(count_texts(&store), 4, "the system prompt, the message, the reply and the inputs");
    let item = &record_items(&store, &record)[1];
    assert_eq!(text(&store, item["content_hash"].as_str().unwrap()).unwrap(), "Hello there.");
    assert!(item["estimate"]["value"].as_i64().unwrap() > 0);
    assert_eq!(item["estimate"]["method"], "byte_classes");
}

#[test]
fn record_writes_the_snapshot_and_its_frozen_inputs() {
    let store = scratch("record-snapshot");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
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
    let inputs: Value = serde_json::from_str(&text(&store, record["inputs_hash"].as_str().unwrap()).unwrap()).unwrap();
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

fn generate_with_evictions(store: &Path) -> (Chat, String, Snapshot) {
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("Be brief."));
    for index in 0..6 {
        add_user_turn(&mut chat, &format!("Message {index} {}", "word ".repeat(40)));
    }
    chat.set_setting(&config, Kind::Connection, "context_size", &json!(1300)).unwrap();
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    let budget =
        ashyo::context::freeze_context_budget(&chat, &config, &inputs, &ashyo::context::ParityDeltas::default())
            .unwrap();
    let snapshot = planned(&chat, &config, (RequestType::Completion, None), &NoCounts, budget);
    let id = record_reply(store, &mut chat, "Done.", &snapshot);
    (chat, id, snapshot)
}

#[test]
fn record_writes_the_budget_and_evictions() {
    let store = scratch("record-budget");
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
    assert_eq!(prompt.snapshot.plan.rejected, std::slice::from_ref(&run));
    assert_eq!(RejectionKind::EvictedRange.label(), "Evicted messages");
    assert_eq!(run.strategy.label(), "Evicted oldest-first to fit the context budget.");
    assert_eq!(prompt.snapshot.preflight_passes, snapshot.preflight_passes);
}

#[test]
fn a_recorded_eviction_reads_back_its_policy_and_strategy() {
    let store = scratch("record-eviction-read-back");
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
fn an_eviction_missing_a_field_reads_back_the_default() {
    for key in ["kind", "policy", "strategy"] {
        let store = scratch(&format!("record-eviction-missing-{key}"));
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
    let store = scratch("record-overlap");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
    add_user_turn(&mut chat, "Hello there.");
    let first = generate(&store, &config, &mut chat, "Well met, traveler.");
    add_user_turn(&mut chat, "Tell me a story.");
    let second = generate(&store, &config, &mut chat, "Once upon a time.");
    let record_1 = read_record(&store, &first);
    let record_2 = read_record(&store, &second);
    assert_eq!(count_log_entries(&store), 4);
    assert_eq!(record_ranges(&record_2), [(1, 4)]);
    assert_eq!(record_1["inputs_hash"], record_2["inputs_hash"]);
    assert_eq!(count_texts(&store), 6, "each text once");
}

#[test]
fn record_swipe_skips_its_own_turn() {
    let store = scratch("record-swipe");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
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
    let store = scratch("record-settings-change");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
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
fn record_of_a_message_in_no_turn_writes_nothing() {
    let store = scratch("record-no-turn");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
    add_user_turn(&mut chat, "Hello there.");
    let snapshot = freeze(&chat, &config, RequestType::Completion, None);
    chat.keep_snapshot("nowhere", snapshot);
    chat.save(&store).unwrap();
    assert_eq!(count_rows(&store, "record"), 0);
}

#[test]
fn gc_record_collects_deleted_messages() {
    let store = scratch("gc-records");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
    add_user_turn(&mut chat, "Hello there.");
    let first = generate(&store, &config, &mut chat, "Well met, traveler.");
    add_user_turn(&mut chat, "Tell me a story.");
    let second = generate(&store, &config, &mut chat, "Once upon a time.");
    add_user_turn(&mut chat, "And then?");
    let third = generate(&store, &config, &mut chat, "The dragon woke.");
    assert_eq!(log_seqs(&store), [1, 2, 3, 4, 5, 6]);
    assert_eq!(count_texts(&store), 8);
    assert_eq!(count_rows(&store, "record"), 3);
    delete_and_sweep(&store, &mut chat, &[&second]);
    assert_eq!(count_rows(&store, "record"), 2);
    assert_eq!(record_ids(&store), sorted(vec![&first, &third]));
}

#[test]
fn gc_blob_scrubs_deleted_message_content() {
    let store = scratch("gc-deleted-content");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
    add_user_turn(&mut chat, "Hello there.");
    generate(&store, &config, &mut chat, "Well met, traveler.");
    add_user_turn(&mut chat, "Tell me a story.");
    let second = generate(&store, &config, &mut chat, "Once upon a time.");
    add_user_turn(&mut chat, "And then?");
    let third = generate(&store, &config, &mut chat, "The dragon woke.");
    delete_and_sweep(&store, &mut chat, &[&second]);
    assert_eq!(count_texts(&store), 7);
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
    let store = scratch("gc-superseded-content");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
    let user = add_user_turn(&mut chat, "Hello there.");
    generate(&store, &config, &mut chat, "Well met, traveler.");
    add_user_turn(&mut chat, "Tell me a story.");
    let second = generate(&store, &config, &mut chat, "Once upon a time.");
    add_user_turn(&mut chat, "And then?");
    let third = generate(&store, &config, &mut chat, "The dragon woke.");
    delete_and_sweep(&store, &mut chat, &[&second]);
    chat.edit_message(&config, &user, "Hello there, friend.").unwrap();
    delete_and_sweep(&store, &mut chat, &[]);
    assert_eq!(count_texts(&store), 7);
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
    let store = scratch("gc-compaction");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a terse chronicler."));
    add_user_turn(&mut chat, "First question.");
    let first = generate(&store, &config, &mut chat, "First answer.");
    add_user_turn(&mut chat, "Second question.");
    let second = generate(&store, &config, &mut chat, "Second answer.");
    stage_instruct(&mut config, json!({"user_prefix": "### User\n"}));
    add_user_turn(&mut chat, "Third question.");
    let third = generate(&store, &config, &mut chat, "Third answer.");
    assert_eq!(log_seqs(&store), [1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(record_ranges(&read_record(&store, &third)), [(1, 1), (5, 5), (3, 3), (6, 8)]);
    delete_and_sweep(&store, &mut chat, &[&first, &second]);
    assert_eq!(log_seqs(&store), [1, 3, 5, 6, 7, 8]);
    assert_eq!(count_texts(&store), 6);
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
fn gc_crash_uninterpretable_record_aborts_blob_gc() {
    let store = scratch("gc-crash");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a stern archivist."));
    add_user_turn(&mut chat, "One.");
    let first = generate(&store, &config, &mut chat, "Two.");
    add_user_turn(&mut chat, "Three.");
    let second = generate(&store, &config, &mut chat, "Four.");
    add_user_turn(&mut chat, "Five.");
    let third = generate(&store, &config, &mut chat, "Six.");
    let orphan = orphan_text(&store, &mut chat, "Written by a process that then died.");
    let texts = count_texts(&store);
    write_record(&store, &first, "{\"version\":0,\"items\":[[1,");
    write_record(&store, &third, "{\"kind\":\"context_record\",\"version\":99}");
    delete_and_sweep(&store, &mut chat, &[]);
    assert_eq!(count_texts(&store), texts);
    assert_eq!(log_seqs(&store), [1, 2, 3, 4, 5, 6]);
    assert!(text(&store, &orphan).is_some());
    assert_eq!(record_ids(&store), sorted(vec![&second, &third]));
    delete_record(&store, &third);
    delete_and_sweep(&store, &mut chat, &[]);
    assert_eq!(text(&store, &orphan), None);
    assert_eq!(log_seqs(&store), [1, 2, 3, 4]);
    assert_eq!(count_texts(&store), 8);
    assert_eq!(record_ranges(&read_record(&store, &second)), [(1, 4)]);
    assert_eq!(itemized_contents(&store, &chat, &second), ["You are a stern archivist.", "One.", "Two.", "Three."]);
}

#[test]
fn gc_malformed_ranges_abort_blob_gc() {
    let store = scratch("gc-malformed-ranges");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a stern archivist."));
    add_user_turn(&mut chat, "One.");
    let first = generate(&store, &config, &mut chat, "Two.");
    let orphan = orphan_text(&store, &mut chat, "Unreferenced.");
    write_record(&store, &first, "{\"version\":0,\"items\":[[1]]}");
    delete_and_sweep(&store, &mut chat, &[]);
    assert!(text(&store, &orphan).is_some());
    assert_eq!(log_seqs(&store), [1, 2]);
    assert_eq!(record_ids(&store), [first]);
}

#[test]
fn gc_only_version_zero_is_understood() {
    let store = scratch("gc-version");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a stern archivist."));
    add_user_turn(&mut chat, "One.");
    let first = generate(&store, &config, &mut chat, "Two.");
    let orphan = orphan_text(&store, &mut chat, "Unreferenced.");
    write_record(&store, &first, "{\"version\":1,\"items\":[[1,2]]}");
    delete_and_sweep(&store, &mut chat, &[]);
    assert!(text(&store, &orphan).is_some());
    write_record(&store, &first, "{\"version\":0,\"items\":[[1,2]]}");
    delete_and_sweep(&store, &mut chat, &[]);
    assert_eq!(text(&store, &orphan), None);
    assert_eq!(log_seqs(&store), [1, 2]);
}

struct Counts(i64, Method);

impl ProviderCounts for Counts {
    fn count_prompt(&self, _snapshot: &Snapshot) -> Option<(i64, Method)> {
        Some((self.0, self.1))
    }

    fn tokenizer_vocabulary(&self, inputs: &Inputs) -> Option<&'static str> {
        vocabulary_knowing_no_slugs(inputs)
    }
}

fn freeze_priced(chat: &Chat, config: &Config, provider: &dyn ProviderCounts, budget: Option<Budget>) -> Snapshot {
    planned(chat, config, (RequestType::Completion, None), provider, budget)
}

fn generate_priced(
    store: &Path,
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

fn request_prompt(snapshot: &Snapshot) -> Value {
    let body: Value = serde_json::from_str(&snapshot.inputs.provider.adapter().encode_request(snapshot)).unwrap();
    match body.get("prompt") {
        Some(prompt) => prompt.clone(),
        None => body["messages"].clone(),
    }
}

fn artifact(prompt: &ItemizedPrompt) -> Value {
    match prompt.snapshot.inputs.protocol {
        Protocol::ChatCompletions => serde_json::from_str(&prompt.artifact).unwrap(),
        Protocol::TextCompletions => json!(prompt.artifact),
    }
}

fn itemize(store: &Path, chat: &Chat, message_id: &str) -> Itemization {
    let database = Database::open(store).unwrap();
    read_message_itemization(database.as_ref(), chat, message_id, &estimator(&NoCounts)).unwrap()
}

fn itemized(store: &Path, chat: &Chat, message_id: &str) -> ItemizedPrompt {
    itemize(store, chat, message_id).prompt.unwrap()
}

fn contents(prompt: &ItemizedPrompt) -> Vec<String> {
    prompt.items.iter().map(|item| item.candidate.content.clone()).collect()
}

fn itemized_contents(store: &Path, chat: &Chat, message_id: &str) -> Vec<String> {
    contents(&itemized(store, chat, message_id))
}

#[test]
fn itemization_reads_the_record_back_after_a_settings_change() {
    let store = scratch("itemization-settings-change");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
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
    assert_eq!(prompt_2.overview.total, estimate_total(&second_snapshot));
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
    assert_eq!(itemization_2.status.label(), "Recorded");
    assert_eq!(prompt_2.snapshot.request_type.label(), "Send");
    assert_eq!(prompt_2.snapshot.inputs.provider.label(), "KoboldCPP");
    assert_eq!(prompt_2.snapshot.inputs.protocol.label(), "Text Completions");
    let headers: Vec<&str> = prompt_2.items.iter().map(|item| item.presentation.header.as_str()).collect();
    assert_eq!(headers, ["System prompt", "Turn 1 · User", "Turn 2 · Assistant", "Turn 3 · User"]);
    let samplers = &prompt_2.snapshot.inputs.samplers;
    assert!(samplers.iter().any(|(key, value)| key == "max_length" && value.is_number()));
}

#[test]
fn itemization_marks_content_whose_blob_is_gone() {
    let store = scratch("itemization-markers");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
    let user = add_user_turn(&mut chat, "Hello there.");
    generate(&store, &config, &mut chat, "Well met, traveler.");
    add_user_turn(&mut chat, "Tell me a story.");
    let (message, snapshot) = generate_priced(&store, &config, &mut chat, "Once upon a time.", &NoCounts, None);
    delete_text(&store, &hash_context_content("Hello there."));
    chat.edit_message(&config, &user, "Hello there, friend.").unwrap();
    assert_eq!(itemized_contents(&store, &chat, &message)[1], "[content unavailable: superseded by a later edit]");
    delete_message(&mut chat, &user);
    assert_eq!(itemized_contents(&store, &chat, &message)[1], "[content unavailable: message deleted]");
    let prompt = itemized(&store, &chat, &message);
    assert_eq!(prompt.items.len(), 4);
    assert_eq!(prompt.overview.total, estimate_total(&snapshot));
    delete_text(&store, &hash_context_content("You are a concise storyteller."));
    assert_eq!(itemized_contents(&store, &chat, &message)[0], "[content unavailable]");
}

#[test]
fn itemization_is_unavailable_for_a_human_message() {
    let store = scratch("itemization-human");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
    let user = add_user_turn(&mut chat, "Hello there.");
    generate(&store, &config, &mut chat, "Well met, traveler.");
    let itemization = itemize(&store, &chat, &user);
    assert_eq!(itemization.status, ItemizationStatus::Unavailable);
    assert_eq!(itemization.status.label(), "Not recorded");
    assert!(itemization.prompt.is_none());
}

#[test]
fn itemization_shows_an_unrecorded_prompt_held_in_memory() {
    let store = scratch("itemization-in-memory");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("Temporary."));
    add_user_turn(&mut chat, "No record for this one.");
    let snapshot = freeze(&chat, &config, RequestType::Completion, None);
    let message = model_message(&chat, "Held in memory only.");
    let id = message.id.clone();
    chat.register_turn(Turn::new(Message::Model(message)));
    chat.prompt_snapshots.insert(id.clone(), snapshot.clone());
    let itemization = itemize(&store, &chat, &id);
    assert_eq!(itemization.status, ItemizationStatus::InMemory);
    assert_eq!(itemization.status.label(), "This session only");
    let prompt = itemization.prompt.unwrap();
    assert_eq!(artifact(&prompt), request_prompt(&snapshot));
    assert_eq!(prompt.items.len(), 2);
    delete_message(&mut chat, &id);
    assert!(chat.prompt_snapshots.is_empty());
    assert_eq!(itemize(&store, &chat, &id).status, ItemizationStatus::Unavailable);
}

#[test]
fn itemization_falls_back_to_memory_for_an_unreadable_record() {
    let store = scratch("itemization-unreadable");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
    add_user_turn(&mut chat, "Hello there.");
    let (message, snapshot) = generate_priced(&store, &config, &mut chat, "Well met, traveler.", &NoCounts, None);
    assert_eq!(itemize(&store, &chat, &message).status, ItemizationStatus::Recorded);
    let record = read_record(&store, &message);
    delete_text(&store, record["inputs_hash"].as_str().unwrap());
    let itemization = itemize(&store, &chat, &message);
    assert_eq!(itemization.status, ItemizationStatus::InMemory);
    assert_eq!(artifact(&itemization.prompt.unwrap()), request_prompt(&snapshot));
    write_record(&store, &message, "{\"kind\":\"context_record\",\"version\":99,\"items\":[[1,2]]}");
    assert_eq!(itemize(&store, &chat, &message).status, ItemizationStatus::InMemory);
    chat.prompt_snapshots.clear();
    assert_eq!(itemize(&store, &chat, &message).status, ItemizationStatus::Unavailable);
}

fn chat_holding_snapshots(config: &mut Config) -> (Chat, String, [String; 2]) {
    let mut chat = chat(config, koboldcpp::KEY, Some("You are a concise storyteller."));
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
            message.content = "Greetings, friend.".to_owned().into();
        }
    })
    .unwrap();
    assert_eq!(held(&chat), [second]);
}

#[test]
fn itemization_reads_back_a_chat_completions_record() {
    let store = scratch("itemization-chat-completions");
    let mut config = config();
    let mut chat = openrouter_chat(&mut config, "test/model-1", Some("Answer in one sentence."));
    add_user_turn(&mut chat, "What is the tallest mountain?");
    let (message, snapshot) = generate_priced(&store, &config, &mut chat, "Mount Everest.", &NoCounts, None);
    let itemization = itemize(&store, &chat, &message);
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let prompt = itemization.prompt.unwrap();
    let inputs = &prompt.snapshot.inputs;
    assert_eq!(inputs.protocol, Protocol::ChatCompletions);
    assert_eq!(inputs.protocol.label(), "Chat Completions");
    assert_eq!(inputs.provider.label(), "OpenRouter");
    assert_eq!(inputs.model.as_deref(), Some("test/model-1"));
    assert_eq!(inputs.instruct_template, None);
    assert_eq!(artifact(&prompt), request_prompt(&snapshot));
    assert_eq!(contents(&prompt), ["Answer in one sentence.", "What is the tallest mountain?"]);
}

#[test]
fn a_chat_completions_record_freezes_no_instruct_values() {
    let store = scratch("itemization-no-instruct-values");
    let mut config = config();
    let mut chat = openrouter_chat(&mut config, "test/model-1", Some("Answer in one sentence."));
    add_user_turn(&mut chat, "What is the tallest mountain?");
    let message = generate(&store, &config, &mut chat, "Mount Everest.");
    let record = read_record(&store, &message);
    let blob = text(&store, record["inputs_hash"].as_str().unwrap()).unwrap();
    let inputs: Value = serde_json::from_str(&blob).unwrap();
    assert_eq!(inputs["instruct_values"], json!({}));
    assert!(!inputs["context_rows"].as_array().unwrap().is_empty());
    assert_eq!(inputs["squash_system_messages"], true);
    assert_eq!(inputs["prompt_post_processing"], "none");
    assert_eq!(inputs["instruct_template_name"], Value::Null);
}

#[test]
fn chat_completions_inputs_are_immune_to_instruct_template_edits() {
    let store = scratch("itemization-template-edits");
    let mut config = config();
    let mut chat = openrouter_chat(&mut config, "test/model-1", Some("Answer in one sentence."));
    add_user_turn(&mut chat, "What is the tallest mountain?");
    let first = generate(&store, &config, &mut chat, "Mount Everest.");
    add_user_turn(&mut chat, "And the deepest ocean trench?");
    stage_instruct(&mut config, json!({"assistant_prefix": "### Reply:\n"}));
    let second = generate(&store, &config, &mut chat, "The Mariana Trench.");
    assert_eq!(read_record(&store, &second)["inputs_hash"], read_record(&store, &first)["inputs_hash"]);
}

#[test]
fn an_item_log_entry_writes_its_provenance() {
    let store = scratch("record-provenance");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
    add_user_turn(&mut chat, "Hello there.");
    let message = generate(&store, &config, &mut chat, "Well met, traveler.");
    let provenances: Vec<String> =
        record_item_field(&store, &read_record(&store, &message), "provenance").iter().map(Value::to_string).collect();
    assert_eq!(
        provenances,
        [
            r#"{"collector":"system_prompt","trigger":{"kind":"always"}}"#,
            r#"{"collector":"transcript","trigger":{"kind":"always"}}"#,
        ]
    );
}

#[test]
fn an_item_log_entrys_provenance_reads_back() {
    let store = scratch("record-provenance-read-back");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
    add_user_turn(&mut chat, "Hello there.");
    let message = generate(&store, &config, &mut chat, "Well met, traveler.");
    let itemization = itemize(&store, &chat, &message);
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let items = itemization.prompt.unwrap().items;
    assert_eq!(items.len(), 2);
    for item in &items {
        assert_eq!(item.candidate.provenance.trigger, Trigger::Always);
    }
}

#[test]
fn an_entry_missing_a_provenance_field_does_not_read_back() {
    for key in ["collector", "trigger"] {
        let store = scratch(&format!("record-provenance-missing-{key}"));
        let mut config = config();
        let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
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
fn an_entry_with_an_unknown_trigger_does_not_read_back() {
    let store = scratch("record-provenance-unknown-trigger");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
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
    let store = scratch("itemization-provenance");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
    add_user_turn(&mut chat, "Hello there.");
    let message = generate(&store, &config, &mut chat, "Well met, traveler.");
    let itemization = itemize(&store, &chat, &message);
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let items = itemization.prompt.unwrap().items;
    let system = &items[0].candidate.provenance;
    let transcript = &items[1].candidate.provenance;
    assert_eq!(*system, Provenance { collector: Collector::SystemPrompt, trigger: Trigger::Always });
    assert_eq!(system.collector.label(), "System prompt");
    assert_eq!(system.trigger.label(), "Always included");
    assert_eq!(transcript.collector, Collector::Transcript);
    assert_eq!(transcript.collector.label(), "Chat history");
}

#[test]
fn the_recorded_budget_survives_reconfiguration() {
    let store = scratch("itemization-budget");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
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
    assert_eq!(budget.used, prompt.overview.total);
    assert_eq!(budget.remaining, 7680 - budget.used);
    assert_eq!(rows[4].value, budget.remaining);
    assert!(!budget.over);
}

#[test]
fn an_absent_budget_reads_back_as_none() {
    let store = scratch("itemization-no-budget");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("No budget here."));
    add_user_turn(&mut chat, "Anything at all.");
    let message = generate(&store, &config, &mut chat, "A reply.");
    let itemization = itemize(&store, &chat, &message);
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let prompt = itemization.prompt.unwrap();
    assert_eq!(prompt.budget, None);
    assert!(prompt.overview.total > 0);
}

#[test]
fn the_measured_count_round_trips_through_the_record() {
    let store = scratch("itemization-count");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
    add_user_turn(&mut chat, "Hello there.");
    let counts = Counts(4321, Method::TokenCount);
    let (message, _) = generate_priced(&store, &config, &mut chat, "A reply.", &counts, None);
    let itemization = itemize(&store, &chat, &message);
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let count = itemization.prompt.unwrap().snapshot.measured_count.unwrap();
    assert_eq!(count, Estimate::measured(4321, Method::TokenCount));
    assert_eq!(count.method.label(), "Backend token count");
    assert_eq!(count.unit, Unit::Tokens);
    assert_eq!(
        read_record(&store, &message)["count"].to_string(),
        r#"{"unit":"tokens","value":4321,"method":"token_count"}"#
    );
}

#[test]
fn an_item_log_entry_writes_its_estimate_with_its_unit() {
    let store = scratch("record-estimate-unit");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
    add_user_turn(&mut chat, "Hello there.");
    let message = generate(&store, &config, &mut chat, "Well met, traveler.");
    let estimates = record_item_field(&store, &read_record(&store, &message), "estimate");
    assert_eq!(estimates.len(), 2);
    for estimate in &estimates {
        let keys: Vec<&String> = estimate.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["unit", "value", "method"]);
        assert_eq!(estimate["unit"], "tokens");
    }
    for item in &itemized(&store, &chat, &message).items {
        assert_eq!(item.candidate.estimate.unit, Unit::Tokens);
    }
}

#[test]
fn an_estimate_missing_its_unit_reads_back_in_tokens() {
    let store = scratch("record-estimate-missing-unit");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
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
    let store = scratch("itemization-examples");
    let mut config = config();
    let rows = json!([{"section": "system_prompt"}, {"section": "character"}]);
    config.update_item(Kind::ContextTemplate, "Default", &map(json!({"rows": rows}))).unwrap();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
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
    let store = scratch("record-priority-eviction");
    let mut config = config();
    let rows = json!([{"section": "system_prompt"}, {"section": "character"}]);
    config.update_item(Kind::ContextTemplate, "Default", &map(json!({"rows": rows}))).unwrap();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
    let example = "User: Any rooms left?\nNyx: One, upstairs, with a window over the pass. It \
                   creaks in the wind, but the stove is good and the blankets are thick.";
    chat.set_setting(&config, Kind::Character, "example_messages", &json!([example])).unwrap();
    populate_long_transcript(&mut chat, 4);
    let total = estimate_total(&freeze_priced(&chat, &config, &NoCounts, None));
    let budget = Budget::new(total + 1024 - 20, 1024, 0);
    let (message, snapshot) = generate_priced(&store, &config, &mut chat, "A reply.", &NoCounts, Some(budget));
    let run = &snapshot.plan.rejected[0];
    let text = record_data(&store, &message);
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

#[test]
fn lore_items_and_their_evictions_round_trip_through_the_record() {
    let store = scratch("record-lore");
    let mut config = config();
    let rows = json!([{"section": "system_prompt"}, {"section": "lore_late"}]);
    config.update_item(Kind::ContextTemplate, "Default", &map(json!({"rows": rows}))).unwrap();
    let road = "The road beyond the village climbs past the quarry, the shrine and the burned watchtower.";
    let entries = json!([
        {"comment": "Mill", "keys": ["mill"], "priority": 1, "position": "after_char", "content": "It burned."},
        {"comment": "Road", "constant": true, "position": "after_char", "content": road}
    ]);
    config.create_item(Kind::LoreBook, None, "World", &map(json!({"entries": entries}))).unwrap();
    config.update_item(Kind::Character, "Assistant", &map(json!({"lore_book": "World"}))).unwrap();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
    add_user_turn(&mut chat, "Tell me about the mill.");
    let total = estimate_total(&freeze_priced(&chat, &config, &NoCounts, None));
    let budget = Budget::new(total + 1024 - 5, 1024, 0);
    let (message, snapshot) = generate_priced(&store, &config, &mut chat, "A reply.", &NoCounts, Some(budget));
    let record = read_record(&store, &message);
    let lore = record_items(&store, &record).into_iter().find(|item| item["kind"] == "lore_late").unwrap();
    assert_eq!(lore["lore"], json!({"entry": 0, "label": "Mill"}));
    assert_eq!(lore["provenance"], json!({"collector": "lore_book", "trigger": {"kind": "matched", "key": "mill"}}));
    let estimate = snapshot.plan.rejected[0].entries[0].estimate;
    assert_eq!(
        record["rejected"][0]["entries"],
        json!([{"header": "Lore (late) · Road", "estimate": estimate}]),
        "{record}"
    );
    let prompt = itemized(&store, &chat, &message);
    let item = prompt.items.iter().find(|item| item.candidate.kind == CandidateKind::LoreLate).unwrap();
    assert_eq!(item.presentation.header, "Lore (late) · Mill");
    assert_eq!(item.candidate.provenance.trigger.label(), "Matched “mill”");
    assert_eq!(prompt.snapshot.plan.rejected, snapshot.plan.rejected);
}

struct PromptCounter(usize);

impl ProviderCounts for PromptCounter {
    fn count_prompt(&self, snapshot: &Snapshot) -> Option<(i64, Method)> {
        let prompt =
            snapshot.inputs.render_text_completions_prompt(&snapshot.plan.selected_items(), snapshot.request_type)?;
        let count = prompt.chars().count().div_ceil(self.0) as i64;
        Some((count, Method::TokenCount))
    }
}

#[test]
fn the_preflight_passes_reach_the_itemization() {
    let store = scratch("record-preflight-passes");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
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

#[test]
fn a_reply_moved_before_its_record_is_written_keeps_the_record_under_its_copy() {
    let store = scratch("record-moved-unwritten");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
    let user = add_user_turn(&mut chat, "Hello there.");
    let snapshot = freeze(&chat, &config, RequestType::Completion, None);
    let message = model_message(&chat, "Well met, traveler.");
    let reply = message.id.clone();
    chat.register_turn(Turn::new(Message::Model(message)));
    chat.keep_snapshot(&reply, snapshot);
    let user_turn = chat.message_turn(&user).unwrap().id.clone();
    let elsewhere = Message::Model(model_message(&chat, "Elsewhere."));
    chat.register_reply(Turn { parent: Some(user_turn), ..Turn::new(elsewhere) });
    let reply_turn = chat.message_turn(&reply).unwrap().id.clone();
    chat.move_turn(&reply_turn, 0).unwrap();
    let copy = chat.path()[0].alternates[0].id().to_owned();
    assert!(copy != reply && chat.find_message(&reply).is_err(), "the reply was copied and its original dropped");
    chat.save(&store).unwrap();
    let reloaded = Chat::load(&store, &config).unwrap();
    assert_eq!(itemize(&store, &reloaded, &copy).status, ItemizationStatus::Recorded);
}

#[test]
fn a_copy_keeps_its_record_when_its_original_is_deleted_before_the_write() {
    let store = scratch("record-copy-origin-deleted");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
    add_user_turn(&mut chat, "Hello there.");
    let first = generate(&store, &config, &mut chat, "Well met, traveler.");
    generate_swipe(&store, &config, &mut chat, "Greetings, traveler.");
    let reply_turn = chat.message_turn(&first).unwrap().id.clone();
    add_user_turn(&mut chat, "Tell me a story.");
    let elsewhere = Message::Model(model_message(&chat, "Elsewhere."));
    chat.register_reply(Turn { parent: Some(reply_turn.clone()), ..Turn::new(elsewhere) });
    chat.save(&store).unwrap();
    let story = chat.tail_turn().unwrap().id.clone();
    chat.move_turn(&story, 1).unwrap();
    let copy = chat.path()[2].alternates[0].id().to_owned();
    assert!(copy != first && chat.find_turn(&reply_turn).is_ok(), "the reply was copied and its original kept");
    delete_message(&mut chat, &first);
    chat.save(&store).unwrap();
    let reloaded = Chat::load(&store, &config).unwrap();
    assert_eq!(itemize(&store, &reloaded, &copy).status, ItemizationStatus::Recorded);
}

#[test]
fn a_swept_unreadable_record_leaves_its_message_pointing_nowhere() {
    let store = scratch("gc-unreadable-pointer");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a stern archivist."));
    add_user_turn(&mut chat, "One.");
    let first = generate(&store, &config, &mut chat, "Two.");
    write_record(&store, &first, "{}");
    delete_and_sweep(&store, &mut chat, &[]);
    add_user_turn(&mut chat, "Three.");
    let second = generate(&store, &config, &mut chat, "Four.");
    assert_eq!(read_record(&store, &second)["message_id"], second.as_str());
    assert_eq!(database(&store).record(&first).unwrap(), None, "not the next record to take the swept one's place");
}

#[test]
fn a_reply_kept_twice_before_its_write_writes_one_record() {
    let store = scratch("record-kept-twice");
    let mut config = config();
    let mut chat = chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller."));
    add_user_turn(&mut chat, "Hello there.");
    let snapshot = freeze(&chat, &config, RequestType::Completion, None);
    let message = model_message(&chat, "Well met");
    let id = message.id.clone();
    chat.register_turn(Turn::new(Message::Model(message)));
    chat.keep_snapshot(&id, snapshot);
    chat.keep_snapshot(&id, freeze(&chat, &config, RequestType::CompletionContinue, None));
    chat.save(&store).unwrap();
    assert_eq!(count_rows(&store, "record"), 1);
    assert_eq!(read_record(&store, &id)["request_type"], "completion_continue");
}
