use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;

use ashyo::chat::{Chat, Message, ModelMessage, SettingsPatch};
use ashyo::config::{
    Config, ConnectionPreset, ContextSection, EndpointIntent, Kind, Protocol, ProviderCategory,
};
use ashyo::context::{
    Estimate, Method, Overhead, ProviderCounts, RequestType, Snapshot, Store,
    ensure_chat_context_size, hash_context_content, update_chat_connection_context_size,
};
use ashyo::provider::openrouter::{
    self, ModelSlugs, canonicalize_model_name, decode_model_list, decode_model_provider_list,
};
use ashyo::provider::{
    ADAPTERS, CredentialState, ProviderKey, Recovery, codex, koboldcpp, render_proxy_prompt,
};
use ashyo::runtime::{Connection, Error as RuntimeError, Runtime};
use ashyo::settings_patch;
use ashyo::tokenizer::find_canonical_vocabulary;
use ashyo::transport::{Delta, Error as TransportError, Event};
use serde_json::{Map, Value, json};

#[path = "support/codex.rs"]
mod codex_support;
#[path = "support/estimate.rs"]
mod estimate;
#[path = "support/http.rs"]
mod http;
#[path = "support/json.rs"]
mod json;
#[path = "support/log.rs"]
mod logs;
#[path = "support/scratch.rs"]
mod scratch;
#[path = "support/staging.rs"]
mod staging;
#[path = "support/transcript.rs"]
mod transcript;

use codex_support::{
    ACCOUNT as CODEX_ACCOUNT, ACCOUNT_ID as CODEX_ACCOUNT_ID, loopback_codex_config, stage_login,
};
use estimate::estimator;
use http::{closed_port, serve, serve_whole};
use json::map;
use scratch::runtime;
use staging::{
    KOBOLDCPP_ERROR_BODY, LLAMA, STUB_ACCOUNT, add_model_turn, add_user_turn, fixture,
    loopback_openrouter_config, populate, set_connection, stage_account, stage_instruct,
    stage_stub_account, wait_refreshed,
};
use transcript::{
    SYSTEM_PROMPT, populate_greeting_first_transcript, populate_long_transcript,
    populate_past_participant_transcript, populate_standard_transcript,
};

/// The fixture `name`, kept for a backend to answer with for the rest of the run.
fn static_fixture(name: &str) -> &'static str {
    Box::leak(fixture(name).into_boxed_str())
}

fn golden(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/goldens")
        .join(format!("{name}.golden"));
    fs::read_to_string(path).unwrap()
}

// A loopback backend.

fn received(requests: &Receiver<(String, String)>) -> Vec<(String, String)> {
    requests.try_iter().collect()
}

fn counted_prompt(body: &str) -> String {
    let body: Value = serde_json::from_str(body).unwrap();
    body["prompt"].as_str().unwrap().to_owned()
}

/// One token per `per` characters, rounded up; refuses empty text so only whole prompts count.
fn prompt_counter(per: usize) -> impl Fn(&str, &str) -> (u16, String) + Send + Sync + 'static {
    move |path, body| {
        let prompt = counted_prompt(body);
        if !path.ends_with("tokencount") || prompt.is_empty() {
            return (500, String::new());
        }
        let count = prompt.chars().count().div_ceil(per);
        (200, json!({"value": count}).to_string())
    }
}

/// One token per character, plus one for any text, empty text included.
fn character_counter(path: &str, body: &str) -> (u16, String) {
    if !path.ends_with("tokencount") {
        return (404, String::new());
    }
    let count = counted_prompt(body).chars().count() + 1;
    (200, json!({"value": count}).to_string())
}

// Staging.

/// The default context template rendering `rows`, untrimmed, adding no persona stop string.
fn stage_rows(runtime: &Runtime, rows: Value) {
    let values = map(json!({
        "rows": rows,
        "trim_spaces": false,
        "names_as_stop_strings": false,
    }));
    runtime
        .save_library_object(Kind::ContextTemplate, Some("Default"), "Default", &values)
        .unwrap();
}

fn stage(runtime: &Runtime, values: Value) {
    stage_instruct(runtime, values);
    stage_rows(runtime, json!([{"section": "system_prompt"}]));
}

fn stage_mistral(runtime: &Runtime) {
    stage(
        runtime,
        json!({
            "stop_sequence": "</s>",
            "system_uses_user_format": true,
            "user_prefix": "[INST] ",
            "user_suffix": "",
            "user_filler_message": "Let's get started.",
            "assistant_prefix": "[/INST] ",
            "assistant_suffix": "</s>",
            "turn_end_assistant_prefix": "[/INST]",
            "story_string_prefix": "[INST] ",
            "story_string_suffix": "[/INST] Understood.</s>",
        }),
    );
}

fn open_chat(
    runtime: &Runtime,
    provider: ProviderKey,
    system_prompt: Option<&str>,
    connection: Value,
) -> String {
    let id = runtime.create_chat(None);
    let patch = settings_patch!(
        connection_provider: Some(Some(provider)),
        system_prompt: system_prompt.map(|text| Some(text.to_owned())),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    let patch = settings_patch!(connection_overrides: map(connection));
    runtime.update_chat_settings(&id, &patch).unwrap();
    id
}

fn koboldcpp_chat(runtime: &Runtime, port: u16, system_prompt: Option<&str>) -> String {
    let connection = json!({"address": "127.0.0.1", "port": port});
    open_chat(runtime, koboldcpp::KEY, system_prompt, connection)
}

/// Pinned to the model `test/model-1`.
fn openrouter_chat(runtime: &Runtime, system_prompt: Option<&str>, connection: Value) -> String {
    let mut values = map(json!({"model": "test/model-1"}));
    values.extend(map(connection));
    open_chat(
        runtime,
        openrouter::KEY,
        system_prompt,
        Value::Object(values),
    )
}

fn update(runtime: &Runtime, id: &str, patch: SettingsPatch) {
    runtime.update_chat_settings(id, &patch).unwrap();
}

/// Panics on a candidate not yet estimated.
fn estimated_candidates(snapshot: &Snapshot) -> i64 {
    snapshot
        .plan
        .candidates
        .iter()
        .map(|item| item.estimate.value.unwrap())
        .sum()
}

fn freeze(runtime: &Runtime, id: &str) -> Snapshot {
    let adapter = runtime.connection(id).unwrap();
    adapter
        .freeze_prompt_snapshot(RequestType::Completion, None, false)
        .unwrap()
}

fn encode(runtime: &Runtime, id: &str) -> String {
    encode_request(&freeze(runtime, id))
}

fn tail_turn_id(runtime: &Runtime, id: &str) -> String {
    let chat = runtime.open_chat(id).unwrap();
    chat.turns.last().unwrap().id.clone()
}

fn encode_swipe(runtime: &Runtime, id: &str) -> String {
    let tail = tail_turn_id(runtime, id);
    let adapter = runtime.connection(id).unwrap();
    let snapshot = adapter
        .freeze_prompt_snapshot(RequestType::CompletionSwipe, Some(&tail), false)
        .unwrap();
    encode_request(&snapshot)
}

fn encode_connection_test(runtime: &Runtime, id: &str) -> String {
    let adapter = runtime.connection(id).unwrap();
    encode_request(&adapter.connection_test_snapshot().unwrap())
}

fn decode(body: &str) -> Value {
    serde_json::from_str(body).unwrap()
}

/// As the snapshot's provider encodes it.
fn encode_request(snapshot: &Snapshot) -> String {
    snapshot.inputs.provider.adapter().encode_request(snapshot)
}

/// Whether the snapshot's provider plans again after `error`.
fn recoverable_overflow(
    runtime: &Runtime,
    id: &str,
    error: &TransportError,
    snapshot: &Snapshot,
) -> bool {
    let connection = runtime.connection(id).unwrap();
    let adapter = snapshot.inputs.provider.adapter();
    adapter.recover(&connection, error, snapshot) == Recovery::Replan
}

fn finalize(connection: &Connection, message: &mut ModelMessage, base: u64, snapshot: &Snapshot) {
    let adapter = connection.adapter();
    adapter
        .finalize(connection, message, base, snapshot)
        .unwrap();
}

/// OpenRouter's vocabulary for `model` once the listings taught `slugs`.
fn vocabulary(model: &str, slugs: &ModelSlugs) -> Option<&'static str> {
    canonicalize_model_name(model, slugs).and_then(find_canonical_vocabulary)
}

fn loopback_openrouter_chat(config: &Config, connection: Value) -> Chat {
    let mut chat = Chat::new(None);
    let patch = settings_patch!(
        connection_provider: Some(Some(openrouter::KEY)),
        system_prompt: Some(Some("Be brief.".to_owned())),
    );
    chat.update_settings(&mut config.clone(), &patch).unwrap();
    let patch = settings_patch!(connection_overrides: map(connection));
    chat.update_settings(&mut config.clone(), &patch).unwrap();
    chat
}

// Request goldens.

#[test]
fn koboldcpp_baseline_sends_and_swipes_as_its_goldens() {
    let runtime = runtime("golden-baseline");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(
        encode(&runtime, &id),
        golden("01_kobold_text_baseline_send")
    );
    assert_eq!(
        encode_swipe(&runtime, &id),
        golden("02_kobold_text_baseline_swipe")
    );
    assert_eq!(
        runtime.inspect_chat_send(&id, "").unwrap(),
        golden("03_kobold_text_inspect_send")
    );
    assert_eq!(
        runtime
            .inspect_chat_swipe(&id, &tail_turn_id(&runtime, &id))
            .unwrap(),
        golden("04_kobold_text_inspect_swipe")
    );
}

