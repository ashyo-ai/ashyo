use std::sync::Arc;

use ashyo::chat::{Chat, Records, Store, Turn};
use ashyo::config::Protocol;
use ashyo::config::{Config, Kind};
use ashyo::context::{
    Budget, Estimate, Itemization, ItemizationStatus, ItemizedPrompt, LoreBudget, LoreRolls, Method, ParityDeltas,
    ProviderCounts, RequestType, SkipReason, Snapshot, estimate_token_weight, freeze_context_budget,
    hash_context_content, measure_token_weight, read_message_itemization,
};
use ashyo::prompt::{CandidateKind, Inputs, OutletFeed, Placement, Role};
use ashyo::provider::koboldcpp;
use ashyo::runtime::Runtime;
use rusqlite::params;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::bundle;
use crate::chats;
use crate::estimate;
use crate::json;
use crate::scratch;
use crate::staging;
use crate::transcript;

use bundle::sorted;
use chats::{chat, openrouter_chat, stage_context, stage_instruct};
use estimate::{DenseCounts, NoCounts, estimator, placed};
use json::map;
use staging::live_chat;
use transcript::{add_model_turn, add_user_turn, model_message, populate_long_transcript};

fn config() -> Config {
    chats::config(&json!([{"section": "system_prompt"}]))
}

fn save(runtime: &Runtime, chat: &mut Chat) {
    runtime.with_chat(&chat.id, |open| open.clone_from(chat)).unwrap();
    assert_eq!(runtime.flush(), Vec::<String>::new());
    *chat = live_chat(runtime, &chat.id);
}

fn reopen(runtime: &Runtime, chat: &mut Chat) {
    runtime.close_chat(&chat.id).unwrap();
    *chat = runtime.open_chat(&chat.id).unwrap();
}

fn registered(name: &str, made: Chat) -> (Runtime, Store, Chat) {
    let runtime = scratch::runtime(name);
    let mut chat = Chat { id: runtime.create_chat(None, false), ..made };
    chat.mark_modified();
    save(&runtime, &mut chat);
    let store = Store::unsynced(scratch::listed(&runtime, &chat.id).unwrap().path);
    (runtime, store, chat)
}

fn scratch_chat(name: &str, system_prompt: Option<&str>) -> (Runtime, Store, Config, Chat) {
    let mut config = config();
    let (runtime, store, chat) = registered(name, chat(&mut config, koboldcpp::KEY, system_prompt));
    (runtime, store, config, chat)
}

fn storyteller(name: &str) -> (Runtime, Store, Config, Chat) {
    scratch_chat(name, Some("You are a concise storyteller."))
}

fn planned(
    chat: &Chat,
    config: &Config,
    (request_type, skipped_turn): (RequestType, Option<Uuid>),
    provider: &dyn ProviderCounts,
    budget: Option<Budget>,
) -> Snapshot {
    let generation = (request_type, skipped_turn);
    let (mut snapshot, transcript) = estimate::frame(chat, config, budget, generation, LoreRolls::default());
    estimator(provider).plan_prompt_snapshot(&mut snapshot, &transcript, None, false).unwrap();
    snapshot
}

fn freeze(chat: &Chat, config: &Config, request_type: RequestType, skipped_turn: Option<Uuid>) -> Snapshot {
    planned(chat, config, (request_type, skipped_turn), &NoCounts, None)
}

fn records(store: &Store) -> Records {
    store.records().unwrap().unwrap()
}

fn connection(store: &Store) -> rusqlite::Connection {
    rusqlite::Connection::open(store.path()).unwrap()
}

fn record_reply(runtime: &Runtime, chat: &mut Chat, content: &str, snapshot: &Snapshot) -> Uuid {
    let id = add_model_turn(chat, content);
    chat.keep_snapshot(id, snapshot.clone());
    save(runtime, chat);
    id
}

fn generate(runtime: &Runtime, config: &Config, chat: &mut Chat, content: &str) -> Uuid {
    let snapshot = freeze(chat, config, RequestType::Completion, None);
    record_reply(runtime, chat, content, &snapshot)
}

fn exchange(runtime: &Runtime, config: &Config, chat: &mut Chat, said: &str, reply: &str) -> Uuid {
    add_user_turn(chat, said);
    generate(runtime, config, chat, reply)
}

fn generate_swipe(runtime: &Runtime, config: &Config, chat: &mut Chat, content: &str) -> Uuid {
    let turn_id = chat.tail_turn().unwrap().id;
    let snapshot = freeze(chat, config, RequestType::CompletionSwipe, Some(turn_id));
    let message = model_message(chat, content);
    let id = message.id;
    chat.append_message(turn_id, message).unwrap();
    chat.keep_snapshot(id, snapshot);
    save(runtime, chat);
    id
}

fn remove_messages(runtime: &Runtime, store: &Store, chat: &mut Chat, ids: &[Uuid]) {
    save(runtime, chat);
    let connection = connection(store);
    let bytes = |id: Uuid| id.as_bytes().to_vec();
    for &id in ids {
        let turn = chat.message_turn(id).unwrap();
        let (turn, parent) = (bytes(turn.id), turn.parent.map(bytes));
        connection.execute("UPDATE turn SET parent = ?1 WHERE parent = ?2", params![parent, turn]).unwrap();
        connection.execute("DELETE FROM message WHERE turn = ?1", [&turn]).unwrap();
        connection.execute("DELETE FROM turn WHERE id = ?1", [&turn]).unwrap();
    }
    reopen(runtime, chat);
}

fn sweep(runtime: &Runtime, store: &Store, chat: &mut Chat) {
    save(runtime, chat);
    store.sweep(&chat.id).unwrap();
}

fn orphan_text(runtime: &Runtime, chat: &mut Chat, text: &str) -> String {
    let id = add_user_turn(chat, text);
    save(runtime, chat);
    let turn = chat.message_turn(id).unwrap().id;
    chat.change_message(turn, id, |message, now| message.edit(String::new(), now)).unwrap();
    save(runtime, chat);
    hash_context_content(text)
}