#[test]
fn koboldcpp_names_always_sends_as_its_golden() {
    let runtime = runtime("golden-names-always");
    stage(&runtime, json!({"include_names": "always"}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(encode(&runtime, &id), golden("05_kobold_text_names_always"));
}

#[test]
fn koboldcpp_past_participants_send_as_their_golden() {
    let runtime = runtime("golden-past-participants");
    stage(&runtime, json!({"include_names": "past_participants"}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate(&runtime, &id, populate_past_participant_transcript);
    assert_eq!(
        encode(&runtime, &id),
        golden("06_kobold_text_past_participants")
    );
}

#[test]
fn koboldcpp_chatml_wrap_sends_as_its_golden() {
    let runtime = runtime("golden-chatml");
    stage(
        &runtime,
        json!({
            "stop_sequence": "<|im_end|>",
            "wrap_sequences_with_newlines": true,
            "user_prefix": "<|im_start|>user",
            "user_suffix": "<|im_end|>\n",
            "assistant_prefix": "<|im_start|>assistant",
            "assistant_suffix": "<|im_end|>\n",
            "system_prefix": "<|im_start|>system",
            "system_suffix": "<|im_end|>\n",
            "story_string_prefix": "<|im_start|>system",
            "story_string_suffix": "<|im_end|>\n",
        }),
    );
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(encode(&runtime, &id), golden("07_kobold_text_chatml_wrap"));
}

#[test]
fn koboldcpp_mistral_filler_sends_as_its_goldens() {
    let runtime = runtime("golden-mistral");
    stage_mistral(&runtime);
    let port = closed_port();
    let empty = koboldcpp_chat(&runtime, port, Some(SYSTEM_PROMPT));
    assert_eq!(
        encode(&runtime, &empty),
        golden("10_kobold_text_filler_empty_chat")
    );
    let greeting = koboldcpp_chat(&runtime, port, Some(SYSTEM_PROMPT));
    populate(&runtime, &greeting, populate_greeting_first_transcript);
    assert_eq!(
        encode(&runtime, &greeting),
        golden("08_kobold_text_mistral_filler_triggered")
    );
    let standard = koboldcpp_chat(&runtime, port, Some(SYSTEM_PROMPT));
    populate(&runtime, &standard, populate_standard_transcript);
    assert_eq!(
        encode(&runtime, &standard),
        golden("09_kobold_text_mistral_filler_untriggered")
    );
}

#[test]
fn koboldcpp_turn_end_names_always_sends_as_its_golden() {
    let runtime = runtime("golden-turn-end");
    stage(
        &runtime,
        json!({
            "include_names": "always",
            "user_prefix": "[INST] ",
            "user_suffix": "",
            "assistant_prefix": "[/INST] ",
            "assistant_suffix": "</s>",
            "turn_end_assistant_prefix": "[/INST]",
        }),
    );
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(
        encode(&runtime, &id),
        golden("11_kobold_text_turn_end_names_always")
    );
}

#[test]
fn koboldcpp_injection_rows_send_as_their_golden() {
    let runtime = runtime("golden-injection-rows");
    stage_instruct(
        &runtime,
        json!({
            "story_string_prefix": "### Setting:",
            "story_string_suffix": "\n\n",
            "wrap_sequences_with_newlines": true,
        }),
    );
    stage_rows(
        &runtime,
        json!([
            {"section": "system_prompt"},
            {"section": "persona", "prefix": "About {{user}}:\n"},
            {"section": "character", "prefix": "About {{char}}:\n"},
            {"section": "scenario", "prefix": "Scenario: "},
        ]),
    );
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    let patch = settings_patch!(
        character_overrides: map(json!({
            "personality": "Warm, wry, unhurried.",
            "scenario": "A quiet mountain village.",
            "example_messages": ["{{user}}: Any rooms left?\n{{char}}: One, upstairs."],
        })),
    );
    update(&runtime, &id, patch);
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(
        encode(&runtime, &id),
        golden("12_kobold_text_injection_rows")
    );
}

#[test]
fn a_saved_context_template_reorders_and_enables_its_rows_as_its_golden() {
    let runtime = runtime("golden-template-save");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some("Stay in character."));
    let patch = settings_patch!(character_overrides: map(json!({"personality": "Warm and wry."})));
    update(&runtime, &id, patch);
    let rows = json!([
        {"section": "character", "prefix": "About {{char}}:\n", "enabled": true},
        {"section": "system_prompt", "prefix": "", "enabled": true},
        {"section": "lore_early", "prefix": "", "enabled": true},
        {"section": "persona", "prefix": "", "enabled": false},
        {"section": "scenario", "prefix": "", "enabled": false},
        {"section": "lore_late", "prefix": "", "enabled": true},
    ]);
    runtime
        .save_library_object(
            Kind::ContextTemplate,
            Some("Default"),
            "Default",
            &map(json!({"rows": rows})),
        )
        .unwrap();
    add_user_turn(&runtime, &id, "Hello.");
    let config = runtime.config();
    let template = config
        .context_templates
        .iter()
        .find(|template| template.name == "Default")
        .unwrap();
    let saved: Vec<(ContextSection, bool)> = template
        .rows
        .iter()
        .map(|row| (row.section, row.enabled))
        .collect();
    assert_eq!(
        saved,
        [
            (ContextSection::Character, true),
            (ContextSection::SystemPrompt, true),
            (ContextSection::LoreEarly, true),
            (ContextSection::Persona, false),
            (ContextSection::Scenario, false),
            (ContextSection::LoreLate, true),
        ]
    );
    let body = decode(&encode(&runtime, &id));
    assert_eq!(
        body["prompt"].as_str().unwrap(),
        golden("context-template/save.reorders-and-enables-rows")
    );
}

#[test]
fn koboldcpp_empty_system_prompt_sends_as_its_golden() {
    let runtime = runtime("golden-empty-system");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), None);
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(encode(&runtime, &id), golden("13_kobold_text_empty_system"));
}

#[test]
fn koboldcpp_banned_tokens_and_stop_strings_send_as_their_golden() {
    let runtime = runtime("golden-banned-and-stop");
    stage(&runtime, json!({"stop_sequence": "</s>"}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    let patch = settings_patch!(
        global_banned_tokens: Some(vec!["GlobalBan".to_owned()]),
        sampler_overrides: map(json!({
            "banned_tokens": ["PresetBan", "AnotherBan"],
            "stop": ["CustomStop", "</s>"],
        })),
    );
    update(&runtime, &id, patch);
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(
        encode(&runtime, &id),
        golden("14_kobold_text_banned_and_stop")
    );
}

#[test]
fn koboldcpp_connection_test_sends_as_its_golden() {
    let runtime = runtime("golden-connection-test");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    let patch = settings_patch!(sampler_overrides: map(json!({"temperature": 0.5})));
    update(&runtime, &id, patch);
    assert_eq!(
        encode_connection_test(&runtime, &id),
        golden("15_kobold_text_connection_test")
    );
}

#[test]
fn koboldcpp_budgeted_send_is_its_golden() {
    let runtime = runtime("golden-budget");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    set_connection(&runtime, &id, json!({"context_size": 4096}));
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(encode(&runtime, &id), golden("21_kobold_text_budget_send"));
    assert_eq!(
        runtime.inspect_chat_send(&id, "").unwrap(),
        golden("22_kobold_text_inspect_budget")
    );
}

#[test]
fn koboldcpp_eviction_counted_by_the_backend_sends_as_its_golden() {
    let runtime = runtime("golden-eviction");
    stage(&runtime, json!({}));
    let (port, _requests) = serve(prompt_counter(3));
    let id = koboldcpp_chat(&runtime, port, Some(SYSTEM_PROMPT));
    set_connection(&runtime, &id, json!({"context_size": 1200}));
    populate(&runtime, &id, |chat| populate_long_transcript(chat, 6));
    assert_eq!(
        encode(&runtime, &id),
        golden("26_kobold_text_eviction_send")
    );
}

#[test]
fn openrouter_baseline_sends_and_swipes_as_its_goldens() {
    let runtime = runtime("golden-openrouter-baseline");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, Some(SYSTEM_PROMPT), json!({}));
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(
        encode(&runtime, &id),
        golden("16_openrouter_chat_baseline_send")
    );
    assert_eq!(
        encode_swipe(&runtime, &id),
        golden("17_openrouter_chat_baseline_swipe")
    );
    assert_eq!(
        runtime.inspect_chat_send(&id, "").unwrap(),
        golden("18_openrouter_chat_inspect_send")
    );
}

#[test]
fn openrouter_empty_system_prompt_sends_as_its_golden() {
    let runtime = runtime("golden-openrouter-empty-system");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, None, json!({}));
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(
        encode(&runtime, &id),
        golden("19_openrouter_chat_empty_system")
    );
}

#[test]
fn openrouter_connection_test_sends_as_its_golden() {
    let runtime = runtime("golden-openrouter-connection-test");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, Some(SYSTEM_PROMPT), json!({}));
    assert_eq!(
        encode_connection_test(&runtime, &id),
        golden("20_openrouter_chat_connection_test")
    );
}

#[test]
fn openrouter_routing_sends_as_its_goldens() {
    let runtime = runtime("golden-openrouter-routing");
    stage(&runtime, json!({}));
    let routing = json!({
        "model_providers": ["chutes", "atlas-cloud"],
        "model_quantizations": ["fp8"],
        "allow_fallback_providers": false,
    });
    let id = openrouter_chat(&runtime, Some(SYSTEM_PROMPT), routing);
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(
        encode(&runtime, &id),
        golden("23_openrouter_chat_routing_full")
    );
    assert_eq!(
        encode_connection_test(&runtime, &id),
        golden("24_openrouter_chat_routing_connection_test")
    );
    let routing = json!({"allow_fallback_providers": false});
    let id = openrouter_chat(&runtime, Some(SYSTEM_PROMPT), routing);
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(
        encode(&runtime, &id),
        golden("25_openrouter_chat_routing_no_fallbacks")
    );
}

// Routing.

/// The routing entries of an encoded request, sorted by key.
fn routing_pairs(body: &str) -> Vec<(String, Value)> {
    let mut pairs: Vec<(String, Value)> = decode(body)
        .get("provider")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    pairs
}

fn pair(key: &str, value: Value) -> (String, Value) {
    (key.to_owned(), value)
}

#[test]
fn defaults_emit_no_provider_block_and_turn_compression_off() {
    let runtime = runtime("routing-defaults");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, None, json!({}));
    add_user_turn(&runtime, &id, "What is the tallest mountain?");
    let body = decode(&encode(&runtime, &id));
    assert_eq!(body.get("provider"), None);
    assert_eq!(
        body["plugins"],
        json!([{"id": "context-compression", "enabled": false}])
    );
}

#[test]
fn routing_follows_the_api_shape() {
    let runtime = runtime("routing-shape");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, None, json!({}));
    add_user_turn(&runtime, &id, "What is the tallest mountain?");
    set_connection(
        &runtime,
        &id,
        json!({"model_providers": ["chutes", "atlas-cloud"]}),
    );
    assert_eq!(
        routing_pairs(&encode(&runtime, &id)),
        [pair("only", json!(["chutes", "atlas-cloud"]))]
    );
    set_connection(
        &runtime,
        &id,
        json!({"model_quantizations": ["fp8"], "allow_fallback_providers": false}),
    );
    assert_eq!(
        routing_pairs(&encode(&runtime, &id)),
        [
            pair("allow_fallbacks", json!(false)),
            pair("only", json!(["chutes", "atlas-cloud"])),
            pair("quantizations", json!(["fp8"])),
        ]
    );
    set_connection(
        &runtime,
        &id,
        json!({"model_providers": [], "model_quantizations": []}),
    );
    assert_eq!(
        routing_pairs(&encode(&runtime, &id)),
        [pair("allow_fallbacks", json!(false))]
    );
}

#[test]
fn text_completions_carry_no_routing() {
    let runtime = runtime("routing-text-completions");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), None);
    add_user_turn(&runtime, &id, "Hello there.");
    let snapshot = freeze(&runtime, &id);
    let body = decode(&encode_request(&snapshot));
    assert_eq!(body.get("provider"), None);
    assert_eq!(body.get("plugins"), None);
    assert!(body["prompt"].is_string());
    assert!(snapshot.inputs.routing.is_empty());
}

#[test]
fn the_record_keeps_the_routing_it_was_generated_under() {
    let runtime = runtime("routing-record");
    stage(&runtime, json!({}));
    let routing = json!({
        "model_providers": ["chutes"],
        "model_quantizations": ["fp8"],
        "allow_fallback_providers": false,
    });
    let id = openrouter_chat(&runtime, None, routing);
    add_user_turn(&runtime, &id, "What is the tallest mountain?");
    let snapshot = freeze(&runtime, &id);
    let message = add_model_turn(&runtime, &id, "Mount Everest.");
    runtime
        .persist_context_record(&id, &message, &snapshot)
        .unwrap();
    set_connection(
        &runtime,
        &id,
        json!({"model_providers": ["novita", "deepinfra"], "allow_fallback_providers": true}),
    );
    let store = Store::new(&scratch::chats_dir("routing-record").join(&id));
    let record = store.read_record(&message).unwrap().unwrap();
    let hash = record["inputs_hash"].as_str().unwrap();
    let inputs = decode(&store.read_blob(hash).unwrap().unwrap());
    assert_eq!(
        inputs["routing"],
        json!({"only": ["chutes"], "allow_fallbacks": false, "quantizations": ["fp8"]})
    );
    let payload = decode(&runtime.read_message_itemization(&id, &message).unwrap());
    assert_eq!(payload["status"], "recorded");
    assert_eq!(payload["routing"], inputs["routing"]);
    assert_eq!(
        routing_pairs(&encode(&runtime, &id)),
        [
            pair("only", json!(["novita", "deepinfra"])),
            pair("quantizations", json!(["fp8"])),
        ]
    );
}

#[test]
fn the_context_size_never_reaches_the_openrouter_request() {
    let runtime = runtime("budget-request");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, Some("Answer in one sentence."), json!({}));
    add_user_turn(&runtime, &id, "What is the tallest mountain?");
    set_connection(&runtime, &id, json!({"context_size": 32768}));
    let budgeted = freeze(&runtime, &id);
    assert!(budgeted.budget.is_some());
    let patch = settings_patch!(connection_resets: vec!["context_size".to_owned()]);
    update(&runtime, &id, patch);
    let unbudgeted = freeze(&runtime, &id);
    assert_eq!(unbudgeted.budget, None);
    assert_eq!(encode_request(&budgeted), encode_request(&unbudgeted));
}

#[test]
fn the_provider_list_decodes_slugs_and_names() {
    let providers: Vec<(String, String)> = decode_model_provider_list(&fixture("providers.json"))
        .into_iter()
        .map(|provider| (provider.id, provider.name))
        .collect();
    let named = |id: &str, name: &str| (id.to_owned(), name.to_owned());
    assert_eq!(
        providers,
        [
            named("atlas-cloud", "AtlasCloud"),
            named("chutes", "Chutes"),
            named("nameless", "nameless"),
        ]
    );
}

// Errors.

#[test]
fn each_provider_reads_its_error_message() {
    let openrouter = |json: &Value| openrouter::KEY.adapter().parse_error(json);
    let koboldcpp = |json: &Value| koboldcpp::KEY.adapter().parse_error(json);
    assert_eq!(
        openrouter(&decode(&fixture("error.json"))),
        "No endpoints found matching your data policy."
    );
    assert_eq!(
        koboldcpp(&decode(KOBOLDCPP_ERROR_BODY)),
        "Model failed to load."
    );
    assert_eq!(openrouter(&json!({})), "");
    assert_eq!(koboldcpp(&json!({})), "KoboldCPP returned an error.");
    assert_eq!(koboldcpp(&json!({"detail": "Not found."})), "Not found.");
    assert_eq!(koboldcpp(&json!({"error": "Busy."})), "Busy.");
    assert_eq!(openrouter(&json!({"error": "Denied."})), "Denied.");
    let raw = |message: Value, raw: &str| {
        openrouter(&json!({"error": {"message": message, "metadata": {"raw": raw}}}))
    };
    assert_eq!(
        raw(
            json!("Provider returned error"),
            r#"{"error":"Context too long."}"#
        ),
        "Provider returned error\nContext too long."
    );
    assert_eq!(
        raw(json!("Provider returned error"), "upstream exploded"),
        "Provider returned error\nupstream exploded"
    );
    assert_eq!(
        raw(Value::Null, r#"{"error":"Inner."}"#),
        r#"{"error":"Inner."}"#
    );
}

fn rejecting(
    status: u16,
    body: &'static str,
) -> impl Fn(&str, &str) -> (u16, String) + Send + Sync {
    move |_, _| (status, body.to_owned())
}

fn send_failure_message(runtime: &Runtime, adapter: &Connection) -> String {
    let (request, _) = adapter
        .build_provider_request(RequestType::Completion, None, false)
        .unwrap();
    runtime.send_request(&request).unwrap_err().to_string()
}

#[test]
fn a_refused_send_reads_the_providers_error() {
    let runtime = runtime("error-send");
    stage(&runtime, json!({}));
    let error = static_fixture("error.json");
    let (port, _requests) = serve(rejecting(404, error));
    let config = loopback_openrouter_config(&runtime, port);
    stage_stub_account(&runtime);
    let connection = json!({"model": "test/model-1", "account": STUB_ACCOUNT});
    let chat = loopback_openrouter_chat(&config, connection);
    let adapter = Connection::new(&runtime, &chat, &config).unwrap();
    assert_eq!(
        send_failure_message(&runtime, &adapter),
        "No endpoints found matching your data policy."
    );
    let (port, _requests) = serve(rejecting(502, "upstream exploded"));
    let config = loopback_openrouter_config(&runtime, port);
    let adapter = Connection::new(&runtime, &chat, &config).unwrap();
    assert_eq!(
        send_failure_message(&runtime, &adapter),
        "upstream exploded"
    );
    let (port, _requests) = serve(rejecting(503, KOBOLDCPP_ERROR_BODY));
    let id = koboldcpp_chat(&runtime, port, Some("Be brief."));
    add_user_turn(&runtime, &id, "Hello there.");
    let adapter = runtime.connection(&id).unwrap();
    assert_eq!(
        send_failure_message(&runtime, &adapter),
        "Model failed to load."
    );
}

#[test]
fn a_failed_connection_test_reads_the_providers_error() {
    let runtime = runtime("error-connection-test");
    stage(&runtime, json!({}));
    let error = static_fixture("error.json");
    let (port, _requests) = serve(rejecting(404, error));
    let config = loopback_openrouter_config(&runtime, port);
    stage_stub_account(&runtime);
    let chat = loopback_openrouter_chat(
        &config,
        json!({"model": "test/model-1", "account": STUB_ACCOUNT}),
    );
    let adapter = Connection::new(&runtime, &chat, &config).unwrap();
    assert_eq!(
        adapter.test_connection().unwrap_err().to_string(),
        "No endpoints found matching your data policy."
    );
    let (port, _requests) = serve(rejecting(503, KOBOLDCPP_ERROR_BODY));
    let id = koboldcpp_chat(&runtime, port, Some("Be brief."));
    assert_eq!(
        runtime.test_chat_connection(&id).unwrap_err().to_string(),
        "Model failed to load."
    );
}

#[test]
fn the_connection_test_needs_a_provider_and_a_subscriptions_api_key() {
    let runtime = runtime("connection-test-requirements");
    let id = runtime.create_chat(None);
    assert_eq!(
        runtime.test_chat_connection(&id).unwrap_err().to_string(),
        "Choose a connection provider first."
    );
    let id = openrouter_chat(&runtime, None, json!({}));
    assert_eq!(
        runtime.test_chat_connection(&id).unwrap_err().to_string(),
        "API key is required."
    );
}

#[test]
fn a_passing_connection_test_refreshes_the_context_size() {
    let runtime = runtime("connection-test-passes");
    stage(&runtime, json!({}));
    let (port, requests) = serve(|path, _| {
        if path.ends_with("true_max_context_length") {
            (200, r#"{"value":13312}"#.to_owned())
        } else {
            (200, "data: [DONE]\n\n".to_owned())
        }
    });
    let id = koboldcpp_chat(&runtime, port, Some("Be brief."));
    runtime.test_chat_connection(&id).unwrap();
    let paths: Vec<String> = received(&requests)
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    assert_eq!(
        paths,
        [
            "/api/extra/generate/stream",
            "/api/extra/true_max_context_length"
        ]
    );
    let chat = runtime.open_chat(&id).unwrap();
    let config = runtime.config();
    let size = chat
        .setting(&config, Kind::Connection, "context_size")
        .unwrap();
    assert_eq!(size.value, json!(13312));
}

#[test]
fn the_connection_test_plans_without_a_budget() {
    let runtime = runtime("connection-test-no-preflight");
    stage(&runtime, json!({}));
    let (port, _requests) = serve(fixed_counter(999_999));
    let id = koboldcpp_chat(&runtime, port, Some(SYSTEM_PROMPT));
    populate(&runtime, &id, |chat| populate_long_transcript(chat, 6));
    set_connection(&runtime, &id, json!({"context_size": 1030}));
    set_samplers(&runtime, &id, json!({"max_tokens": 1024}));
    let adapter = runtime.connection(&id).unwrap();
    let planned = adapter.freeze_prompt_snapshot(RequestType::Completion, None, false);
    assert!(planned.is_err());
    let snapshot = adapter.connection_test_snapshot().unwrap();
    assert_eq!(snapshot.budget, None);
    assert!(!encode_request(&snapshot).is_empty());
}

// Overflow.

fn rejection(status: u16) -> TransportError {
    TransportError::RequestFailed {
        message: "Maximum context length exceeded.".to_owned(),
        status,
        body: r#"{"error":{"message":"Maximum context length exceeded."}}"#.to_owned(),
    }
}

#[test]
fn only_an_openrouter_400_for_a_routed_model_is_a_recoverable_overflow() {
    let runtime = runtime("overflow-recognition");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, None, json!({}));
    add_user_turn(&runtime, &id, "Hello there.");
    let snapshot = freeze(&runtime, &id);
    let recovers = |id: &str, error: &TransportError, snapshot: &Snapshot| {
        recoverable_overflow(&runtime, id, error, snapshot)
    };
    assert!(recovers(&id, &rejection(400), &snapshot));
    assert!(!recovers(&id, &rejection(503), &snapshot));
    for pseudo in ["openrouter/auto", "openrouter/free"] {
        set_connection(&runtime, &id, json!({"model": pseudo}));
        assert!(!recovers(&id, &rejection(400), &freeze(&runtime, &id)));
    }
    let id = koboldcpp_chat(&runtime, closed_port(), None);
    add_user_turn(&runtime, &id, "Hello there.");
    assert!(!recovers(&id, &rejection(400), &freeze(&runtime, &id)));
}

#[test]
fn a_recoverable_overflow_plans_again_within_one_margin_less() {
    let runtime = runtime("overflow-recovery");
    stage(&runtime, json!({}));
    stage_stub_account(&runtime);
    let connection = json!({"context_size": 8192, "account": STUB_ACCOUNT});
    let id = openrouter_chat(&runtime, Some("Be brief."), connection);
    add_user_turn(&runtime, &id, "Hello there.");
    let adapter = runtime.connection(&id).unwrap();
    let (_, snapshot) = adapter
        .build_provider_request(RequestType::Completion, None, false)
        .unwrap();
    assert_eq!(snapshot.overflow_retry, None);
    let recovered = adapter.recover(&rejection(400), &snapshot, None).unwrap();
    let (_, retry) = recovered.unwrap();
    assert_eq!(
        retry.overflow_retry.as_deref(),
        Some("Maximum context length exceeded.")
    );
    assert_eq!(retry.request_type, RequestType::Completion);
    assert_ne!(retry.id, snapshot.id);
    let refused = adapter.recover(&rejection(503), &snapshot, None).unwrap();
    assert!(refused.is_none());
}

// Usage.

#[test]
fn openrouter_reasoning_is_not_counted_twice() {
    let runtime = runtime("usage-reasoning");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, Some("Be brief."), json!({}));
    add_user_turn(&runtime, &id, "Hello there.");
    let snapshot = freeze(&runtime, &id);
    let chat = runtime.open_chat(&id).unwrap();
    let mut message = ModelMessage::new(&chat);
    message.content = "OK.".to_owned();
    message.completion_tokens = 142;
    message.reasoning_tokens = 30;
    let adapter = runtime.connection(&id).unwrap();
    finalize(&adapter, &mut message, 0, &snapshot);
    assert_eq!(
        (message.completion_tokens, message.reasoning_tokens),
        (112, 30)
    );
    message.completion_tokens = 142;
    finalize(&adapter, &mut message, 30, &snapshot);
    assert_eq!(message.completion_tokens, 142);
}

#[test]
fn openrouter_usage_teaches_the_prompt_shapes_margin() {
    let runtime = runtime("usage-parity");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, Some("Be brief."), json!({"context_size": 8192}));
    add_user_turn(&runtime, &id, "Hello there.");
    let adapter = runtime.connection(&id).unwrap();
    let mut snapshot = freeze(&runtime, &id);
    assert_eq!(snapshot.budget.unwrap().margin, 500);
    snapshot.measured_count = Some(Estimate::measured(100, Method::Tokenizer));
    snapshot.backend_count = Some(112);
    let chat = runtime.open_chat(&id).unwrap();
    let mut message = ModelMessage::new(&chat);
    finalize(&adapter, &mut message, 0, &snapshot);
    assert_eq!(freeze(&runtime, &id).budget.unwrap().margin, 12);
}

#[test]
fn openrouter_usage_calibrates_the_envelope() {
    let runtime = runtime("usage-calibration");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, Some("Be brief."), json!({"model": LLAMA}));
    add_user_turn(&runtime, &id, "Hello there.");
    let adapter = runtime.connection(&id).unwrap();
    let chat = runtime.open_chat(&id).unwrap();
    let mut message = ModelMessage::new(&chat);
    let mut sample = |snapshot: &mut Snapshot, overhead: i64| {
        let items = estimated_candidates(snapshot);
        snapshot.backend_count = Some(items + overhead);
        snapshot.served_provider = Some("DeepInfra".to_owned());
        finalize(&adapter, &mut message, 0, snapshot);
    };
    let mut two = freeze(&runtime, &id);
    assert!(
        two.plan
            .candidates
            .iter()
            .all(|item| item.estimate.method == Method::Tokenizer)
    );
    sample(&mut two, 20);
    add_model_turn(&runtime, &id, "Hi.");
    add_user_turn(&runtime, &id, "How are you?");
    let mut four = freeze(&runtime, &id);
    sample(&mut four, 30);
    let adapter = runtime.connection(&id).unwrap();
    let snapshot = adapter
        .freeze_prompt_snapshot(RequestType::Completion, None, false)
        .unwrap();
    let overhead = adapter.estimate_overhead(&snapshot).unwrap();
    let values: Vec<(Option<i64>, Method)> = overhead
        .iter()
        .map(|(_, estimate)| (estimate.value, estimate.method))
        .collect();
    assert_eq!(
        values,
        [
            (Some(20), Method::Calibrated),
            (Some(10), Method::Calibrated)
        ]
    );
    let items = estimated_candidates(&snapshot);
    assert_eq!(
        snapshot.measured_count,
        Some(Estimate::measured(items + 30, Method::Tokenizer))
    );
}