fn read_record(store: &Store, message_id: Uuid) -> Value {
    records(store).record(message_id).unwrap().unwrap()
}

fn write_record(store: &Store, message_id: Uuid, data: &str) {
    let sql = "UPDATE record SET data = ?2 WHERE id = (SELECT record FROM message WHERE id = ?1)";
    assert_eq!(connection(store).execute(sql, params![message_id.as_bytes(), data]).unwrap(), 1);
}

fn delete_record(store: &Store, message_id: Uuid) {
    let sql = "DELETE FROM record WHERE id = (SELECT record FROM message WHERE id = ?1)";
    assert_eq!(connection(store).execute(sql, [message_id.as_bytes()]).unwrap(), 1);
}

fn record_ranges(record: &Value) -> Vec<(u64, u64)> {
    record["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|range| (range[0].as_u64().unwrap(), range[1].as_u64().unwrap()))
        .collect()
}

fn all_items(store: &Store) -> Vec<(u64, Value)> {
    records(store).items(1, i64::MAX as u64).unwrap()
}

fn log_seqs(store: &Store) -> Vec<u64> {
    all_items(store).into_iter().map(|(seq, _)| seq).collect()
}

fn count_log_entries(store: &Store) -> usize {
    all_items(store).len()
}

fn record_items(store: &Store, record: &Value) -> Vec<Value> {
    let records = records(store);
    let items = record_ranges(record).into_iter().flat_map(|(from, to)| records.items(from, to).unwrap());
    items.map(|(_, entry)| entry).collect()
}

fn record_item_field(store: &Store, record: &Value, key: &str) -> Vec<Value> {
    record_items(store, record).iter().map(|item| item[key].clone()).collect()
}

fn count_rows(store: &Store, table: &str) -> usize {
    let sql = format!("SELECT count(*) FROM {table}");
    connection(store).query_row(&sql, [], |row| row.get::<_, i64>(0)).unwrap() as usize
}

fn count_texts(store: &Store) -> usize {
    count_rows(store, "text")
}

fn record_ids(store: &Store) -> Vec<Uuid> {
    let connection = connection(store);
    let mut statement = connection.prepare("SELECT id FROM message WHERE record IN (SELECT id FROM record)").unwrap();
    let ids = statement.query_map([], |row| row.get::<_, Vec<u8>>(0)).unwrap();
    let mut ids: Vec<Uuid> = ids.map(|id| Uuid::from_slice(&id.unwrap()).unwrap()).collect();
    ids.sort();
    ids
}

fn text(store: &Store, hash: &str) -> Option<String> {
    records(store).text(hash).unwrap()
}

fn find_content_blob(store: &Store, content: &str) -> Option<String> {
    text(store, &hash_context_content(content))
}

fn delete_text(store: &Store, hash: &str) {
    let sql = "DELETE FROM text WHERE hash = unhex(?1)";
    assert_eq!(connection(store).execute(sql, [hash]).unwrap(), 1);
}

#[test]
fn the_content_hash_is_xxh3_128() {
    assert_eq!(hash_context_content(""), "99aa06d3014798d86001c324468d497f");
    assert_eq!(hash_context_content("abc"), "06b05ab6733a618578af5f94892f3950");
}

#[test]
fn every_texts_key_is_its_hash_and_a_load_keeps_that_hash_with_the_message() {
    let (runtime, store, mut chat) = registered("text-keys", Chat::new(None));
    for said in ["Hello there.", "Hello there.", ""] {
        add_user_turn(&mut chat, said);
    }
    add_model_turn(&mut chat, "General Kenobi.");
    save(&runtime, &mut chat);
    let keys: Vec<String> = (connection(&store).prepare("SELECT lower(hex(hash)) FROM text").unwrap())
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(keys.len(), 2, "one row for each distinct non-empty text");
    for key in &keys {
        assert_eq!(hash_context_content(&text(&store, key).unwrap()), *key);
    }
    reopen(&runtime, &mut chat);
    for message in chat.turns.iter().flat_map(|turn| &turn.alternates) {
        assert_eq!(message.content.hex(), hash_context_content(&message.content), "{:?}", message.content.as_str());
    }
}

#[test]
fn record_send_first_generation() {
    let (runtime, store, config, mut chat) = storyteller("record-first");
    add_user_turn(&mut chat, "Hello there.");
    let message = generate(&runtime, &config, &mut chat, "Well met, traveler.");
    let record = read_record(&store, message);
    assert_eq!(record_ranges(&record), [(1, 2)]);
    assert_eq!(count_log_entries(&store), 2);
    assert_eq!(record_item_field(&store, &record, "kind"), ["system_prompt", "chat_message"]);
    assert_eq!(count_texts(&store), 4, "the system prompt, the message, the reply and the inputs");
    let item = &record_items(&store, &record)[1];
    assert_eq!(text(&store, item["content_hash"].as_str().unwrap()).unwrap(), "Hello there.");
}

#[test]
fn record_send_overlapping_window_appends_only_new() {
    let (runtime, store, config, mut chat) = storyteller("record-overlap");
    let first = exchange(&runtime, &config, &mut chat, "Hello there.", "Well met, traveler.");
    let second = exchange(&runtime, &config, &mut chat, "Tell me a story.", "Once upon a time.");
    let record_1 = read_record(&store, first);
    let record_2 = read_record(&store, second);
    assert_eq!(count_log_entries(&store), 4);
    assert_eq!(record_ranges(&record_2), [(1, 4)]);
    assert_eq!(record_1["inputs_hash"], record_2["inputs_hash"]);
    assert_eq!(count_texts(&store), 6, "each text once");
}

#[test]
fn record_swipe_skips_its_own_turn() {
    let (runtime, store, config, mut chat) = storyteller("record-swipe");
    exchange(&runtime, &config, &mut chat, "Hello there.", "Well met, traveler.");
    exchange(&runtime, &config, &mut chat, "Tell me a story.", "Once upon a time.");
    let skipped = chat.tail_turn().unwrap().clone();
    let message = generate_swipe(&runtime, &config, &mut chat, "In a land far away.");
    let record = read_record(&store, message);
    assert_eq!(record["request_type"], "completion_swipe");
    assert_eq!(record["skipped_turn_id"], skipped.id.to_string());
    assert_eq!(record["turn_id"], skipped.id.to_string());
    assert!(!record_item_field(&store, &record, "source_id").contains(&json!(skipped.alternates[0].id)));
    assert_eq!(count_log_entries(&store), 4);
}

#[test]
fn record_settings_change_forks_affected_items() {
    let (runtime, store, mut config, mut chat) = storyteller("record-settings-change");
    let first = exchange(&runtime, &config, &mut chat, "Hello there.", "Well met, traveler.");
    let second = exchange(&runtime, &config, &mut chat, "Tell me a story.", "Once upon a time.");
    generate_swipe(&runtime, &config, &mut chat, "In a land far away.");
    stage_instruct(&mut config, json!({"user_prefix": "### User\n"}));
    let fourth = generate(&runtime, &config, &mut chat, "The end.");
    let record = read_record(&store, fourth);
    let tail = &chat.turns[3];
    assert_eq!(count_log_entries(&store), 7);
    assert_eq!(record_ranges(&record), [(1, 1), (5, 5), (3, 3), (6, 7)]);
    assert_ne!(record["inputs_hash"], read_record(&store, second)["inputs_hash"]);
    assert_eq!(
        record_item_field(&store, &record, "source_id"),
        [
            chat.id.clone(),
            chat.turns[0].alternates[0].id.to_string(),
            chat.turns[1].alternates[0].id.to_string(),
            chat.turns[2].alternates[0].id.to_string(),
            tail.active().unwrap().id.to_string(),
        ]
    );
    assert_eq!(record_ranges(&read_record(&store, first)), [(1, 2)]);
}

#[test]
fn record_of_a_message_in_no_turn_writes_nothing() {
    let (runtime, store, config, mut chat) = storyteller("record-no-turn");
    add_user_turn(&mut chat, "Hello there.");
    let snapshot = freeze(&chat, &config, RequestType::Completion, None);
    chat.keep_snapshot(Uuid::nil(), snapshot);
    save(&runtime, &mut chat);
    assert_eq!(count_rows(&store, "record"), 0);
}

#[test]
fn gc_record_collects_deleted_messages() {
    let (runtime, store, config, mut chat) = storyteller("gc-records");
    let first = exchange(&runtime, &config, &mut chat, "Hello there.", "Well met, traveler.");
    let second = exchange(&runtime, &config, &mut chat, "Tell me a story.", "Once upon a time.");
    let third = exchange(&runtime, &config, &mut chat, "And then?", "The dragon woke.");
    assert_eq!(log_seqs(&store), [1, 2, 3, 4, 5, 6]);
    assert_eq!(count_texts(&store), 8);
    assert_eq!(count_rows(&store, "record"), 3);
    remove_messages(&runtime, &store, &mut chat, &[second]);
    sweep(&runtime, &store, &mut chat);
    assert_eq!(count_rows(&store, "record"), 2);
    assert_eq!(record_ids(&store), sorted(vec![first, third]));
}

#[test]
fn gc_blob_scrubs_deleted_message_content() {
    let (runtime, store, config, mut chat) = storyteller("gc-deleted-content");
    exchange(&runtime, &config, &mut chat, "Hello there.", "Well met, traveler.");
    let second = exchange(&runtime, &config, &mut chat, "Tell me a story.", "Once upon a time.");
    let third = exchange(&runtime, &config, &mut chat, "And then?", "The dragon woke.");
    remove_messages(&runtime, &store, &mut chat, &[second]);
    sweep(&runtime, &store, &mut chat);
    assert_eq!(count_texts(&store), 7);
    assert_eq!(find_content_blob(&store, "Once upon a time."), None);
    assert_eq!(log_seqs(&store), [1, 2, 3, 4, 5, 6]);
    assert_eq!(record_ranges(&read_record(&store, third)), [(1, 6)]);
    assert_eq!(
        itemized_contents(&store, &chat, third),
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
    let (runtime, store, config, mut chat) = storyteller("gc-superseded-content");
    let user = add_user_turn(&mut chat, "Hello there.");
    generate(&runtime, &config, &mut chat, "Well met, traveler.");
    let second = exchange(&runtime, &config, &mut chat, "Tell me a story.", "Once upon a time.");
    let third = exchange(&runtime, &config, &mut chat, "And then?", "The dragon woke.");
    remove_messages(&runtime, &store, &mut chat, &[second]);
    sweep(&runtime, &store, &mut chat);
    let turn = chat.message_turn(user).unwrap().id;
    chat.edit_message(&config, turn, user, "Hello there, friend.").unwrap();
    sweep(&runtime, &store, &mut chat);
    assert_eq!(count_texts(&store), 7);
    assert_eq!(find_content_blob(&store, "Hello there."), None);
    assert_eq!(record_items(&store, &read_record(&store, third)).len(), 6);
    assert_eq!(itemized_contents(&store, &chat, third)[1], "[content unavailable: superseded by a later edit]");
    let items = recorded(&store, &chat, third).items;
    assert_eq!(items.len(), 6);
    assert!(items.iter().all(|item| item.candidate.estimate.value.unwrap() > 0));
}

#[test]
fn gc_compaction_preserves_sparse_seqs() {
    let (runtime, store, mut config, mut chat) = scratch_chat("gc-compaction", Some("You are a terse chronicler."));
    let first = exchange(&runtime, &config, &mut chat, "First question.", "First answer.");
    let second = exchange(&runtime, &config, &mut chat, "Second question.", "Second answer.");
    stage_instruct(&mut config, json!({"user_prefix": "### User\n"}));
    let third = exchange(&runtime, &config, &mut chat, "Third question.", "Third answer.");
    assert_eq!(log_seqs(&store), [1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(record_ranges(&read_record(&store, third)), [(1, 1), (5, 5), (3, 3), (6, 8)]);
    remove_messages(&runtime, &store, &mut chat, &[first, second]);
    sweep(&runtime, &store, &mut chat);
    assert_eq!(log_seqs(&store), [1, 3, 5, 6, 7, 8]);
    assert_eq!(count_texts(&store), 6);
    assert!(find_content_blob(&store, "First question.").is_some());
    assert_eq!(find_content_blob(&store, "First answer."), None);
    assert_eq!(
        itemized_contents(&store, &chat, third),
        [
            "You are a terse chronicler.",
            "First question.",
            "[content unavailable: message deleted]",
            "Second question.",
            "[content unavailable: message deleted]",
            "Third question."
        ]
    );
    let fourth = exchange(&runtime, &config, &mut chat, "Fourth question.", "Fourth answer.");
    assert_eq!(log_seqs(&store), [1, 3, 5, 6, 7, 8, 9, 10]);
    assert_eq!(record_ranges(&read_record(&store, fourth)), [(1, 1), (5, 6), (8, 10)]);
    assert_eq!(
        itemized_contents(&store, &chat, fourth),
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
    let (runtime, store, config, mut chat) = scratch_chat("gc-crash", Some("You are a stern archivist."));
    let first = exchange(&runtime, &config, &mut chat, "One.", "Two.");
    let second = exchange(&runtime, &config, &mut chat, "Three.", "Four.");
    let third = exchange(&runtime, &config, &mut chat, "Five.", "Six.");
    let orphan = orphan_text(&runtime, &mut chat, "Written by a process that then died.");
    let texts = count_texts(&store);
    write_record(&store, first, "{\"version\":0,\"items\":[[1,");
    write_record(&store, third, "{\"version\":99}");
    sweep(&runtime, &store, &mut chat);
    assert_eq!(count_texts(&store), texts);
    assert_eq!(log_seqs(&store), [1, 2, 3, 4, 5, 6]);
    assert!(text(&store, &orphan).is_some());
    assert_eq!(record_ids(&store), sorted(vec![second, third]));
    delete_record(&store, third);
    sweep(&runtime, &store, &mut chat);
    assert_eq!(text(&store, &orphan), None);
    assert_eq!(log_seqs(&store), [1, 2, 3, 4]);
    assert_eq!(count_texts(&store), 8);
    assert_eq!(record_ranges(&read_record(&store, second)), [(1, 4)]);
    assert_eq!(itemized_contents(&store, &chat, second), ["You are a stern archivist.", "One.", "Two.", "Three."]);
}

#[test]
fn gc_scrubs_blobs_only_under_a_well_formed_version_zero_record() {
    let (runtime, store, config, mut chat) = scratch_chat("gc-malformed", Some("You are a stern archivist."));
    let first = exchange(&runtime, &config, &mut chat, "One.", "Two.");
    let orphan = orphan_text(&runtime, &mut chat, "Unreferenced.");
    write_record(&store, first, "{\"version\":0,\"items\":[[1]]}");
    sweep(&runtime, &store, &mut chat);
    assert!(text(&store, &orphan).is_some());
    assert_eq!(log_seqs(&store), [1, 2]);
    assert_eq!(record_ids(&store), [first]);
    write_record(&store, first, "{\"version\":0,\"items\":[[1,2]]}");
    sweep(&runtime, &store, &mut chat);
    assert_eq!(text(&store, &orphan), None);
    assert_eq!(log_seqs(&store), [1, 2]);
}

struct Counts(i64, Method);

impl ProviderCounts for Counts {
    fn count_prompt(&self, _snapshot: &Snapshot) -> Option<(i64, Method)> {
        Some((self.0, self.1))
    }
}

fn freeze_priced(chat: &Chat, config: &Config, provider: &dyn ProviderCounts, budget: Option<Budget>) -> Snapshot {
    planned(chat, config, (RequestType::Completion, None), provider, budget)
}

fn generate_priced(
    runtime: &Runtime,
    config: &Config,
    chat: &mut Chat,
    content: &str,
    provider: &dyn ProviderCounts,
    budget: Option<Budget>,
) -> (Uuid, Snapshot) {
    let snapshot = freeze_priced(chat, config, provider, budget);
    (record_reply(runtime, chat, content, &snapshot), snapshot)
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

fn itemize(store: &Store, chat: &Chat, message_id: Uuid) -> Itemization {
    let records = store.records().unwrap();
    read_message_itemization(records.as_ref(), chat, message_id, &estimator(&NoCounts)).unwrap()
}

fn itemized(store: &Store, chat: &Chat, message_id: Uuid) -> ItemizedPrompt {
    itemize(store, chat, message_id).prompt.unwrap()
}

fn recorded(store: &Store, chat: &Chat, message_id: Uuid) -> ItemizedPrompt {
    let itemization = itemize(store, chat, message_id);
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    itemization.prompt.unwrap()
}

fn contents(prompt: &ItemizedPrompt) -> Vec<String> {
    prompt.items.iter().map(|item| item.candidate.content.clone()).collect()
}

fn itemized_contents(store: &Store, chat: &Chat, message_id: Uuid) -> Vec<String> {
    contents(&itemized(store, chat, message_id))
}

#[test]
fn a_message_a_prompt_rule_rewrote_keeps_its_rewritten_text_in_the_record_through_a_sweep() {
    let mut config = config();
    let rule =
        json!({"global": true, "pattern": "/ \\[mood\\]/g", "mode": "prompt_only", "applies_to": ["your_messages"]});
    config.create_item(Kind::RegexScript, None, "Mood", &map(rule)).unwrap();
    let (runtime, store, mut chat) =
        registered("rewritten-content", chat(&mut config, koboldcpp::KEY, Some("Be brief.")));
    add_user_turn(&mut chat, "Hello [mood].");
    let generation = (RequestType::Completion, None);
    let parity = ParityDeltas::default();
    let planned =
        estimator(&NoCounts).freeze_prompt_snapshot((&chat, None, None), &config, &parity, generation, None, None);
    let reply = record_reply(&runtime, &mut chat, "Hi.", &planned.unwrap());
    sweep(&runtime, &store, &mut chat);
    reopen(&runtime, &mut chat);
    assert_eq!(itemized_contents(&store, &chat, reply), ["Be brief.", "Hello."]);
    assert_eq!(chat.turns[0].alternates[0].content.as_str(), "Hello [mood].", "the stored message keeps its text");
}

#[test]
fn itemization_reads_the_record_back_after_a_settings_change() {
    let (runtime, store, mut config, mut chat) = storyteller("itemization-settings-change");
    add_user_turn(&mut chat, "Hello there.");
    let (first, first_snapshot) = generate_priced(&runtime, &config, &mut chat, "Well met, traveler.", &NoCounts, None);
    add_user_turn(&mut chat, "Tell me a story.");
    let (second, second_snapshot) = generate_priced(&runtime, &config, &mut chat, "Once upon a time.", &NoCounts, None);
    stage_instruct(&mut config, json!({"user_prefix": "### Instruction:\n", "assistant_prefix": "### Response:\n"}));
    let rows = json!([
        {"section": "system_prompt"},
        {"section": "persona", "prefix": "Rewritten persona prefix: "},
    ]);
    stage_context(&mut config, json!({"rows": rows}));
    let prompt_1 = recorded(&store, &chat, first);
    let itemization_2 = itemize(&store, &chat, second);
    let prompt_2 = itemization_2.prompt.unwrap();
    assert_eq!(artifact(&prompt_1), request_prompt(&first_snapshot));
    assert_eq!(artifact(&prompt_2), request_prompt(&second_snapshot));
    assert_eq!(prompt_2.overview.total, estimate_total(&second_snapshot));
    assert_eq!(
        contents(&prompt_2),
        ["You are a concise storyteller.", "Hello there.", "Well met, traveler.", "Tell me a story."]
    );
    for item in &prompt_2.items {
        let estimate = item.candidate.estimate;
        assert!(estimate.value.unwrap() > 0);
        assert_eq!(estimate.method, Method::ByteClasses);
    }
    assert_eq!(itemization_2.status.label(), "Recorded");
    let headers: Vec<&str> = prompt_2.items.iter().map(|item| item.presentation.header.as_str()).collect();
    assert_eq!(headers, ["System prompt", "Turn 1 · User", "Turn 2 · Assistant", "Turn 3 · User"]);
}

#[test]
fn itemization_keeps_its_numbers_when_a_change_puts_a_copy_in_a_recorded_turn_s_place() {
    for edited_on_its_branch in [false, true] {
        let (runtime, store, config, mut chat) =
            scratch_chat(&format!("itemization-copied-numbers-{edited_on_its_branch}"), None);
        let said: Vec<Uuid> =
            ["One.", "Two.", "Three.", "Four."].iter().map(|text| add_user_turn(&mut chat, text)).collect();
        let leaf = chat.leaf().unwrap();
        let first = chat.message_turn(said[0]).unwrap().id;
        chat.delete_turns(&[first]).unwrap();
        let reply = generate(&runtime, &config, &mut chat, "Five.");
        if !edited_on_its_branch {
            chat.switch_leaf(Some(leaf)).unwrap();
        }
        let third = chat.message_turn(said[2]).unwrap().id;
        chat.edit_message(&config, third, said[2], "Three, edited.").unwrap();
        save(&runtime, &mut chat);
        reopen(&runtime, &mut chat);
        let prompt = itemized(&store, &chat, reply);
        let headers: Vec<&str> = prompt.items.iter().map(|item| item.presentation.header.as_str()).collect();
        assert_eq!(
            headers,
            ["Turn 1 · User", "Turn 2 · User", "Turn 3 · User"],
            "edited on its branch {edited_on_its_branch}"
        );
    }
}

#[test]
fn a_reopened_itemization_renders_an_inserted_item_where_it_was_sent() {
    let (runtime, store, config, mut chat) = storyteller("itemization-inserted-item");
    add_user_turn(&mut chat, "Hello there.");
    let mut snapshot = freeze(&chat, &config, RequestType::Completion, None);
    snapshot.plan.candidates.insert(1, placed(Role::System, Placement::Depth(1), "Rain falls."));
    snapshot.plan.selected = (0..snapshot.plan.candidates.len()).collect();
    let reply = record_reply(&runtime, &mut chat, "Well met.", &snapshot);
    reopen(&runtime, &mut chat);
    let prompt = itemized(&store, &chat, reply);
    assert_eq!(artifact(&prompt), request_prompt(&snapshot));
}

#[test]
fn itemization_marks_content_whose_blob_is_gone() {
    let (runtime, store, config, mut chat) = storyteller("itemization-markers");
    let user = add_user_turn(&mut chat, "Hello there.");
    generate(&runtime, &config, &mut chat, "Well met, traveler.");
    add_user_turn(&mut chat, "Tell me a story.");
    let (message, snapshot) = generate_priced(&runtime, &config, &mut chat, "Once upon a time.", &NoCounts, None);
    delete_text(&store, &hash_context_content("Hello there."));
    let turn = chat.message_turn(user).unwrap().id;
    chat.edit_message(&config, turn, user, "Hello there, friend.").unwrap();
    assert_eq!(itemized_contents(&store, &chat, message)[1], "[content unavailable: superseded by a later edit]");
    let prompt = itemized(&store, &chat, message);
    assert_eq!(prompt.items.len(), 4);
    assert_eq!(prompt.overview.total, estimate_total(&snapshot));
    delete_text(&store, &hash_context_content("You are a concise storyteller."));
    assert_eq!(itemized_contents(&store, &chat, message)[0], "[content unavailable]");
    assert_eq!(text(&store, &hash_context_content("")).as_deref(), Some(""), "the empty text needs no blob");
}

#[test]
fn itemization_is_unavailable_for_a_human_message() {
    let (runtime, store, config, mut chat) = storyteller("itemization-human");
    let user = add_user_turn(&mut chat, "Hello there.");
    generate(&runtime, &config, &mut chat, "Well met, traveler.");
    let itemization = itemize(&store, &chat, user);
    assert_eq!(itemization.status, ItemizationStatus::Unavailable);
    assert_eq!(itemization.status.label(), "Not recorded");
    assert!(itemization.prompt.is_none());
}

#[test]
fn itemization_shows_an_unrecorded_prompt_held_in_memory() {
    let (_, store, config, mut chat) = scratch_chat("itemization-in-memory", Some("Temporary."));
    add_user_turn(&mut chat, "No record for this one.");
    let snapshot = freeze(&chat, &config, RequestType::Completion, None);
    let id = add_model_turn(&mut chat, "Held in memory only.");
    chat.prompt_snapshots.insert(id, snapshot.clone().into());
    let itemization = itemize(&store, &chat, id);
    assert_eq!(itemization.status, ItemizationStatus::InMemory);
    assert_eq!(itemization.status.label(), "This session only");
    let prompt = itemization.prompt.unwrap();
    assert_eq!(artifact(&prompt), request_prompt(&snapshot));
    assert_eq!(prompt.items.len(), 2);
}

#[test]
fn itemization_falls_back_to_memory_for_an_unreadable_record() {
    let (runtime, store, config, mut chat) = storyteller("itemization-unreadable");
    add_user_turn(&mut chat, "Hello there.");
    let (message, snapshot) = generate_priced(&runtime, &config, &mut chat, "Well met, traveler.", &NoCounts, None);
    assert_eq!(itemize(&store, &chat, message).status, ItemizationStatus::Recorded);
    let record = read_record(&store, message);
    delete_text(&store, record["inputs_hash"].as_str().unwrap());
    let itemization = itemize(&store, &chat, message);
    assert_eq!(itemization.status, ItemizationStatus::InMemory);
    assert_eq!(artifact(&itemization.prompt.unwrap()), request_prompt(&snapshot));
    write_record(&store, message, "{\"version\":99,\"items\":[[1,2]]}");
    assert_eq!(itemize(&store, &chat, message).status, ItemizationStatus::InMemory);
    chat.prompt_snapshots.clear();
    assert_eq!(itemize(&store, &chat, message).status, ItemizationStatus::Unavailable);
}

fn chat_holding_snapshots(config: &mut Config) -> (Chat, Uuid, [Uuid; 2]) {
    let mut chat = chat(config, koboldcpp::KEY, Some("You are a concise storyteller."));
    add_user_turn(&mut chat, "Hello there.");
    let snapshot = freeze(&chat, config, RequestType::Completion, None);
    let first = model_message(&chat, "Well met.");
    let second = model_message(&chat, "Greetings.");
    let ids = [first.id, second.id];
    let mut turn = Turn::new(first);
    let turn_id = turn.id;
    turn.append_item(second, chat.source.now());
    chat.register_turn(turn);
    for id in &ids {
        chat.prompt_snapshots.insert(*id, snapshot.clone().into());
    }
    (chat, turn_id, ids)
}

fn held(chat: &Chat) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = chat.prompt_snapshots.keys().copied().collect();
    ids.sort();
    ids
}

#[test]
fn a_held_snapshot_follows_its_message_onto_a_copy() {
    let mut config = config();
    let (mut chat, turn, [first, second]) = chat_holding_snapshots(&mut config);
    chat.delete_message(turn, first).unwrap();
    let copy = chat.tail_turn().unwrap().alternates[0].id;
    assert_eq!(held(&chat), sorted(vec![first, second, copy]), "the original keeps both");
}

#[test]
fn a_held_snapshot_leaves_with_its_replaced_message() {
    let mut config = config();
    let (mut chat, turn, [first, second]) = chat_holding_snapshots(&mut config);
    let replacement = model_message(&chat, "Hail.");
    chat.change_message(turn, first, |message, _| *message = replacement).unwrap();
    assert_eq!(held(&chat), std::slice::from_ref(&second));
    chat.change_message(turn, second, |message, _| message.content = Arc::new("Greetings, friend.".into())).unwrap();
    assert_eq!(held(&chat), [second]);
}

#[test]
fn a_chat_completions_record_reads_back_freezing_no_instruct_template_and_ignoring_instruct_edits() {
    let mut config = config();
    let made = openrouter_chat(&mut config, "test/model-1", Some("Answer in one sentence."));
    let (runtime, store, mut chat) = registered("itemization-chat-completions", made);
    add_user_turn(&mut chat, "What is the tallest mountain?");
    let (message, snapshot) = generate_priced(&runtime, &config, &mut chat, "Mount Everest.", &NoCounts, None);
    let prompt = recorded(&store, &chat, message);
    let inputs = &prompt.snapshot.inputs;
    assert_eq!(inputs.protocol, Protocol::ChatCompletions);
    assert_eq!(inputs.protocol.label(), "Chat Completions");
    assert_eq!(inputs.provider.label(), "OpenRouter");
    assert_eq!(inputs.model.as_deref(), Some("test/model-1"));
    assert_eq!(inputs.instruct, None);
    assert_eq!(artifact(&prompt), request_prompt(&snapshot));
    assert_eq!(contents(&prompt), ["Answer in one sentence.", "What is the tallest mountain?"]);
    let record = read_record(&store, message);
    add_user_turn(&mut chat, "And the deepest ocean trench?");
    stage_instruct(&mut config, json!({"assistant_prefix": "### Reply:\n"}));
    let second = generate(&runtime, &config, &mut chat, "The Mariana Trench.");
    assert_eq!(read_record(&store, second)["inputs_hash"], record["inputs_hash"]);
}

#[test]
fn the_recorded_budget_survives_reconfiguration() {
    let (runtime, store, config, mut chat) = storyteller("itemization-budget");
    add_user_turn(&mut chat, "Hello there.");
    let budget = Some(Budget::new(8192, 512, 0));
    let (message, _) = generate_priced(&runtime, &config, &mut chat, "Well met, traveler.", &NoCounts, budget);
    chat.set_setting(&config, Kind::Connection, "context_size", &json!(2048)).unwrap();
    let prompt = recorded(&store, &chat, message);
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
fn the_measured_count_round_trips_through_the_record() {
    let (runtime, store, config, mut chat) = storyteller("itemization-count");
    add_user_turn(&mut chat, "Hello there.");
    let counts = Counts(4321, Method::TokenCount);
    let (message, _) = generate_priced(&runtime, &config, &mut chat, "A reply.", &counts, None);
    let count = recorded(&store, &chat, message).snapshot.measured_count.unwrap();
    assert_eq!(count, Estimate::measured(4321, Method::TokenCount));
    assert_eq!(count.method.label(), "Backend token count");
}

#[test]
fn lore_items_and_their_evictions_round_trip_through_the_record() {
    let mut config = config();
    stage_context(&mut config, json!({"rows": [{"section": "system_prompt"}, {"section": "lore_late"}]}));
    let road = "The road beyond the village climbs past the quarry, the shrine and the burned watchtower.";
    let entries = json!([
        {"comment": "Mill", "keys": ["mill"], "priority": 1, "position": "after_char", "content": "It burned."},
        {"comment": "Road", "constant": true, "position": "after_char", "ignore_budget": true, "content": road}
    ]);
    config.create_item(Kind::LoreBook, None, "World", &map(json!({"entries": entries}))).unwrap();
    config.update_item(Kind::Character, "Assistant", &map(json!({"lore_books": ["World"]}))).unwrap();
    let (runtime, store, mut chat) =
        registered("record-lore", chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller.")));
    add_user_turn(&mut chat, "Tell me about the mill.");
    let total = estimate_total(&freeze_priced(&chat, &config, &NoCounts, None));
    let budget = Budget::new(total + 1024 - 5, 1024, 0);
    let (message, snapshot) = generate_priced(&runtime, &config, &mut chat, "A reply.", &NoCounts, Some(budget));
    let prompt = itemized(&store, &chat, message);
    let item = prompt.items.iter().find(|item| item.candidate.kind == CandidateKind::LoreLate).unwrap();
    assert_eq!(item.presentation.header, "Lore (late) · Mill");
    assert_eq!(item.candidate.provenance.trigger.label(), "Matched “mill”");
    assert_eq!(prompt.snapshot.plan.rejected, snapshot.plan.rejected);
}

#[test]
fn the_lore_budget_and_the_entries_it_skipped_reach_the_itemization_through_the_record() {
    let mut config = config();
    stage_context(&mut config, json!({"rows": [{"section": "system_prompt"}, {"section": "lore_early"}]}));
    let entries = json!([
        {"comment": "Mill", "constant": true, "content": "It burned."},
        {"comment": "Tower", "constant": true, "content": "It fell."}
    ]);
    config.create_item(Kind::LoreBook, None, "World", &map(json!({"entries": entries}))).unwrap();
    config.update_item(Kind::Character, "Assistant", &map(json!({"lore_books": ["World"]}))).unwrap();
    let (runtime, store, mut chat) =
        registered("record-lore-budget", chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller.")));
    let used = estimate_token_weight(measure_token_weight("It burned.")).value.unwrap();
    let cap = used + 1;
    let settings = map(json!({"lore_budget_cap": cap}));
    chat.update_settings(&mut config, &ashyo::settings_patch!(lore_settings: settings)).unwrap();
    add_user_turn(&mut chat, "Tell me about the mill.");
    let budget = Some(Budget::new(8192, 512, 0));
    let (message, snapshot) = generate_priced(&runtime, &config, &mut chat, "A reply.", &NoCounts, budget);
    let prompt = itemized(&store, &chat, message);
    assert_eq!(prompt.snapshot.lore, snapshot.lore);
    assert_eq!(prompt.budget.unwrap().lore, Some(LoreBudget { used, budget: cap }));
}

#[test]
fn an_outlet_s_feeds_reach_the_itemization_through_the_record() {
    let mut config = config();
    let entries = json!([{"comment": "Cup", "constant": true, "position": "outlet", "outlet_name": "Trophies", "content": "A cup."}]);
    config.create_item(Kind::LoreBook, None, "World", &map(json!({"entries": entries}))).unwrap();
    config.update_item(Kind::Character, "Assistant", &map(json!({"lore_books": ["World"]}))).unwrap();
    let (runtime, store, mut chat) =
        registered("record-outlet-feeds", chat(&mut config, koboldcpp::KEY, Some("Rules. {{outlet::Trophies}}")));
    add_user_turn(&mut chat, "Hello there.");
    let (message, _) = generate_priced(&runtime, &config, &mut chat, "A reply.", &NoCounts, None);
    let prompt = itemized(&store, &chat, message);
    let system = prompt.items.iter().find(|item| item.candidate.kind == CandidateKind::SystemPrompt).unwrap();
    let feeds: Vec<String> = system.candidate.outlets.iter().map(OutletFeed::header).collect();
    assert_eq!(
        (system.candidate.content.as_str(), feeds),
        ("Rules. A cup.", vec!["Outlet “Trophies” · Cup".to_owned()])
    );
}

#[test]
fn a_lore_row_prefix_s_outlet_entries_follow_the_prefix_through_eviction_and_are_listed_unused_once_the_row_is_gone() {
    let mut config = config();
    let rows = json!([{"section": "system_prompt"}, {"section": "lore_early", "prefix": "{{outlet::Trophies}} "}]);
    stage_context(&mut config, json!({"rows": rows}));
    let long = "The mill by the river burned twice, once in the long war and once in the dry summer after it.";
    let entries = json!([
        {"comment": "Mill", "constant": true, "priority": -1, "ignore_budget": true, "content": long},
        {"comment": "Road", "constant": true, "priority": 5, "insertion_order": 200, "ignore_budget": true, "content": "The road is old."},
        {"comment": "Cup", "constant": true, "position": "outlet", "outlet_name": "Trophies", "ignore_budget": true, "content": "A cup."}
    ]);
    config.create_item(Kind::LoreBook, None, "World", &map(json!({"entries": entries}))).unwrap();
    config.update_item(Kind::Character, "Assistant", &map(json!({"lore_books": ["World"]}))).unwrap();
    let (runtime, store, mut chat) =
        registered("record-prefix-outlet", chat(&mut config, koboldcpp::KEY, Some("You are a concise storyteller.")));
    add_user_turn(&mut chat, "Tell me about the mill.");
    let total = estimate_total(&freeze_priced(&chat, &config, &NoCounts, None));
    let budget = Budget::new(total + 1024 - 5, 1024, 0);
    let (message, snapshot) = generate_priced(&runtime, &config, &mut chat, "A reply.", &NoCounts, Some(budget));
    let evicted: Vec<&str> = snapshot.plan.rejected[0].entries.iter().map(|entry| entry.header.as_str()).collect();
    assert_eq!(evicted, ["Lore (early) · Mill"], "the row's first entry");
    let prompt = itemized(&store, &chat, message);
    let headed: Vec<(String, Vec<String>)> = (prompt.items.iter())
        .filter(|item| item.candidate.kind == CandidateKind::LoreEarly)
        .map(|item| (item.presentation.header.clone(), item.candidate.outlets.iter().map(OutletFeed::header).collect()))
        .collect();
    assert_eq!(headed, [("Lore (early) · Road".to_owned(), vec!["Outlet “Trophies” · Cup".to_owned()])]);
    assert!(prompt.artifact.contains("A cup. The road is old."), "{}", prompt.artifact);
    assert!(prompt.snapshot.lore.skipped.is_empty(), "the outlet still reaches the prompt");
    let early =
        |snapshot: &Snapshot| snapshot.plan.selected_items().iter().any(|item| item.kind == CandidateKind::LoreEarly);
    let emptied = (1024..total + 1024)
        .rev()
        .map(|size| freeze_priced(&chat, &config, &NoCounts, Some(Budget::new(size, 1024, 0))))
        .find(|snapshot| !early(snapshot))
        .unwrap();
    let skipped: Vec<(String, SkipReason)> =
        emptied.lore.skipped.iter().map(|skipped| (skipped.header(), skipped.reason.clone())).collect();
    let unused = SkipReason::OutletUnused { name: "Trophies".to_owned() };
    assert_eq!(skipped, [("Lore outlet · Cup".to_owned(), unused)], "evicted with every item that held it");
}

#[test]
fn the_preflight_passes_reach_the_itemization() {
    let (runtime, store, config, mut chat) = storyteller("record-preflight-passes");
    populate_long_transcript(&mut chat, 6);
    chat.set_setting(&config, Kind::Connection, "context_size", &json!(1200)).unwrap();
    chat.set_setting(&config, Kind::TextCompletions, "max_tokens", &json!(1024)).unwrap();
    let inputs = Inputs::freeze(&chat, &config).unwrap();
    let budget = freeze_context_budget(&chat, &config, &inputs, &ParityDeltas::default()).unwrap();
    let (message, snapshot) = generate_priced(&runtime, &config, &mut chat, "A reply.", &DenseCounts(3), budget);
    assert!(snapshot.preflight_passes >= 2);
    let record = read_record(&store, message);
    assert_eq!(record["preflight_passes"], snapshot.preflight_passes);
    assert_eq!(recorded(&store, &chat, message).snapshot.preflight_passes, snapshot.preflight_passes);
}

#[test]
fn a_swept_unreadable_record_leaves_its_message_pointing_nowhere() {
    let (runtime, store, config, mut chat) = scratch_chat("gc-unreadable-pointer", Some("You are a stern archivist."));
    let first = exchange(&runtime, &config, &mut chat, "One.", "Two.");
    write_record(&store, first, "{");
    sweep(&runtime, &store, &mut chat);
    let second = exchange(&runtime, &config, &mut chat, "Three.", "Four.");
    assert_eq!(read_record(&store, second)["message_id"], second.to_string());
    assert_eq!(records(&store).record(first).unwrap(), None, "not the next record to take the swept one's place");
}

#[test]
fn a_reply_kept_twice_before_its_write_writes_one_record() {
    let (runtime, store, config, mut chat) = storyteller("record-kept-twice");
    add_user_turn(&mut chat, "Hello there.");
    let snapshot = freeze(&chat, &config, RequestType::Completion, None);
    let id = add_model_turn(&mut chat, "Well met");
    chat.keep_snapshot(id, snapshot);
    chat.keep_snapshot(id, freeze(&chat, &config, RequestType::CompletionContinue, None));
    save(&runtime, &mut chat);
    assert_eq!(count_rows(&store, "record"), 1);
    assert_eq!(read_record(&store, id)["request_type"], "completion_continue");
}