/// `LLAMA` via provider `Alpha`: a fixed 10 plus 5 per message beyond a prompt's items.
fn sample_alpha_envelope(runtime: &Runtime) {
    let id = openrouter_chat(runtime, Some("Be brief."), json!({"model": LLAMA}));
    add_user_turn(runtime, &id, "Hello there.");
    let chat = runtime.open_chat(&id).unwrap();
    let mut message = ModelMessage::new(&chat);
    let sample = |message: &mut ModelMessage, overhead: i64| {
        let mut snapshot = freeze(runtime, &id);
        let items = estimated_candidates(&snapshot);
        snapshot.backend_count = Some(items + overhead);
        snapshot.served_provider = Some("Alpha".to_owned());
        let adapter = runtime.connection(&id).unwrap();
        finalize(&adapter, message, 0, &snapshot);
    };
    sample(&mut message, 20);
    add_model_turn(runtime, &id, "Hi.");
    add_user_turn(runtime, &id, "How are you?");
    sample(&mut message, 30);
}

/// An OpenRouter chat on `LLAMA` pinned to the provider slug `alpha`, asking one question.
fn pinned_alpha_chat(runtime: &Runtime) -> String {
    let connection = json!({
        "model": LLAMA,
        "account": STUB_ACCOUNT,
        "context_size": 8192,
        "model_providers": ["alpha"],
    });
    stage_stub_account(runtime);
    let id = openrouter_chat(runtime, Some(SYSTEM_PROMPT), connection);
    add_user_turn(runtime, &id, "Hello there.");
    id
}

fn priced_overhead(runtime: &Runtime, id: &str) -> Vec<(Overhead, Option<i64>, Method)> {
    let adapter = runtime.connection(id).unwrap();
    let snapshot = freeze(runtime, id);
    let estimator = estimator(&adapter);
    estimator
        .build_prompt_estimate(&snapshot)
        .overhead
        .into_iter()
        .map(|(overhead, estimate)| (overhead, estimate.value, estimate.method))
        .collect()
}

#[test]
fn a_pinned_provider_slug_selects_the_fit_of_its_learned_name() {
    let runtime = runtime("calibration-pinned-slug");
    stage(&runtime, json!({}));
    let providers = r#"{"data":[{"slug":"alpha","name":"Alpha"}]}"#;
    let (port, _requests) = serve(move |_, _| (200, providers.to_owned()));
    let config = loopback_openrouter_config(&runtime, port);
    runtime
        .list_model_providers(config.provider(openrouter::KEY))
        .unwrap();
    sample_alpha_envelope(&runtime);
    let id = pinned_alpha_chat(&runtime);
    assert_eq!(
        priced_overhead(&runtime, &id),
        [
            (Overhead::MessageEnvelope, Some(10), Method::Calibrated),
            (Overhead::RequestOverhead, Some(10), Method::Calibrated),
        ]
    );
}

#[test]
fn a_pinned_provider_slug_without_a_learned_name_prices_the_fixed_overhead() {
    let runtime = runtime("calibration-pinned-slug-unnamed");
    stage(&runtime, json!({}));
    sample_alpha_envelope(&runtime);
    let id = pinned_alpha_chat(&runtime);
    let overhead = priced_overhead(&runtime, &id);
    assert_eq!(overhead[0].0, Overhead::MessageEnvelope);
    assert_eq!(overhead[0].2, Method::FixedOverhead);
}

#[test]
fn koboldcpp_counts_the_generated_content_and_reasoning() {
    let runtime = runtime("usage-koboldcpp");
    let (port, _requests) = serve(character_counter);
    let id = koboldcpp_chat(&runtime, port, None);
    add_user_turn(&runtime, &id, "Hello there.");
    let snapshot = freeze(&runtime, &id);
    let chat = runtime.open_chat(&id).unwrap();
    let mut message = ModelMessage::new(&chat);
    message.content = "Hi.".to_owned();
    message.reasoning = "Greet.".to_owned();
    let connection = runtime.connection(&id).unwrap();
    finalize(&connection, &mut message, 0, &snapshot);
    assert_eq!(
        (message.completion_tokens, message.reasoning_tokens),
        (4, 7)
    );
}

// The backend's other endpoints.

#[test]
fn stopping_koboldcpp_signals_its_abort_endpoint() {
    let runtime = runtime("abort");
    let (port, requests) = serve(|_, _| (200, r#"{"success":true}"#.to_owned()));
    let id = koboldcpp_chat(&runtime, port, None);
    let connection = runtime.connection(&id).unwrap();
    koboldcpp::KEY.adapter().abort_generation(&connection);
    assert_eq!(
        received(&requests),
        [("/api/extra/abort".to_owned(), "{}".to_owned())]
    );
    let id = koboldcpp_chat(&runtime, closed_port(), None);
    let connection = runtime.connection(&id).unwrap();
    koboldcpp::KEY.adapter().abort_generation(&connection);
}

#[test]
fn the_provider_names_the_model_it_serves() {
    let runtime = runtime("provider-model");
    let (port, _requests) = serve(|path, _| {
        assert_eq!(path, "/api/v1/model");
        (200, r#"{"result":"koboldcpp/stub-model"}"#.to_owned())
    });
    let id = koboldcpp_chat(&runtime, port, None);
    let connection = runtime.connection(&id).unwrap();
    let model = koboldcpp::KEY
        .adapter()
        .provider_model(&connection)
        .unwrap();
    assert_eq!(model.as_deref(), Some("stub-model"));
    let id = openrouter_chat(&runtime, None, json!({}));
    let connection = runtime.connection(&id).unwrap();
    let model = openrouter::KEY
        .adapter()
        .provider_model(&connection)
        .unwrap();
    assert_eq!(model.as_deref(), Some("test/model-1"));
}

// Context size retrieval.

#[test]
fn koboldcpp_resolves_its_max_context_endpoint() {
    let runtime = runtime("retrieval-endpoint");
    let id = koboldcpp_chat(&runtime, 5001, None);
    let chat = runtime.open_chat(&id).unwrap();
    assert_eq!(
        chat.endpoint_url(&runtime.config(), EndpointIntent::MaxContext)
            .unwrap()
            .as_deref(),
        Some("http://127.0.0.1:5001/api/extra/true_max_context_length")
    );
}

fn max_context(body: &'static str) -> (u16, Receiver<(String, String)>) {
    serve(move |_, _| (200, body.to_owned()))
}

#[test]
fn koboldcpp_reads_the_launched_window() {
    let runtime = runtime("retrieval-koboldcpp");
    let (port, _requests) = max_context(r#"{"value":13312}"#);
    let id = koboldcpp_chat(&runtime, port, None);
    assert_eq!(
        runtime.connection(&id).unwrap().max_context_size(),
        Some(13312)
    );
}

fn context_lengths(body: &str) -> Vec<Option<i64>> {
    decode_model_list(body, &mut ModelSlugs::default())
        .into_iter()
        .map(|model| model.context_length)
        .collect()
}

#[test]
fn openrouter_prefers_the_top_providers_window() {
    assert_eq!(
        context_lengths(&fixture("models.json")),
        [Some(262144), Some(2000000), Some(8192)]
    );
}

#[test]
fn openrouter_reads_the_selected_models_window() {
    let runtime = runtime("retrieval-openrouter");
    let models = static_fixture("models.json");
    let (port, requests) = serve(move |_, _| (200, models.to_owned()));
    let config = loopback_openrouter_config(&runtime, port);
    stage_stub_account(&runtime);
    let size = |connection: Value| {
        let mut connection = map(connection);
        connection.insert("account".to_owned(), json!(STUB_ACCOUNT));
        let chat = loopback_openrouter_chat(&config, Value::Object(connection));
        Connection::new(&runtime, &chat, &config)
            .unwrap()
            .max_context_size()
    };
    assert_eq!(size(json!({"model": "test/model-1"})), Some(262144));
    assert_eq!(size(json!({"model": "openrouter/auto"})), Some(2000000));
    assert_eq!(size(json!({"model": "test/absent"})), None);
    assert_eq!(size(json!({})), None);
    let paths: Vec<String> = received(&requests)
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    assert_eq!(paths, ["/api/v1/models"; 3]);
}

/// The context size the connection of the open chat `id` has once the adapter updated it.
fn prefill(runtime: &Runtime, id: &str) -> Option<i64> {
    let config = runtime.config();
    let mut chat = runtime.open_chat(id).unwrap();
    let adapter = runtime.connection(id).unwrap();
    update_chat_connection_context_size(&mut chat, &config, &adapter).unwrap();
    let size = chat
        .setting(&config, Kind::Connection, "context_size")
        .unwrap();
    size.value.as_i64()
}

#[test]
fn the_reported_window_fills_the_context_size_as_the_connection_allows() {
    let runtime = runtime("retrieval-prefill");
    let (port, _requests) = max_context(r#"{"value":13312}"#);
    let id = koboldcpp_chat(&runtime, port, None);
    assert_eq!(prefill(&runtime, &id), Some(13312));
    set_connection(&runtime, &id, json!({"context_size": 4096}));
    assert_eq!(prefill(&runtime, &id), Some(4096));
    set_connection(&runtime, &id, json!({"context_size_auto_update": true}));
    assert_eq!(prefill(&runtime, &id), Some(13312));
    let (port, _requests) = max_context("not json at all");
    let id = koboldcpp_chat(&runtime, port, None);
    assert_eq!(prefill(&runtime, &id), None);
    set_connection(&runtime, &id, json!({"context_size": 4096}));
    assert_eq!(prefill(&runtime, &id), Some(4096));
}

#[test]
fn a_generation_fills_a_missing_window_or_refuses_without_one() {
    let runtime = runtime("retrieval-ensure");
    let config = runtime.config();
    let (port, _requests) = max_context(r#"{"value":13312}"#);
    let id = koboldcpp_chat(&runtime, port, None);
    let mut chat = runtime.open_chat(&id).unwrap();
    ensure_chat_context_size(&mut chat, &config, &runtime.connection(&id).unwrap()).unwrap();
    let size = chat
        .setting(&config, Kind::Connection, "context_size")
        .unwrap();
    assert_eq!(size.value, json!(13312));
    let (port, _requests) = max_context("not json at all");
    let id = koboldcpp_chat(&runtime, port, None);
    let mut chat = runtime.open_chat(&id).unwrap();
    let error = ensure_chat_context_size(&mut chat, &config, &runtime.connection(&id).unwrap());
    assert!(error.unwrap_err().to_string().contains("context window"));
}

#[test]
fn opening_a_chat_fills_its_window() {
    let runtime = runtime("retrieval-open");
    let (port, _requests) = max_context(r#"{"value":13312}"#);
    let id = koboldcpp_chat(&runtime, port, Some("Be brief."));
    add_user_turn(&runtime, &id, "Hello.");
    runtime.close_chat(&id).unwrap();
    let events = runtime.stream_events();
    runtime.open_chat(&id).unwrap();
    wait_refreshed(&events, &id);
    let chat = runtime.with_chat(&id, |chat| chat.clone()).unwrap();
    let size = chat
        .setting(&runtime.config(), Kind::Connection, "context_size")
        .unwrap();
    assert_eq!(size.value, json!(13312));
}

// Koboldcpp's counts.

#[test]
fn koboldcpp_counts_each_item_less_its_empty_text_count_and_stamps_messages() {
    let runtime = runtime("counts-koboldcpp");
    stage(&runtime, json!({}));
    let (port, requests) = serve(character_counter);
    let id = koboldcpp_chat(&runtime, port, Some("Be brief."));
    let message = add_user_turn(&runtime, &id, "Hello there.");
    let snapshot = freeze(&runtime, &id);
    let estimates: Vec<(Option<i64>, Method)> = snapshot
        .plan
        .candidates
        .iter()
        .map(|item| (item.estimate.value, item.estimate.method))
        .collect();
    let system = "Be brief.".chars().count() as i64;
    let user = "User:\nHello there.\n\n".chars().count() as i64;
    assert_eq!(
        estimates,
        [
            (Some(system), Method::TokenCount),
            (Some(user), Method::TokenCount)
        ]
    );
    let prompt = "Be brief.\n\nUser:\nHello there.\n\nAssistant:\n";
    let measured = prompt.chars().count() as i64 + 1;
    assert_eq!(
        snapshot.measured_count,
        Some(Estimate::measured(measured, Method::TokenCount))
    );
    let chat = runtime.open_chat(&id).unwrap();
    let stamped = chat.find_message(&message).unwrap();
    assert_eq!(stamped.content_tokens().0, Some(12));
    let counted: Vec<String> = received(&requests)
        .into_iter()
        .map(|(_, body)| counted_prompt(&body))
        .collect();
    freeze(&runtime, &id);
    let recounted: Vec<String> = received(&requests)
        .into_iter()
        .map(|(_, body)| counted_prompt(&body))
        .collect();
    assert!(counted.contains(&"Hello there.".to_owned()));
    assert_eq!(recounted, [prompt]);
}

#[test]
fn koboldcpp_items_fall_back_to_estimates_when_the_backend_cannot_count() {
    let runtime = runtime("counts-koboldcpp-unreachable");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some("Be brief."));
    add_user_turn(&runtime, &id, "Hello there.");
    let snapshot = freeze(&runtime, &id);
    assert!(
        snapshot
            .plan
            .candidates
            .iter()
            .all(|item| item.estimate.method == Method::ByteClasses)
    );
    assert_eq!(snapshot.measured_count, None);
}

#[test]
fn koboldcpp_recounts_and_restamps_a_stale_content_count() {
    let runtime = runtime("counts-koboldcpp-stale");
    stage(&runtime, json!({}));
    let (port, requests) = serve(character_counter);
    let id = koboldcpp_chat(&runtime, port, Some("Be brief."));
    let user = add_user_turn(&runtime, &id, "Hello.");
    let model = add_model_turn(&runtime, &id, "A reply.");
    runtime
        .with_chat(&id, |chat| {
            let Message::Model(message) = &mut chat.turns[1].alternates[0] else {
                unreachable!("the second turn is the model's");
            };
            message.content_tokens = Some(7);
            message.content_hash = Some(hash_context_content("An old reply."));
        })
        .unwrap();
    let snapshot = freeze(&runtime, &id);
    let turns: Vec<Option<i64>> = snapshot
        .plan
        .candidates
        .iter()
        .filter(|item| item.source_message.is_some())
        .map(|item| item.estimate.value)
        .collect();
    let count = |text: &str| Some(text.chars().count() as i64);
    assert_eq!(
        turns,
        [
            count("User:\nHello.\n\n"),
            count("Assistant:\nA reply.\n\n")
        ]
    );
    let chat = runtime.open_chat(&id).unwrap();
    let stamp = |message_id: &str| {
        let (tokens, hash) = chat.find_message(message_id).unwrap().content_tokens();
        (tokens, hash.map(str::to_owned))
    };
    assert_eq!(
        stamp(&user),
        (Some(6), Some(hash_context_content("Hello.")))
    );
    assert_eq!(
        stamp(&model),
        (Some(8), Some(hash_context_content("A reply.")))
    );
    let counted: Vec<String> = received(&requests)
        .into_iter()
        .map(|(_, body)| counted_prompt(&body))
        .collect();
    assert_eq!(
        counted,
        [
            "",
            "Be brief.",
            "Hello.",
            "User:\n",
            "\n\n",
            "A reply.",
            "Assistant:\n",
            "Be brief.\n\nUser:\nHello.\n\nAssistant:\nA reply.\n\nAssistant:\n",
        ]
    );
}

#[test]
fn koboldcpp_content_counts_skip_empty_text_and_fail_to_none_after_the_offset() {
    let runtime = runtime("counts-koboldcpp-offset");
    let answered = AtomicUsize::new(0);
    let (port, requests) = serve(move |_, _| match answered.fetch_add(1, Ordering::SeqCst) {
        0 => (200, r#"{"value":2}"#.to_owned()),
        1 => (200, r#"{"value":9}"#.to_owned()),
        2 => (200, r#"{"value":12}"#.to_owned()),
        _ => (500, String::new()),
    });
    let id = koboldcpp_chat(&runtime, port, Some("Be brief."));
    let connection = runtime.connection(&id).unwrap();
    let count = |text| {
        koboldcpp::KEY
            .adapter()
            .count_content_tokens(&connection, text)
    };
    assert_eq!(count(""), None);
    assert!(received(&requests).is_empty());
    assert_eq!(count("The road is long."), Some(7));
    assert_eq!(count("Beyond the village."), Some(10));
    assert_eq!(count("After the well runs dry."), None);
    let counted: Vec<String> = received(&requests)
        .into_iter()
        .map(|(_, body)| counted_prompt(&body))
        .collect();
    assert_eq!(
        counted,
        [
            "",
            "The road is long.",
            "Beyond the village.",
            "After the well runs dry."
        ]
    );
}

// OpenRouter's counts and canonical slugs.

#[test]
fn the_model_list_resolves_aliases() {
    let mut slugs = ModelSlugs::default();
    let model = "mistralai/mistral-large";
    assert_eq!(vocabulary(model, &slugs), None);
    decode_model_list(&fixture("models-alias.json"), &mut slugs);
    assert_eq!(
        canonicalize_model_name(model, &slugs),
        Some("mistral-large-2411")
    );
    assert_eq!(vocabulary(model, &slugs), Some("mistral"));
}

#[test]
fn the_model_list_drops_unresolvable_aliases() {
    let mut slugs = ModelSlugs::default();
    let models = decode_model_list(&fixture("models-tilde-alias.json"), &mut slugs);
    let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, ["moonshotai/kimi-k3"]);
    let alias = "~moonshotai/kimi-latest";
    assert_eq!(vocabulary(alias, &slugs), None);
}

#[test]
fn listing_openrouter_models_records_their_slugs_for_counting() {
    let runtime = runtime("counts-openrouter-slugs");
    stage(&runtime, json!({}));
    let models = static_fixture("models-alias.json");
    let (port, _requests) = serve(move |_, _| (200, models.to_owned()));
    let config = loopback_openrouter_config(&runtime, port);
    stage_stub_account(&runtime);
    let connection = json!({"model": "mistralai/mistral-large", "account": STUB_ACCOUNT});
    let chat = loopback_openrouter_chat(&config, connection);
    let adapter = Connection::new(&runtime, &chat, &config).unwrap();
    let before = adapter.freeze_prompt_snapshot(RequestType::Completion, None, false);
    assert_eq!(before.unwrap().measured_count, None);
    let models = adapter.list_models().unwrap();
    assert_eq!(models[0].name, "Mistral Large");
    let after = adapter.freeze_prompt_snapshot(RequestType::Completion, None, false);
    assert_eq!(
        after.unwrap().measured_count.unwrap().method,
        Method::Tokenizer
    );
}

#[test]
fn openrouter_counts_render_the_proxy_template() {
    let runtime = runtime("counts-openrouter-proxy");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, Some(SYSTEM_PROMPT), json!({}));
    add_user_turn(&runtime, &id, "Hello.");
    assert_eq!(
        render_proxy_prompt(&freeze(&runtime, &id)),
        format!(
            "<|im_start|>system\n{SYSTEM_PROMPT}<|im_end|>\n<|im_start|>user\nHello.<|im_end|>\n\
             <|im_start|>assistant\n"
        )
    );
}

#[test]
fn openrouter_counts_through_the_selected_vocabulary() {
    let runtime = runtime("counts-openrouter-vocabulary");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, Some(SYSTEM_PROMPT), json!({"model": LLAMA}));
    populate(&runtime, &id, populate_standard_transcript);
    let snapshot = freeze(&runtime, &id);
    let vocabulary = runtime.vocabulary("llama3").unwrap();
    let count = vocabulary.count(&render_proxy_prompt(&snapshot)).unwrap() as i64;
    assert_eq!(
        snapshot.measured_count,
        Some(Estimate::measured(count, Method::Tokenizer))
    );
    set_connection(&runtime, &id, json!({"model": "anthropic/claude-sonnet-5"}));
    assert_eq!(freeze(&runtime, &id).measured_count, None);
}

// Model and provider listings.

#[test]
fn openrouter_lists_its_models() {
    let runtime = runtime("listing-openrouter");
    let models = static_fixture("models.json");
    let (port, requests) = serve(move |_, _| (200, models.to_owned()));
    let config = loopback_openrouter_config(&runtime, port);
    stage_stub_account(&runtime);
    let chat = loopback_openrouter_chat(&config, json!({"account": STUB_ACCOUNT}));
    let adapter = Connection::new(&runtime, &chat, &config).unwrap();
    let names: Vec<String> = adapter
        .list_models()
        .unwrap()
        .into_iter()
        .map(|model| model.name)
        .collect();
    assert_eq!(names, ["Model One", "Auto Router", "Model Three"]);
    let paths: Vec<String> = received(&requests)
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    assert_eq!(paths, ["/api/v1/models"]);
}

#[test]
fn openrouter_lists_its_model_providers_without_a_chat_and_records_their_names() {
    let runtime = runtime("listing-model-providers");
    stage(&runtime, json!({}));
    let providers = static_fixture("providers.json");
    let reply = [
        r#"data: {"choices":[{"delta":{"content":"OK."},"finish_reason":"stop"}]}"#,
        "",
        "data: [DONE]",
        "",
        "",
    ]
    .join("\n");
    let (port, requests) = serve(move |path, _| match path {
        "/api/v1/providers" => (200, providers.to_owned()),
        _ => (200, reply.clone()),
    });
    let config = loopback_openrouter_config(&runtime, port);
    let listed: Vec<(String, String)> = runtime
        .list_model_providers(config.provider(openrouter::KEY))
        .unwrap()
        .into_iter()
        .map(|provider| (provider.id, provider.name))
        .collect();
    let named = |id: &str, name: &str| (id.to_owned(), name.to_owned());
    assert_eq!(
        listed,
        [
            named("atlas-cloud", "AtlasCloud"),
            named("chutes", "Chutes"),
            named("nameless", "nameless"),
        ]
    );
    stage_stub_account(&runtime);
    let routed =
        json!({"account": STUB_ACCOUNT, "context_size": 8192, "model_providers": ["chutes"]});
    let id = openrouter_chat(&runtime, None, routed);
    let generation = runtime.prepare_chat_send(&id, "Hello there.").unwrap();
    let chat = runtime.with_chat(&id, |chat| chat.clone()).unwrap();
    Connection::new(&runtime, &chat, &config)
        .unwrap()
        .stream(generation);
    let paths: Vec<String> = received(&requests)
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    assert_eq!(paths, ["/api/v1/providers", "/api/v1/chat/completions"]);
}

#[test]
fn koboldcpp_lists_no_models_or_model_providers() {
    let runtime = runtime("listing-koboldcpp");
    let id = koboldcpp_chat(&runtime, closed_port(), None);
    let adapter = runtime.connection(&id).unwrap();
    assert_eq!(
        adapter.list_models().unwrap_err().to_string(),
        "Model picker is not available for provider \"KoboldCPP\"."
    );
    let config = runtime.config();
    assert_eq!(
        runtime
            .list_model_providers(config.provider(koboldcpp::KEY))
            .unwrap_err()
            .to_string(),
        "Model providers are not available for provider \"KoboldCPP\"."
    );
}

#[test]
fn a_library_connection_lists_its_models_with_its_values_applied() {
    let runtime = runtime("listing-library");
    assert_eq!(
        runtime
            .list_library_connection_models(None, &Map::new())
            .unwrap_err()
            .to_string(),
        "Choose a connection provider first."
    );
    let values = map(json!({"provider": "koboldcpp"}));
    assert_eq!(
        runtime
            .list_library_connection_models(None, &values)
            .unwrap_err()
            .to_string(),
        "Model picker is not available for provider \"KoboldCPP\"."
    );
    let values = map(json!({"provider": "koboldcpp", "protocol": "text_completions"}));
    let name = runtime
        .save_library_object(Kind::Connection, None, "Local", &values)
        .unwrap();
    assert_eq!(
        runtime
            .list_library_connection_models(Some(&name), &Map::new())
            .unwrap_err()
            .to_string(),
        "Model picker is not available for provider \"KoboldCPP\"."
    );
}

#[test]
fn only_openrouter_connections_hold_the_routing_fields() {
    let config = Config::default();
    for key in [
        "model_providers",
        "model_quantizations",
        "allow_fallback_providers",
    ] {
        assert!(!ConnectionPreset::is_universal_field(key));
        assert!(ConnectionPreset::persists(
            key,
            config.provider(openrouter::KEY)
        ));
        assert!(!ConnectionPreset::persists(
            key,
            config.provider(koboldcpp::KEY)
        ));
    }
    assert!(ConnectionPreset::is_universal_field("context_size"));
}

#[test]
fn a_connection_preset_keeps_its_routing() {
    let runtime = runtime("routing-preset");
    let values = map(json!({
        "provider": "openrouter",
        "protocol": "chat_completions",
        "model_providers": ["chutes"],
        "allow_fallback_providers": false,
    }));
    let name = runtime
        .save_library_object(Kind::Connection, None, "Routing preset", &values)
        .unwrap();
    let config = runtime.config();
    let preset = config
        .connection_presets
        .iter()
        .find(|preset| preset.name == name)
        .unwrap();
    assert_eq!(preset.model_providers, ["chutes"]);
    assert!(!preset.allow_fallback_providers);
}

#[test]
fn a_chat_closed_while_its_metadata_is_fetched_learns_nothing() {
    let runtime = Arc::new(runtime("retrieval-closed"));
    let chat_id: Arc<std::sync::OnceLock<String>> = Arc::default();
    let (closer, id_cell) = (Arc::clone(&runtime), Arc::clone(&chat_id));
    let (port, _requests) = serve(move |_, _| {
        closer.close_chat(id_cell.get().unwrap()).unwrap();
        (200, r#"{"value":13312}"#.to_owned())
    });
    let id = koboldcpp_chat(&runtime, port, None);
    chat_id.set(id.clone()).unwrap();
    runtime.refresh_chat_connection_metadata(&id).unwrap();
    assert!(runtime.with_chat(&id, |_| ()).is_err());
    let state = scratch::chats_dir("retrieval-closed")
        .join(&id)
        .join("state.json");
    assert!(!fs::read_to_string(state).unwrap().contains("context_size"));
}

#[test]
fn a_chat_closed_and_reopened_while_its_metadata_is_fetched_learns_nothing() {
    let runtime = Arc::new(runtime("retrieval-reopened"));
    let chat_id: Arc<std::sync::OnceLock<String>> = Arc::default();
    let fetches = AtomicUsize::new(0);
    let (reopener, id_cell) = (Arc::clone(&runtime), Arc::clone(&chat_id));
    let (port, _requests) = serve(move |_, _| {
        if fetches.fetch_add(1, Ordering::SeqCst) > 0 {
            return (200, r#"{"value":8192}"#.to_owned());
        }
        let id = id_cell.get().unwrap();
        reopener.close_chat(id).unwrap();
        reopener.open_chat(id).unwrap();
        (200, r#"{"value":13312}"#.to_owned())
    });
    let id = koboldcpp_chat(&runtime, port, None);
    chat_id.set(id.clone()).unwrap();
    let mark = logs::mark();
    let events = runtime.stream_events();
    runtime.refresh_chat_connection_metadata(&id).unwrap();
    wait_refreshed(&events, &id);
    let chat = runtime.with_chat(&id, |chat| chat.clone()).unwrap();
    let size = chat
        .setting(&runtime.config(), Kind::Connection, "context_size")
        .unwrap();
    assert_eq!(size.value, json!(8192));
    let reports = logs::reports_since(mark, &id);
    assert_eq!(reports.len(), 1);
    assert!(reports[0].starts_with("WARN "));
    assert!(reports[0].contains("learned nothing"));
}

// Inspection.

/// A koboldcpp token counter answering `count` for any text but empty text, which it refuses.
fn fixed_counter(count: i64) -> impl Fn(&str, &str) -> (u16, String) + Send + Sync + 'static {
    move |path, body| {
        if !path.ends_with("tokencount") || counted_prompt(body).is_empty() {
            return (500, String::new());
        }
        (200, json!({"value": count}).to_string())
    }
}

fn set_samplers(runtime: &Runtime, id: &str, values: Value) {
    let patch = settings_patch!(sampler_overrides: map(values));
    update(runtime, id, patch);
}

fn inspect(runtime: &Runtime, id: &str) -> Value {
    decode(&runtime.inspect_chat_send(id, "").unwrap())
}

fn budget_value(inspection: &Value, key: &str) -> i64 {
    let rows = inspection["budget"]["rows"].as_array().unwrap();
    let row = rows.iter().find(|row| row["key"] == key).unwrap();
    row["value"].as_i64().unwrap()
}

#[test]
fn inspecting_a_send_shows_its_formatted_content_and_changes_nothing() {
    let runtime = runtime("inspect-send");
    stage(&runtime, json!({}));
    let values = map(json!({"rows": [{"section": "system_prompt"}], "trim_spaces": true}));
    runtime
        .save_library_object(Kind::ContextTemplate, Some("Default"), "Default", &values)
        .unwrap();
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate(&runtime, &id, populate_standard_transcript);
    let before = runtime.open_chat(&id).unwrap();
    let inspection = decode(&runtime.inspect_chat_send(&id, "  And then?  ").unwrap());
    let artifact = inspection["artifact"].as_str().unwrap();
    assert!(artifact.ends_with("User:\nAnd then?\n\nAssistant:\n"));
    let items = &inspection["tree"]["children"][0]["children"];
    assert_eq!(items.as_array().unwrap().len(), 6);
    assert_eq!(runtime.open_chat(&id).unwrap(), before);
    let chat_dir = scratch::chats_dir("inspect-send").join(&id);
    assert!(!Store::new(&chat_dir).dir().exists());
    assert_eq!(
        runtime.inspect_chat_send(&id, "   ").unwrap(),
        runtime.inspect_chat_send(&id, "").unwrap()
    );
}

#[test]
fn inspecting_a_continue_leaves_the_message_open() {
    let runtime = runtime("inspect-continue");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate(&runtime, &id, populate_standard_transcript);
    let tail = tail_turn_id(&runtime, &id);
    let inspection = decode(&runtime.inspect_chat_continue(&id, &tail).unwrap());
    let artifact = inspection["artifact"].as_str().unwrap();
    assert!(artifact.ends_with("Its first customer was the sunrise itself."));
    let names: Vec<&Value> = inspection["tree"]["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| &node["name"])
        .collect();
    assert_eq!(names, ["items", "story_string", "filler_message"]);
    let first = runtime.open_chat(&id).unwrap().turns[0].id.clone();
    let error = runtime.inspect_chat_continue(&id, &first).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Only the newest message can be continued."
    );
}

#[test]
fn inspecting_refuses_as_generating_does() {
    let runtime = runtime("inspect-refusals");
    stage(&runtime, json!({}));
    let bare = runtime.create_chat(None);
    let error = runtime.inspect_chat_send(&bare, "Hello.").unwrap_err();
    assert_eq!(error.to_string(), "Choose a connection provider first.");
    let id = openrouter_chat(&runtime, Some(SYSTEM_PROMPT), json!({}));
    populate(&runtime, &id, populate_standard_transcript);
    let tail = tail_turn_id(&runtime, &id);
    let error = runtime.inspect_chat_continue(&id, &tail).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Continuing a message requires a text-completions connection."
    );
    runtime
        .with_chat(&id, |chat| chat.streaming = true)
        .unwrap();
    let error = runtime.inspect_chat_swipe(&id, &tail).unwrap_err();
    assert_eq!(error.to_string(), "Streaming in progress.");
}

#[test]
fn an_impossible_window_inspects_as_over_budget() {
    let runtime = runtime("inspect-impossible-window");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(
        &runtime,
        closed_port(),
        Some("You are a concise storyteller."),
    );
    add_user_turn(&runtime, &id, "Hello there.");
    set_connection(&runtime, &id, json!({"context_size": 100}));
    set_samplers(&runtime, &id, json!({"max_tokens": 256}));
    let inspection = inspect(&runtime, &id);
    assert_eq!(inspection["budget"]["over"], true);
    assert_eq!(budget_value(&inspection, "effective"), -156);
    assert!(budget_value(&inspection, "remaining") < 0);
    assert_eq!(inspection["budget"]["used"], inspection["tree"]["total"]);
}

#[test]
fn a_measured_count_reaches_the_inspection() {
    let runtime = runtime("inspect-measured");
    stage(&runtime, json!({}));
    let (port, _requests) = serve(fixed_counter(1234));
    let id = koboldcpp_chat(&runtime, port, Some(SYSTEM_PROMPT));
    populate(&runtime, &id, populate_standard_transcript);
    let count = inspect(&runtime, &id)["count"].clone();
    assert_eq!(
        count,
        json!({"unit": "tokens", "value": 1234, "method": "token_count", "confidence": 1.0})
    );
}

#[test]
fn the_count_is_null_when_the_backend_is_unreachable() {
    let runtime = runtime("inspect-unreachable");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate(&runtime, &id, populate_standard_transcript);
    let inspection = inspect(&runtime, &id);
    assert!(inspection["count"].is_null());
    assert!(inspection["tree"]["total"].as_i64().unwrap() > 0);
}

#[test]
fn the_count_is_absent_on_the_estimate_path() {
    let runtime = runtime("inspect-estimate-path");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, Some(SYSTEM_PROMPT), json!({}));
    populate(&runtime, &id, populate_standard_transcript);
    assert!(inspect(&runtime, &id)["count"].is_null());
}

#[test]
fn the_count_supersedes_the_estimate_as_used() {
    let runtime = runtime("inspect-count-used");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate(&runtime, &id, populate_standard_transcript);
    set_connection(&runtime, &id, json!({"context_size": 4096}));
    let estimated = inspect(&runtime, &id);
    assert_eq!(estimated["budget"]["used"], estimated["tree"]["total"]);
    let (port, _requests) = serve(fixed_counter(1234));
    set_connection(&runtime, &id, json!({"port": port}));
    let measured = inspect(&runtime, &id);
    assert_eq!(measured["budget"]["used"], 1234);
    assert_eq!(budget_value(&measured, "remaining"), 4096 - 1024 - 1234);
}

// OpenRouter's model canonicalization.

#[test]
fn openrouter_exceptions_canonicalize_inspected_models() {
    let canonical = |model| canonicalize_model_name(model, &ModelSlugs::default());
    assert_eq!(canonical("thedrummer/rocinante-12b"), Some("mistral-nemo"));
    assert_eq!(canonical("microsoft/wizardlm-2-8x22b"), Some("mixtral"));
    assert_eq!(
        canonical("deepseek/deepseek-r1-distill-llama-70b"),
        Some("llama-3")
    );
    assert_eq!(canonical("gryphe/mythomax-l2-13b"), Some("llama-2"));
    assert_eq!(canonical("mancer/weaver"), Some("llama-2"));
    assert_eq!(
        vocabulary("thedrummer/rocinante-12b", &ModelSlugs::default()),
        Some("mistral-tekken")
    );
}

#[test]
fn openrouter_fragments_parse_publisher_generations() {
    let canonical = |model| canonicalize_model_name(model, &ModelSlugs::default());
    assert_eq!(
        canonical("meta-llama/llama-3.1-8b-instruct"),
        Some("llama-3")
    );
    assert_eq!(canonical("google/gemma-4-31b-it:free"), Some("gemma-4"));
    assert_eq!(canonical("google/gemini-2.5-flash"), Some("gemini-2"));
    assert_eq!(canonical("openai/gpt-5.4-mini:batch"), Some("gpt-5"));
    assert_eq!(canonical("openai/o3-mini-high"), Some("o3"));
    assert_eq!(canonical("mistralai/ministral-8b-2512"), Some("ministral"));
    assert_eq!(
        canonical("mistralai/mixtral-8x22b-instruct"),
        Some("mixtral")
    );
    assert_eq!(canonical("z-ai/glm-5.2"), Some("glm-5"));
    assert_eq!(canonical("qwen/qwen3.6-35b-a3b"), Some("qwen-3.6"));
    assert_eq!(canonical("moonshotai/kimi-k2.7-code"), Some("kimi-k2"));
}

#[test]
fn openrouter_model_ids_are_lowercased() {
    assert_eq!(
        canonicalize_model_name("Meta-Llama/Llama-3.1-8B-Instruct", &ModelSlugs::default()),
        Some("llama-3")
    );
}

#[test]
fn the_longest_openrouter_fragment_wins() {
    let canonical = |model| canonicalize_model_name(model, &ModelSlugs::default());
    assert_eq!(canonical("openai/gpt-4o-mini"), Some("gpt-4o"));
    assert_eq!(canonical("openai/gpt-4.1-nano"), Some("gpt-4.1"));
    assert_eq!(canonical("openai/gpt-4-turbo"), Some("gpt-4"));
    assert_eq!(canonical("cohere/command-r7b-12-2024"), Some("command-r7b"));
    assert_eq!(
        canonical("cohere/command-r-plus-08-2024"),
        Some("command-r")
    );
    assert_eq!(canonical("qwen/qwen3.5-27b"), Some("qwen-3.5"));
    assert_eq!(canonical("qwen/qwen3-coder-next"), Some("qwen-3"));
}

#[test]
fn unmapped_models_canonicalize_to_nothing() {
    let canonical = |model| canonicalize_model_name(model, &ModelSlugs::default());
    assert_eq!(canonical("openrouter/auto"), None);
    assert_eq!(canonical("openrouter/free"), None);
    assert_eq!(canonical("anthropic/claude-sonnet-5"), None);
    assert_eq!(canonical("x-ai/grok-4.5"), None);
    assert_eq!(canonical("~moonshotai/kimi-latest"), None);
    assert_eq!(canonical("mistralai/mistral-large"), None);
    assert_eq!(canonical(""), None);
    assert_eq!(canonical(":free"), None);
}

#[test]
fn a_provider_without_canonicalization_selects_no_vocabulary() {
    let runtime = runtime("canonical-none");
    let adapter = koboldcpp::KEY.adapter();
    let model = "meta-llama/llama-3.1-8b-instruct";
    assert_eq!(adapter.canonicalize_model_name(&runtime, model), None);
    let adapter = openrouter::KEY.adapter();
    assert_eq!(
        adapter.canonicalize_model_name(&runtime, model),
        Some("llama-3")
    );
}

// The registry.

#[test]
fn the_registry_lists_each_provider_once_with_what_it_needs() {
    let keys: Vec<ProviderKey> = ProviderKey::all().collect();
    assert_eq!(keys, [koboldcpp::KEY, codex::KEY, openrouter::KEY]);
    assert_eq!(ADAPTERS.len(), keys.len());
    let unique: HashSet<ProviderKey> = keys.iter().copied().collect();
    assert_eq!(unique.len(), keys.len());
    let config = Config::default();
    let shipped: Vec<ProviderKey> = (config.providers.iter())
        .map(|provider| provider.key)
        .collect();
    assert_eq!(shipped, keys);
    for adapter in ADAPTERS {
        let key = adapter.key();
        assert_eq!(key.label(), adapter.label());
        assert!(!adapter.label().trim().is_empty(), "{key:?}");
        let provider = adapter.shipped();
        assert_eq!(provider.key, key);
        for protocol in [Protocol::TextCompletions, Protocol::ChatCompletions] {
            if !adapter.supported_samplers(protocol).is_empty() {
                assert!(
                    provider.protocols().contains(&protocol),
                    "{key:?} takes {protocol:?} samplers but ships no endpoint for it"
                );
            }
        }
        for &field in adapter.connection_fields() {
            assert!(ConnectionPreset::is_known_field(field), "{key:?}: {field}");
            assert!(
                !ConnectionPreset::is_universal_field(field),
                "{key:?}: {field}"
            );
        }
    }
}

#[test]
fn a_provider_key_is_its_registered_name() {
    for key in ProviderKey::all() {
        assert_eq!(ProviderKey::parse(key.name()), Some(key));
        assert_eq!(serde_json::to_value(key).unwrap(), json!(key.name()));
        let read: ProviderKey = serde_json::from_value(json!(key.name())).unwrap();
        assert_eq!(read, key);
    }
    assert_eq!(
        serde_json::to_value(koboldcpp::KEY).unwrap(),
        json!("koboldcpp")
    );
    assert_eq!(
        serde_json::to_value(openrouter::KEY).unwrap(),
        json!("openrouter")
    );
    assert_eq!(
        serde_json::to_value(codex::KEY).unwrap(),
        json!("openai-codex")
    );
    assert_eq!(ProviderKey::parse("ollama"), None);
    assert_eq!(ProviderKey::parse("KoboldCPP"), None);
    assert!(serde_json::from_value::<ProviderKey>(json!("ollama")).is_err());
}

/// Every file under `dir`, recursively.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files(&path));
        } else {
            found.push(path);
        }
    }
    found
}

#[test]
fn no_source_file_outside_the_provider_module_names_a_provider() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let names: Vec<String> = ProviderKey::all()
        .flat_map(|key| [key.name(), key.label()])
        .map(str::to_lowercase)
        .collect();
    let mut named = Vec::new();
    for path in files(&src) {
        if path.starts_with(src.join("provider"))
            || path.file_name().is_some_and(|name| name == "tests.rs")
        {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let text = text.to_lowercase();
        for name in names.iter().filter(|name| text.contains(name.as_str())) {
            named.push(format!("{} names {name}", path.display()));
        }
    }
    assert_eq!(named, Vec::<String>::new());
}

// Accounts.

#[test]
fn the_connection_test_and_the_model_listing_read_the_account() {
    let runtime = runtime("account-connection-test");
    stage(&runtime, json!({}));
    let models = static_fixture("models.json");
    let (port, requests) = serve_whole(move |path, _| match path {
        "/api/v1/models" => (200, models.to_owned()),
        _ => (200, "data: [DONE]\n\n".to_owned()),
    });
    let config = loopback_openrouter_config(&runtime, port);
    stage_account(&runtime, openrouter::KEY, "Personal", "personal-key");
    let connection = |account: Value| {
        let values = json!({"model": "test/model-1", "account": account});
        let chat = loopback_openrouter_chat(&config, values);
        Connection::new(&runtime, &chat, &config).unwrap()
    };
    let personal = connection(json!("Personal"));
    personal.test_connection().unwrap();
    assert_eq!(personal.list_models().unwrap().len(), 3);
    let none = connection(Value::Null);
    let gone = connection(json!("Gone"));
    for (connection, refusal) in [
        (&none, "API key is required."),
        (&gone, "OpenRouter has no account named \"Gone\"."),
    ] {
        assert_eq!(
            connection.test_connection().unwrap_err().to_string(),
            refusal
        );
        assert_eq!(connection.list_models().unwrap_err().to_string(), refusal);
    }
    let sent: Vec<(String, Option<String>)> = (requests.try_iter())
        .map(|request| (request.path.clone(), request.bearer()))
        .collect();
    let personal = Some("personal-key".to_owned());
    assert_eq!(
        sent,
        [
            ("/api/v1/chat/completions".to_owned(), personal.clone()),
            ("/api/v1/models".to_owned(), personal)
        ]
    );
    for (account, refusal) in [
        (Value::Null, "API key is required."),
        (json!("Gone"), "OpenRouter has no account named \"Gone\"."),
    ] {
        let values = map(json!({"provider": "openrouter", "account": account}));
        let listed = runtime.list_library_connection_models(None, &values);
        assert_eq!(
            listed.unwrap_err().to_string(),
            refusal,
            "the library's listing"
        );
    }
}

#[test]
fn a_provider_needing_no_key_sends_its_accounts_or_none() {
    let runtime = runtime("account-koboldcpp");
    stage(&runtime, json!({}));
    let (port, requests) = serve_whole(|_, _| (200, "data: [DONE]\n\n".to_owned()));
    let id = koboldcpp_chat(&runtime, port, Some("Be brief."));
    runtime.test_chat_connection(&id).unwrap();
    runtime.add_account(koboldcpp::KEY, "Home").unwrap();
    set_connection(&runtime, &id, json!({"account": "Home"}));
    runtime.test_chat_connection(&id).unwrap();
    stage_account(&runtime, koboldcpp::KEY, "Home", "home-key");
    runtime.test_chat_connection(&id).unwrap();
    set_connection(&runtime, &id, json!({"account": "Gone"}));
    assert_eq!(
        runtime.test_chat_connection(&id).unwrap_err().to_string(),
        "KoboldCPP has no account named \"Gone\"."
    );
    let bearers: Vec<Option<String>> = (requests.try_iter())
        .filter(|request| request.path == "/api/extra/generate/stream")
        .map(|request| request.bearer())
        .collect();
    assert_eq!(bearers, [None, None, Some("home-key".to_owned())]);
}

#[test]
fn a_key_provider_holds_a_key_and_a_login_provider_a_login() {
    let runtime = runtime("account-credential-state");
    for adapter in ADAPTERS {
        let key = adapter.key();
        runtime.add_account(key, "Empty").unwrap();
        stage_account(&runtime, key, "Keyed", "a-key");
        let state = |account| adapter.credential_state(&runtime, account);
        if key == codex::KEY {
            let logged_in = |logged_in| CredentialState::Login { logged_in };
            assert_eq!(state("Empty"), logged_in(false));
            assert_eq!(state("Keyed"), logged_in(false));
            assert_eq!(state("Gone"), logged_in(false));
            stage_login(&runtime, "Logged", 3600);
            assert_eq!(state("Logged"), logged_in(true));
            continue;
        }
        assert_eq!(state("Empty"), CredentialState::Key { present: false });
        assert_eq!(state("Keyed"), CredentialState::Key { present: true });
        assert_eq!(state("Gone"), CredentialState::Key { present: false });
    }
}

// OpenAI Codex.

/// A Codex chat on `gpt-5.3-codex` for [`CODEX_ACCOUNT`], with `connection` over it.
fn codex_chat(runtime: &Runtime, system_prompt: Option<&str>, connection: Value) -> String {
    let mut values = map(json!({"model": "gpt-5.3-codex", "account": CODEX_ACCOUNT}));
    values.extend(map(connection));
    open_chat(runtime, codex::KEY, system_prompt, Value::Object(values))
}

/// The chat's connection with Codex on loopback.
fn codex_connection<'a>(
    runtime: &'a Runtime,
    id: &str,
    backend: u16,
    issuer: u16,
) -> Connection<'a> {
    let config = loopback_codex_config(runtime, backend, issuer);
    let chat = runtime.with_chat(id, |chat| chat.clone()).unwrap();
    Connection::new(runtime, &chat, &config).unwrap()
}

#[test]
fn codex_ships_its_backend_and_issuer_and_takes_a_login_and_a_model() {
    let adapter = codex::KEY.adapter();
    assert_eq!(
        (codex::KEY.name(), adapter.label()),
        ("openai-codex", "OpenAI Codex")
    );
    let config = Config::default();
    let provider = config.provider(codex::KEY);
    assert_eq!(provider.category, ProviderCategory::OauthSubscription);
    assert!(!provider.category.auth_required());
    assert_eq!(provider.connection_fields(), ["model"]);
    let urls: Vec<(EndpointIntent, String)> = (provider.endpoints.iter())
        .map(|endpoint| {
            (
                endpoint.intent,
                provider.endpoint_url(endpoint.intent).unwrap(),
            )
        })
        .collect();
    let url = |intent, url: &str| (intent, url.to_owned());
    assert_eq!(
        urls,
        [
            url(
                EndpointIntent::ChatCompletions,
                "https://chatgpt.com/backend-api/codex/responses"
            ),
            url(
                EndpointIntent::ModelList,
                "https://chatgpt.com/backend-api/codex/models?client_version=99.0.0"
            ),
            url(
                EndpointIntent::Authorize,
                "https://auth.openai.com/oauth/authorize"
            ),
            url(EndpointIntent::Token, "https://auth.openai.com/oauth/token"),
            url(
                EndpointIntent::Revoke,
                "https://auth.openai.com/oauth/revoke"
            ),
            url(
                EndpointIntent::DeviceUserCode,
                "https://auth.openai.com/api/accounts/deviceauth/usercode"
            ),
            url(
                EndpointIntent::DeviceToken,
                "https://auth.openai.com/api/accounts/deviceauth/token"
            ),
        ]
    );
    assert_eq!(
        adapter.supported_samplers(Protocol::ChatCompletions),
        [
            ("reasoning_effort", "reasoning.effort"),
            ("verbosity", "text.verbosity")
        ]
    );
    assert!(
        adapter
            .supported_samplers(Protocol::TextCompletions)
            .is_empty()
    );
    assert_eq!(provider.protocols(), [Protocol::ChatCompletions]);
}

#[test]
fn codex_sends_its_golden_body_and_its_login_in_the_headers() {
    let runtime = runtime("golden-codex-baseline");
    stage(&runtime, json!({}));
    stage_login(&runtime, CODEX_ACCOUNT, 3600);
    let id = codex_chat(&runtime, Some(SYSTEM_PROMPT), json!({}));
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(
        encode(&runtime, &id),
        golden("27_codex_responses_baseline_send")
    );
    let connection = codex_connection(&runtime, &id, closed_port(), closed_port());
    let headers = codex::KEY.adapter().headers(&connection).unwrap();
    let header = |name: &str, value: &str| (name.to_owned(), value.to_owned());
    assert_eq!(
        headers,
        [
            header("Authorization", "Bearer access-1"),
            header("chatgpt-account-id", CODEX_ACCOUNT_ID),
            header("originator", "ashyo"),
            header("x-client-version", env!("CARGO_PKG_VERSION")),
            header("session-id", &id),
        ]
    );
    let id = codex_chat(&runtime, None, json!({}));
    add_user_turn(&runtime, &id, "Hello there.");
    let body = decode(&encode(&runtime, &id));
    assert_eq!(
        body.get("instructions"),
        None,
        "no system message, no instructions"
    );
}

#[test]
fn codex_places_its_two_samplers_and_sends_no_other() {
    let runtime = runtime("codex-samplers");
    stage(&runtime, json!({}));
    let id = codex_chat(&runtime, Some("Be brief."), json!({}));
    add_user_turn(&runtime, &id, "Hello there.");
    let patch = settings_patch!(sampler_overrides: map(json!({
        "reasoning_effort": "high",
        "verbosity": "low",
        "temperature": 0.5,
        "max_tokens": 1,
    })));
    update(&runtime, &id, patch);
    let body = decode(&encode(&runtime, &id));
    assert_eq!(
        body["reasoning"],
        json!({"effort": "high", "summary": "auto"})
    );
    assert_eq!(body["text"], json!({"verbosity": "low"}));
    let keys: Vec<&str> = body
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "model",
            "instructions",
            "input",
            "stream",
            "store",
            "reasoning",
            "text"
        ]
    );
    let test = decode(&encode_connection_test(&runtime, &id));
    assert_eq!(test["input"][0]["content"][0]["text"], "Reply with OK.");
    assert_eq!(
        test.get("max_tokens"),
        None,
        "the one-token override falls away"
    );
}

#[test]
fn codex_decodes_its_stream_fixtures() {
    let decode = |event: Value| codex::decode_event(Some(&event.to_string())).unwrap();
    let delta = |event: Value| match decode(event) {
        Event::Delta(delta) => delta,
        other => panic!("not a delta: {other:?}"),
    };
    let last = |event: Value| match decode(event) {
        Event::Last(delta) => delta,
        other => panic!("not the last delta: {other:?}"),
    };
    let text = delta(json!({"type": "response.output_text.delta", "delta": "Hi"}));
    assert_eq!((text.content.as_str(), text.reasoning.as_str()), ("Hi", ""));
    let parts: Vec<String> = [
        json!({"type": "response.reasoning_summary_part.added", "summary_index": 0}),
        json!({"type": "response.reasoning_summary_text.delta", "delta": "First."}),
        json!({"type": "response.reasoning_summary_part.added", "summary_index": 1}),
        json!({"type": "response.reasoning_summary_text.delta", "delta": "Second."}),
        json!({"type": "response.reasoning_text.delta", "delta": " Raw."}),
    ]
    .into_iter()
    .map(|event| delta(event).reasoning)
    .collect();
    assert_eq!(parts.concat(), "First.\n\nSecond. Raw.");
    let completed = last(json!({
        "type": "response.completed",
        "response": {
            "model": "gpt-5.3-codex",
            "usage": {
                "input_tokens": 120,
                "output_tokens": 40,
                "output_tokens_details": {"reasoning_tokens": 25},
            },
        },
    }));
    assert_eq!(
        completed,
        Delta {
            finish_reason: Some("stop".to_owned()),
            prompt_tokens: 120,
            completion_tokens: 40,
            reasoning_tokens: 25,
            model: Some("gpt-5.3-codex".to_owned()),
            provider: Some("openai".to_owned()),
            ..Delta::default()
        }
    );
    let incomplete = last(json!({
        "type": "response.incomplete",
        "response": {"incomplete_details": {"reason": "max_output_tokens"}},
    }));
    assert_eq!(
        incomplete.finish_reason.as_deref(),
        Some("max_output_tokens")
    );
    let failed = json!({
        "type": "response.failed",
        "response": {"error": {"code": "server_error", "message": "The model failed."}},
    });
    assert_eq!(
        decode(failed),
        Event::Failed("The model failed. (server_error)".to_owned())
    );
    let error = json!({"type": "error", "code": "rate_limit_exceeded", "message": "Slow down."});
    assert_eq!(
        decode(error),
        Event::Failed("Slow down. (rate_limit_exceeded)".to_owned())
    );
    let other = delta(json!({"type": "response.output_item.added", "item": {}}));
    assert_eq!(other, Delta::default());
    assert_eq!(codex::decode_event(None).unwrap(), Event::Done);
}

#[test]
fn codex_reads_its_errors_and_replans_only_an_overflow() {
    let adapter = codex::KEY.adapter();
    let read = |body: Value| adapter.parse_error(&body);
    assert_eq!(
        read(json!({"error": {"message": "Bad model."}})),
        "Bad model."
    );
    assert_eq!(read(json!({"message": "Not found."})), "Not found.");
    assert_eq!(read(json!({"detail": "x"})), r#"{"detail":"x"}"#);
    let runtime = runtime("codex-overflow");
    stage(&runtime, json!({}));
    let id = codex_chat(&runtime, None, json!({}));
    add_user_turn(&runtime, &id, "Hello there.");
    let snapshot = freeze(&runtime, &id);
    let connection = codex_connection(&runtime, &id, closed_port(), closed_port());
    let refused = |status, body: &str| TransportError::RequestFailed {
        message: String::new(),
        status,
        body: body.to_owned(),
    };
    let recover = |error| adapter.recover(&connection, &error, &snapshot);
    for body in [
        r#"{"error":{"code":"context_length_exceeded","message":"Too long."}}"#,
        r#"{"error":{"message":"This model's maximum context length is 400000 tokens."}}"#,
        "Context length exceeded",
    ] {
        assert_eq!(recover(refused(400, body)), Recovery::Replan, "{body}");
    }
    assert_eq!(
        recover(refused(400, r#"{"error":{"message":"Bad."}}"#)),
        Recovery::No
    );
    assert_eq!(
        recover(refused(500, "context_length_exceeded")),
        Recovery::No
    );
    let resent = Snapshot {
        resent: true,
        ..snapshot.clone()
    };
    let unauthorized = refused(401, "");
    assert_eq!(
        adapter.recover(&connection, &unauthorized, &resent),
        Recovery::No
    );
}

const CODEX_MODELS: &str = r#"{"models":[
    {"slug":"gpt-5.3-codex","display_name":"GPT-5.3-Codex","context_window":272000,"visibility":"list"},
    {"id":"gpt-5.2","display_name":"GPT-5.2","max_context_window":400000},
    {"slug":"codex-internal","display_name":"Internal","context_window":1000,"visibility":"hide"},
    {"display_name":"No id"}
]}"#;

#[test]
fn codex_lists_its_models_but_the_hidden_and_reads_the_window() {
    let runtime = runtime("codex-models");
    stage_login(&runtime, CODEX_ACCOUNT, 3600);
    let (backend, requests) = serve_whole(|path, _| match path {
        "/backend-api/codex/models?client_version=99.0.0" => (200, CODEX_MODELS.to_owned()),
        _ => (404, String::new()),
    });
    let id = codex_chat(&runtime, None, json!({}));
    let connection = codex_connection(&runtime, &id, backend, closed_port());
    let models = connection.list_models().unwrap();
    let listed: Vec<(&str, &str, Option<i64>)> = (models.iter())
        .map(|model| (model.id.as_str(), model.name.as_str(), model.context_length))
        .collect();
    assert_eq!(
        listed,
        [
            ("gpt-5.3-codex", "GPT 5.3 Codex", Some(272_000)),
            ("gpt-5.2", "GPT 5.2", Some(400_000)),
        ]
    );
    assert_eq!(connection.max_context_size(), Some(272_000));
    let request = requests.recv().unwrap();
    assert_eq!(request.bearer().as_deref(), Some("access-1"));
    assert!(
        (request.head.to_lowercase()).contains(&format!("chatgpt-account-id: {CODEX_ACCOUNT_ID}"))
    );
}

#[test]
fn codex_refuses_a_connection_test_and_a_listing_without_a_login() {
    let runtime = runtime("codex-no-login");
    stage(&runtime, json!({}));
    runtime.add_account(codex::KEY, "Empty").unwrap();
    let (backend, requests) = serve(|_, _| (200, String::new()));
    let refusal = "OpenAI Codex is not logged in; log in from the connection settings' Login row.";
    for account in [Value::Null, json!("Empty")] {
        let id = codex_chat(&runtime, None, json!({"account": account}));
        let connection = codex_connection(&runtime, &id, backend, closed_port());
        let error = connection.test_connection().unwrap_err();
        assert!(matches!(error, RuntimeError::NotLoggedIn(key) if key == codex::KEY));
        assert_eq!(error.to_string(), refusal);
        assert_eq!(connection.list_models().unwrap_err().to_string(), refusal);
    }
    let id = codex_chat(&runtime, None, json!({"account": "Gone"}));
    let connection = codex_connection(&runtime, &id, backend, closed_port());
    assert_eq!(
        connection.test_connection().unwrap_err().to_string(),
        "OpenAI Codex has no account named \"Gone\"."
    );
    assert!(
        received(&requests).is_empty(),
        "the backend was asked nothing"
    );
}

#[test]
fn codex_counts_its_slugs_by_the_shared_fragments_vocabulary() {
    let runtime = runtime("codex-vocabulary");
    let adapter = codex::KEY.adapter();
    assert_eq!(
        adapter.canonicalize_model_name(&runtime, "gpt-5.3-codex"),
        Some("gpt-5")
    );
    assert_eq!(
        adapter.canonicalize_model_name(&runtime, "GPT-5.1-Codex-Max"),
        Some("gpt-5")
    );
    assert_eq!(
        adapter.canonicalize_model_name(&runtime, "codex-mini"),
        None
    );
    assert!(find_canonical_vocabulary("gpt-5").is_some());
    stage(&runtime, json!({}));
    let id = codex_chat(&runtime, Some("Be brief."), json!({}));
    add_user_turn(&runtime, &id, "Hello there.");
    let connection = runtime.connection(&id).unwrap();
    let snapshot = freeze(&runtime, &id);
    let (count, method) = connection.count_prompt(&snapshot).unwrap();
    assert_eq!(method, Method::Tokenizer);
    assert_eq!(
        connection
            .adapter()
            .provider_model(&connection)
            .unwrap()
            .as_deref(),
        Some("gpt-5.3-codex")
    );
    let vocabulary = runtime.vocabulary("gpt-oss").unwrap();
    let proxy = vocabulary.count(&render_proxy_prompt(&snapshot)).unwrap();
    assert_eq!(count, i64::try_from(proxy).unwrap());
}

#[test]
fn codex_usage_calibrates_the_envelope_served_by_openai_and_drops_reasoning() {
    let runtime = runtime("codex-calibration");
    stage(&runtime, json!({}));
    let id = codex_chat(&runtime, Some("Be brief."), json!({"context_size": 8192}));
    add_user_turn(&runtime, &id, "Hello there.");
    assert_eq!(freeze(&runtime, &id).budget.unwrap().margin, 500);
    let adapter = runtime.connection(&id).unwrap();
    let chat = runtime.open_chat(&id).unwrap();
    let mut message = ModelMessage::new(&chat);
    let mut sample = |snapshot: &mut Snapshot, overhead: i64| {
        let items = estimated_candidates(snapshot);
        snapshot.backend_count = Some(items + overhead);
        snapshot.served_provider = Some(codex::SERVED_PROVIDER.to_owned());
        snapshot.served_model = Some("gpt-5.3-codex".to_owned());
        message.completion_tokens = 40;
        message.reasoning_tokens = 25;
        finalize(&adapter, &mut message, 0, snapshot);
        assert_eq!(message.completion_tokens, 15, "reasoning dropped");
    };
    let mut two = freeze(&runtime, &id);
    sample(&mut two, 20);
    assert_ne!(
        freeze(&runtime, &id).budget.unwrap().margin,
        500,
        "parity learned"
    );
    add_model_turn(&runtime, &id, "Hi.");
    add_user_turn(&runtime, &id, "How are you?");
    let mut four = freeze(&runtime, &id);
    sample(&mut four, 30);
    let adapter = runtime.connection(&id).unwrap();
    let snapshot = freeze(&runtime, &id);
    let overhead = adapter.estimate_overhead(&snapshot).unwrap();
    let values: Vec<(Option<i64>, Method)> = (overhead.iter())
        .map(|(_, estimate)| (estimate.value, estimate.method))
        .collect();
    assert_eq!(
        values,
        [
            (Some(20), Method::Calibrated),
            (Some(10), Method::Calibrated)
        ]
    );
}
