use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;

use ashyo::chat::{self, Chat, Message, ModelMessage, SettingsPatch, Store, state_to_string};
use ashyo::config::{Config, ConnectionPreset, ContextSection, EndpointIntent, Kind, Protocol, ProviderCategory};
use ashyo::context::{
    Estimate, ItemizationStatus, ItemizedPrompt, Method, Overhead, ProviderCounts, RequestType, Snapshot,
};
use ashyo::provider::openrouter::{self, ModelSlugs, canonicalize_model_name, decode_model_list};
use ashyo::provider::{
    ADAPTERS, CredentialState, ProviderKey, Recovery, codex, koboldcpp, llamacpp, openai_compatible,
    render_proxy_prompt,
};
use ashyo::runtime::{Connection, Error as RuntimeError, Runtime};
use ashyo::settings_patch;
use ashyo::tokenizer::find_canonical_vocabulary;
use ashyo::transport::{Delta, Error as TransportError, Event};
use serde_json::{Map, Value, json};

use crate::codex_support;
use crate::estimate;
use crate::http;
use crate::json;
use crate::port;
use crate::scratch;
use crate::staging;
use crate::transcript;

use codex_support::{ACCOUNT as CODEX_ACCOUNT, ACCOUNT_ID as CODEX_ACCOUNT_ID, loopback_codex_config, stage_login};
use estimate::estimator;
use http::{received, serve, serve_whole};
use json::map;
use port::closed_port;
use scratch::{files, runtime};
use staging::{
    KOBOLDCPP_ERROR_BODY, LLAMA, STUB_ACCOUNT, add_model_turn, add_user_turn, codex_chat, compatible_chat, fixture,
    golden, koboldcpp_chat, live_chat, llamacpp_chat, loopback_openrouter_config, openrouter_chat, populate,
    rain_trigger, roll_rain, set_connection, stage, stage_account, stage_instruct, stage_rain_book, stage_rows,
    stage_stub_account, stub_openrouter_chat, test_model_chat,
};
use transcript::{
    SYSTEM_PROMPT, populate_greeting_first_transcript, populate_long_transcript, populate_past_participant_transcript,
    populate_standard_transcript,
};
use uuid::Uuid;

fn static_fixture(name: &str) -> &'static str {
    Box::leak(fixture(name).into_boxed_str())
}

fn counted_prompt(body: &str) -> String {
    let body: Value = serde_json::from_str(body).unwrap();
    body["prompt"].as_str().unwrap().to_owned()
}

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

fn character_counter(path: &str, body: &str) -> (u16, String) {
    if !path.ends_with("tokencount") {
        return (404, String::new());
    }
    let count = counted_prompt(body).chars().count() + 1;
    (200, json!({"value": count}).to_string())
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

fn update(runtime: &Runtime, id: &str, patch: SettingsPatch) {
    runtime.update_chat_settings(id, &patch).unwrap();
}

fn estimated_candidates(snapshot: &Snapshot) -> i64 {
    snapshot.plan.candidates.iter().map(|item| item.estimate.value.unwrap()).sum()
}

fn freeze(runtime: &Runtime, id: &str) -> Snapshot {
    let adapter = runtime.connection(id).unwrap();
    let snapshot =
        adapter.freeze_prompt_snapshot(&live_chat(runtime, id), RequestType::Completion, None, None, None).unwrap();
    adapter.stamp_counted();
    snapshot
}

fn encode(runtime: &Runtime, id: &str) -> String {
    encode_request(&freeze(runtime, id))
}

fn tail_turn_id(runtime: &Runtime, id: &str) -> Uuid {
    let chat = runtime.open_chat(id).unwrap();
    chat.turns.last().unwrap().id
}

fn encode_swipe(runtime: &Runtime, id: &str) -> String {
    let tail = tail_turn_id(runtime, id);
    let adapter = runtime.connection(id).unwrap();
    let snapshot = adapter
        .freeze_prompt_snapshot(&live_chat(runtime, id), RequestType::CompletionSwipe, Some(tail), None, None)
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

fn assert_inspection(inspection: &ItemizedPrompt, name: &str) {
    let golden = decode(&golden(name));
    let snapshot = &inspection.snapshot;
    assert_eq!(json!(snapshot.inputs.provider.name()), golden["provider"], "{name}");
    assert_eq!(json!(snapshot.inputs.protocol), golden["protocol"], "{name}");
    assert_eq!(json!(snapshot.inputs.model), golden["model"], "{name}");
    assert_eq!(json!(inspection.artifact), golden["artifact"], "{name}");
    let count =
        snapshot.measured_count.map(|count| json!({"unit": count.unit, "value": count.value, "method": count.method}));
    assert_eq!(json!(count), golden["count"], "{name}");
    let overview = &inspection.overview;
    assert_eq!(json!(overview.total), golden["total"], "{name}");
    assert_eq!(overview.categories.iter().map(|category| category.total).sum::<i64>(), overview.total, "{name}");
    let budget = inspection.budget.map(|budget| {
        let values: Vec<i64> = budget.rows().iter().map(|row| row.value).collect();
        json!({"over": budget.over, "used": budget.used, "rows": values})
    });
    let golden_budget = golden["budget"].as_object().map(|budget| {
        let values: Vec<&Value> = budget["rows"].as_array().unwrap().iter().map(|row| &row["value"]).collect();
        json!({"over": budget["over"], "used": budget["used"], "rows": values})
    });
    assert_eq!(json!(budget), json!(golden_budget), "{name}");
    assert_eq!(json!(snapshot.preflight_passes), golden["preflight_passes"], "{name}");
    assert_eq!(snapshot.plan.rejected.len(), golden["rejected"].as_array().unwrap().len(), "{name}");
}

fn encode_request(snapshot: &Snapshot) -> String {
    snapshot.inputs.provider.adapter().encode_request(snapshot)
}

fn recoverable_overflow(runtime: &Runtime, id: &str, error: &TransportError, snapshot: &Snapshot) -> bool {
    let connection = runtime.connection(id).unwrap();
    let adapter = snapshot.inputs.provider.adapter();
    adapter.recover(&connection, error, snapshot) == Recovery::Replan
}

fn finalize(connection: &Connection, message: &mut ModelMessage, base: u32, snapshot: &Snapshot) {
    let adapter = connection.adapter();
    adapter.finalize(connection, message, base, snapshot).unwrap();
}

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

#[test]
fn koboldcpp_baseline_sends_and_swipes_as_its_goldens() {
    let runtime = runtime("golden-baseline");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(encode(&runtime, &id), golden("01_kobold_text_baseline_send"));
    assert_eq!(encode_swipe(&runtime, &id), golden("02_kobold_text_baseline_swipe"));
    assert_inspection(&runtime.inspect_chat_send(&id, "").unwrap().prompt, "03_kobold_text_inspect_send");
    let swipe = runtime.inspect_chat_swipe(&id, tail_turn_id(&runtime, &id)).unwrap().prompt;
    assert_inspection(&swipe, "04_kobold_text_inspect_swipe");
}

#[test]
fn koboldcpp_sends_each_staged_template_as_its_golden() {
    let chatml_wrap = json!({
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
    });
    let turn_end_names_always = json!({
        "include_names": "always",
        "user_prefix": "[INST] ",
        "user_suffix": "",
        "assistant_prefix": "[/INST] ",
        "assistant_suffix": "</s>",
        "turn_end_assistant_prefix": "[/INST]",
    });
    type Case<'a> = (Value, Option<&'a str>, fn(&mut Chat), &'a str);
    let cases: [Case; 5] = [
        (
            json!({"include_names": "always"}),
            Some(SYSTEM_PROMPT),
            populate_standard_transcript,
            "05_kobold_text_names_always",
        ),
        (
            json!({"include_names": "past_participants"}),
            Some(SYSTEM_PROMPT),
            populate_past_participant_transcript,
            "06_kobold_text_past_participants",
        ),
        (chatml_wrap, Some(SYSTEM_PROMPT), populate_standard_transcript, "07_kobold_text_chatml_wrap"),
        (
            turn_end_names_always,
            Some(SYSTEM_PROMPT),
            populate_standard_transcript,
            "11_kobold_text_turn_end_names_always",
        ),
        (json!({}), None, populate_standard_transcript, "13_kobold_text_empty_system"),
    ];
    for (instruct, system_prompt, transcript, name) in cases {
        let runtime = runtime(&format!("golden-{name}"));
        stage(&runtime, instruct);
        let id = koboldcpp_chat(&runtime, closed_port(), system_prompt);
        populate(&runtime, &id, transcript);
        assert_eq!(encode(&runtime, &id), golden(name), "{name}");
    }
}

#[test]
fn koboldcpp_mistral_filler_sends_as_its_goldens() {
    let runtime = runtime("golden-mistral");
    stage_mistral(&runtime);
    let port = closed_port();
    let empty = koboldcpp_chat(&runtime, port, Some(SYSTEM_PROMPT));
    assert_eq!(encode(&runtime, &empty), golden("10_kobold_text_filler_empty_chat"));
    let greeting = koboldcpp_chat(&runtime, port, Some(SYSTEM_PROMPT));
    populate(&runtime, &greeting, populate_greeting_first_transcript);
    assert_eq!(encode(&runtime, &greeting), golden("08_kobold_text_mistral_filler_triggered"));
    let standard = koboldcpp_chat(&runtime, port, Some(SYSTEM_PROMPT));
    populate(&runtime, &standard, populate_standard_transcript);
    assert_eq!(encode(&runtime, &standard), golden("09_kobold_text_mistral_filler_untriggered"));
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
    assert_eq!(encode(&runtime, &id), golden("12_kobold_text_injection_rows"));
}

#[test]
fn a_saved_context_template_applies_its_rows_as_its_golden() {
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
        .save_library_object(Kind::ContextTemplate, Some("Default"), "Default", &map(json!({"rows": rows})))
        .unwrap();
    add_user_turn(&runtime, &id, "Hello.");
    let config = runtime.config();
    let template = config.context_templates.iter().find(|template| template.name == "Default").unwrap();
    let saved: Vec<(ContextSection, bool)> = template.rows.iter().map(|row| (row.section, row.enabled)).collect();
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
    assert_eq!(body["prompt"].as_str().unwrap(), golden("context-template/save.reorders-and-enables-rows"));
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
    assert_eq!(encode(&runtime, &id), golden("14_kobold_text_banned_and_stop"));
}

#[test]
fn koboldcpp_connection_test_sends_as_its_golden() {
    let runtime = runtime("golden-connection-test");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    let patch = settings_patch!(sampler_overrides: map(json!({"temperature": 0.5})));
    update(&runtime, &id, patch);
    assert_eq!(encode_connection_test(&runtime, &id), golden("15_kobold_text_connection_test"));
}

#[test]
fn koboldcpp_budgeted_send_is_its_golden() {
    let runtime = runtime("golden-budget");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    set_connection(&runtime, &id, json!({"context_size": 4096}));
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(encode(&runtime, &id), golden("21_kobold_text_budget_send"));
    assert_inspection(&runtime.inspect_chat_send(&id, "").unwrap().prompt, "22_kobold_text_inspect_budget");
}

#[test]
fn koboldcpp_eviction_counted_by_the_backend_sends_as_its_golden() {
    let runtime = runtime("golden-eviction");
    stage(&runtime, json!({}));
    let (port, _requests) = serve(prompt_counter(3));
    let id = koboldcpp_chat(&runtime, port, Some(SYSTEM_PROMPT));
    set_connection(&runtime, &id, json!({"context_size": 1200}));
    populate(&runtime, &id, |chat| populate_long_transcript(chat, 6));
    assert_eq!(encode(&runtime, &id), golden("26_kobold_text_eviction_send"));
}

#[test]
fn openrouter_baseline_sends_and_swipes_as_its_goldens() {
    let runtime = runtime("golden-openrouter-baseline");
    stage(&runtime, json!({}));
    let id = test_model_chat(&runtime, Some(SYSTEM_PROMPT), json!({}));
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(encode(&runtime, &id), golden("16_openrouter_chat_baseline_send"));
    assert_eq!(encode_swipe(&runtime, &id), golden("17_openrouter_chat_baseline_swipe"));
    assert_inspection(&runtime.inspect_chat_send(&id, "").unwrap().prompt, "18_openrouter_chat_inspect_send");
}

#[test]
fn openrouter_empty_system_prompt_sends_as_its_golden() {
    let runtime = runtime("golden-openrouter-empty-system");
    stage(&runtime, json!({}));
    let id = test_model_chat(&runtime, None, json!({}));
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(encode(&runtime, &id), golden("19_openrouter_chat_empty_system"));
}

#[test]
fn openrouter_connection_test_sends_as_its_golden() {
    let runtime = runtime("golden-openrouter-connection-test");
    stage(&runtime, json!({}));
    let id = test_model_chat(&runtime, Some(SYSTEM_PROMPT), json!({}));
    assert_eq!(encode_connection_test(&runtime, &id), golden("20_openrouter_chat_connection_test"));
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
    let id = test_model_chat(&runtime, Some(SYSTEM_PROMPT), routing);
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(encode(&runtime, &id), golden("23_openrouter_chat_routing_full"));
    assert_eq!(encode_connection_test(&runtime, &id), golden("24_openrouter_chat_routing_connection_test"));
    let routing = json!({"allow_fallback_providers": false});
    let id = test_model_chat(&runtime, Some(SYSTEM_PROMPT), routing);
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(encode(&runtime, &id), golden("25_openrouter_chat_routing_no_fallbacks"));
}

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
fn routing_follows_the_api_shape() {
    let runtime = runtime("routing-shape");
    stage(&runtime, json!({}));
    let id = test_model_chat(&runtime, None, json!({}));
    add_user_turn(&runtime, &id, "What is the tallest mountain?");
    set_connection(&runtime, &id, json!({"model_providers": ["chutes", "atlas-cloud"]}));
    assert_eq!(routing_pairs(&encode(&runtime, &id)), [pair("only", json!(["chutes", "atlas-cloud"]))]);
    set_connection(&runtime, &id, json!({"model_quantizations": ["fp8"], "allow_fallback_providers": false}));
    assert_eq!(
        routing_pairs(&encode(&runtime, &id)),
        [
            pair("allow_fallbacks", json!(false)),
            pair("only", json!(["chutes", "atlas-cloud"])),
            pair("quantizations", json!(["fp8"])),
        ]
    );
    set_connection(&runtime, &id, json!({"model_providers": [], "model_quantizations": []}));
    assert_eq!(routing_pairs(&encode(&runtime, &id)), [pair("allow_fallbacks", json!(false))]);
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
    let id = test_model_chat(&runtime, None, routing);
    add_user_turn(&runtime, &id, "What is the tallest mountain?");
    let snapshot = freeze(&runtime, &id);
    let message = add_model_turn(&runtime, &id, "Mount Everest.");
    runtime.with_chat(&id, |chat| chat.keep_snapshot(message, snapshot)).unwrap();
    let records = Store::new(scratch::saved(&runtime, &id)).records().unwrap().unwrap();
    set_connection(
        &runtime,
        &id,
        json!({"model_providers": ["novita", "deepinfra"], "allow_fallback_providers": true}),
    );
    let record = records.record(message).unwrap().unwrap();
    let hash = record["inputs_hash"].as_str().unwrap();
    let inputs = decode(&records.text(hash).unwrap().unwrap());
    assert_eq!(inputs["routing"], json!({"only": ["chutes"], "allow_fallbacks": false, "quantizations": ["fp8"]}));
    let itemization = runtime.read_message_itemization(&id, message).unwrap();
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let routing: Map<String, Value> = itemization.prompt.unwrap().snapshot.inputs.routing.into_iter().collect();
    assert_eq!(Value::Object(routing), inputs["routing"]);
    assert_eq!(
        routing_pairs(&encode(&runtime, &id)),
        [pair("only", json!(["novita", "deepinfra"])), pair("quantizations", json!(["fp8"])),]
    );
}

#[test]
fn the_context_size_never_reaches_the_openrouter_request() {
    let runtime = runtime("budget-request");
    stage(&runtime, json!({}));
    let id = test_model_chat(&runtime, Some("Answer in one sentence."), json!({}));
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
fn openrouter_sends_a_set_reasoning_effort_and_none_turns_reasoning_off() {
    let runtime = runtime("openrouter-reasoning");
    stage(&runtime, json!({}));
    let id = test_model_chat(&runtime, None, json!({}));
    add_user_turn(&runtime, &id, "Hello there.");
    let reasoning = |effort: Value| {
        set_samplers(&runtime, &id, json!({"reasoning_effort": effort}));
        decode(&encode(&runtime, &id)).get("reasoning").cloned()
    };
    assert_eq!(reasoning(json!("high")), Some(json!({"effort": "high"})));
    assert_eq!(reasoning(json!("none")), Some(json!({"enabled": false})));
    assert_eq!(reasoning(Value::Null), None, "an unset effort leaves reasoning to the model");
}

#[test]
fn each_provider_reads_its_error_message() {
    let openrouter = |json: &Value| openrouter::KEY.adapter().parse_error(json);
    let koboldcpp = |json: &Value| koboldcpp::KEY.adapter().parse_error(json);
    assert_eq!(openrouter(&decode(&fixture("openrouter/error.json"))), "No endpoints found matching your data policy.");
    assert_eq!(koboldcpp(&decode(KOBOLDCPP_ERROR_BODY)), "Model failed to load.");
    assert_eq!(openrouter(&json!({})), "");
    assert_eq!(koboldcpp(&json!({})), "KoboldCPP returned an error.");
    assert_eq!(koboldcpp(&json!({"detail": "Not found."})), "Not found.");
    assert_eq!(koboldcpp(&json!({"error": "Busy."})), "Busy.");
    assert_eq!(openrouter(&json!({"error": "Denied."})), "Denied.");
    let raw = |message: Value, raw: &str| openrouter(&json!({"error": {"message": message, "metadata": {"raw": raw}}}));
    assert_eq!(
        raw(json!("Provider returned error"), r#"{"error":"Context too long."}"#),
        "Provider returned error\nContext too long."
    );
    assert_eq!(
        raw(json!("Provider returned error"), "upstream exploded"),
        "Provider returned error\nupstream exploded"
    );
    assert_eq!(raw(Value::Null, r#"{"error":"Inner."}"#), r#"{"error":"Inner."}"#);
    let compatible = |json: Value| openai_compatible::KEY.adapter().parse_error(&json);
    assert_eq!(compatible(json!({"error": {"message": "Invalid model.", "code": 404}})), "Invalid model.");
    assert_eq!(compatible(json!({"error": "Model not loaded."})), "Model not loaded.");
    assert_eq!(compatible(json!({"object": "error", "message": "Too many tokens."})), "Too many tokens.");
    assert_eq!(compatible(json!({"detail": "Not Found"})), "Not Found");
    assert_eq!(compatible(json!({"oops": 1})), r#"{"oops":1}"#);
}

fn rejecting(status: u16, body: &'static str) -> impl Fn(&str, &str) -> (u16, String) + Send + Sync {
    move |_, _| (status, body.to_owned())
}

#[test]
fn the_connection_test_reports_its_refusals_and_the_providers_errors() {
    let runtime = runtime("connection-test-refusals");
    stage(&runtime, json!({}));
    let id = runtime.create_chat(None);
    assert_eq!(runtime.test_chat_connection(&id).unwrap_err().to_string(), "Choose a connection provider first.");
    let id = test_model_chat(&runtime, None, json!({}));
    assert_eq!(runtime.test_chat_connection(&id).unwrap_err().to_string(), "API key is required.");
    let (port, _requests) = serve(rejecting(404, static_fixture("openrouter/error.json")));
    let config = loopback_openrouter_config(&runtime, port);
    stage_stub_account(&runtime);
    let chat = loopback_openrouter_chat(&config, json!({"model": "test/model-1", "account": STUB_ACCOUNT}));
    let adapter = Connection::new(&runtime, &chat, &config).unwrap();
    assert_eq!(adapter.test_connection().unwrap_err().to_string(), "No endpoints found matching your data policy.");
    let (port, _requests) = serve(rejecting(503, KOBOLDCPP_ERROR_BODY));
    let id = koboldcpp_chat(&runtime, port, Some("Be brief."));
    assert_eq!(runtime.test_chat_connection(&id).unwrap_err().to_string(), "Model failed to load.");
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
    let paths: Vec<String> = received(&requests).into_iter().map(|(path, _)| path).collect();
    assert_eq!(paths, ["/api/extra/generate/stream", "/api/extra/true_max_context_length"]);
    let chat = runtime.open_chat(&id).unwrap();
    let config = runtime.config();
    let size = chat.setting(&config, Kind::Connection, "context_size").unwrap();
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
    let planned = adapter.freeze_prompt_snapshot(&live_chat(&runtime, &id), RequestType::Completion, None, None, None);
    assert!(planned.is_err());
    let snapshot = adapter.connection_test_snapshot().unwrap();
    assert_eq!(snapshot.budget, None);
    assert!(!encode_request(&snapshot).is_empty());
}

fn rejection(status: u16) -> TransportError {
    TransportError::RequestFailed {
        message: "Maximum context length exceeded.".to_owned(),
        status,
        body: r#"{"error":{"message":"Maximum context length exceeded."}}"#.to_owned(),
    }
}

#[test]
fn only_a_routed_openrouter_400_is_a_recoverable_overflow() {
    let runtime = runtime("overflow-recognition");
    stage(&runtime, json!({}));
    let id = test_model_chat(&runtime, None, json!({}));
    add_user_turn(&runtime, &id, "Hello there.");
    let snapshot = freeze(&runtime, &id);
    let recovers =
        |id: &str, error: &TransportError, snapshot: &Snapshot| recoverable_overflow(&runtime, id, error, snapshot);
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
fn a_recoverable_overflow_plans_again_within_one_margin_less_keeping_its_lore_rolls() {
    let runtime = runtime("overflow-recovery");
    stage(&runtime, json!({}));
    stage_rain_book(&runtime);
    let id = stub_openrouter_chat(&runtime, "test/model-1");
    add_user_turn(&runtime, &id, "Hello there.");
    let adapter = runtime.connection(&id).unwrap();
    let chat = live_chat(&runtime, &id);
    let (_, mut snapshot) = adapter.build_provider_request(&chat, RequestType::Completion, None, None, None).unwrap();
    assert_eq!(snapshot.overflow_retry, None);
    roll_rain(&mut snapshot, 7);
    let recovered = adapter.recover(&chat, &rejection(400), &snapshot, (None, None)).unwrap();
    let (_, retry) = recovered.unwrap();
    assert_eq!(retry.overflow_retry.as_deref(), Some("Maximum context length exceeded."));
    assert_eq!(retry.request_type, RequestType::Completion);
    assert_ne!(retry.id, snapshot.id);
    assert_eq!(rain_trigger(&retry), "Constant, rolled 7 of 30%", "the refused prompt's roll");
    let refused = adapter.recover(&chat, &rejection(503), &snapshot, (None, None)).unwrap();
    assert!(refused.is_none());
}

#[test]
fn openrouter_reasoning_is_not_counted_twice() {
    let runtime = runtime("usage-reasoning");
    stage(&runtime, json!({}));
    let id = test_model_chat(&runtime, Some("Be brief."), json!({}));
    add_user_turn(&runtime, &id, "Hello there.");
    let snapshot = freeze(&runtime, &id);
    let chat = runtime.open_chat(&id).unwrap();
    let mut message = ModelMessage::new(&chat, &Config::default());
    message.content = Arc::new("OK.".into());
    message.completion_tokens = 142;
    message.reasoning_tokens = 30;
    let adapter = runtime.connection(&id).unwrap();
    finalize(&adapter, &mut message, 0, &snapshot);
    assert_eq!((message.completion_tokens, message.reasoning_tokens), (112, 30));
    message.completion_tokens = 142;
    finalize(&adapter, &mut message, 30, &snapshot);
    assert_eq!(message.completion_tokens, 142);
}

#[test]
fn openrouter_usage_teaches_the_prompt_shapes_margin() {
    let runtime = runtime("usage-parity");
    stage(&runtime, json!({}));
    let id = test_model_chat(&runtime, Some("Be brief."), json!({"context_size": 8192}));
    add_user_turn(&runtime, &id, "Hello there.");
    let adapter = runtime.connection(&id).unwrap();
    let mut snapshot = freeze(&runtime, &id);
    assert_eq!(snapshot.budget.unwrap().margin, 500);
    snapshot.measured_count = Some(Estimate::measured(100, Method::Tokenizer));
    snapshot.backend_count = Some(112);
    let chat = runtime.open_chat(&id).unwrap();
    let mut message = ModelMessage::new(&chat, &Config::default());
    finalize(&adapter, &mut message, 0, &snapshot);
    assert_eq!(freeze(&runtime, &id).budget.unwrap().margin, 12);
}

#[test]
fn openrouter_usage_calibrates_the_envelope() {
    let runtime = runtime("usage-calibration");
    stage(&runtime, json!({}));
    let id = openrouter_chat(&runtime, LLAMA, Some("Be brief."), json!({}));
    add_user_turn(&runtime, &id, "Hello there.");
    let adapter = runtime.connection(&id).unwrap();
    let chat = runtime.open_chat(&id).unwrap();
    let mut message = ModelMessage::new(&chat, &Config::default());
    let mut sample = |snapshot: &mut Snapshot, overhead: i64| {
        let items = estimated_candidates(snapshot);
        snapshot.backend_count = Some(items + overhead);
        snapshot.served_provider = Some("DeepInfra".into());
        finalize(&adapter, &mut message, 0, snapshot);
    };
    let mut two = freeze(&runtime, &id);
    assert!(two.plan.candidates.iter().all(|item| item.estimate.method == Method::Tokenizer));
    sample(&mut two, 20);
    add_model_turn(&runtime, &id, "Hi.");
    add_user_turn(&runtime, &id, "How are you?");
    let mut four = freeze(&runtime, &id);
    sample(&mut four, 30);
    let adapter = runtime.connection(&id).unwrap();
    let snapshot = freeze(&runtime, &id);
    let overhead = adapter.estimate_overhead(&snapshot).unwrap();
    let values: Vec<(Option<i64>, Method)> =
        overhead.iter().map(|(_, estimate)| (estimate.value, estimate.method)).collect();
    assert_eq!(values, [(Some(20), Method::Calibrated), (Some(10), Method::Calibrated)]);
    let items = estimated_candidates(&snapshot);
    assert_eq!(snapshot.measured_count, Some(Estimate::measured(items + 30, Method::Tokenizer)));
}

fn sample_alpha_envelope(runtime: &Runtime) {
    let id = openrouter_chat(runtime, LLAMA, Some("Be brief."), json!({}));
    add_user_turn(runtime, &id, "Hello there.");
    let chat = runtime.open_chat(&id).unwrap();
    let mut message = ModelMessage::new(&chat, &Config::default());
    let sample = |message: &mut ModelMessage, overhead: i64| {
        let mut snapshot = freeze(runtime, &id);
        let items = estimated_candidates(&snapshot);
        snapshot.backend_count = Some(items + overhead);
        snapshot.served_provider = Some("Alpha".into());
        let adapter = runtime.connection(&id).unwrap();
        finalize(&adapter, message, 0, &snapshot);
    };
    sample(&mut message, 20);
    add_model_turn(runtime, &id, "Hi.");
    add_user_turn(runtime, &id, "How are you?");
    sample(&mut message, 30);
}

fn pinned_alpha_chat(runtime: &Runtime) -> String {
    let connection = json!({"account": STUB_ACCOUNT, "context_size": 8192, "model_providers": ["alpha"]});
    stage_stub_account(runtime);
    let id = openrouter_chat(runtime, LLAMA, Some(SYSTEM_PROMPT), connection);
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
fn a_pinned_slug_selects_the_fit_of_its_learned_name() {
    let runtime = runtime("calibration-pinned-slug");
    stage(&runtime, json!({}));
    let providers = r#"{"data":[{"slug":"alpha","name":"Alpha"}]}"#;
    let (port, _requests) = serve(move |_, _| (200, providers.to_owned()));
    let config = loopback_openrouter_config(&runtime, port);
    runtime.list_model_providers(config.provider(openrouter::KEY)).unwrap();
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
fn a_pinned_slug_with_no_learned_name_prices_fixed_overhead() {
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
    let mut message = ModelMessage::new(&chat, &Config::default());
    message.content = Arc::new("Hi.".into());
    message.reasoning = Arc::new("Greet.".into());
    let connection = runtime.connection(&id).unwrap();
    finalize(&connection, &mut message, 0, &snapshot);
    assert_eq!((message.completion_tokens, message.reasoning_tokens), (4, 7));
}

#[test]
fn stopping_koboldcpp_signals_its_abort_endpoint() {
    let runtime = runtime("abort");
    let (port, requests) = serve(|_, _| (200, r#"{"success":true}"#.to_owned()));
    let id = koboldcpp_chat(&runtime, port, None);
    let connection = runtime.connection(&id).unwrap();
    koboldcpp::KEY.adapter().abort_generation(&connection);
    assert_eq!(received(&requests), [("/api/extra/abort".to_owned(), "{}".to_owned())]);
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
    let model = koboldcpp::KEY.adapter().provider_model(&connection).unwrap();
    assert_eq!(model.as_deref(), Some("stub-model"));
    let id = test_model_chat(&runtime, None, json!({}));
    let connection = runtime.connection(&id).unwrap();
    let model = openrouter::KEY.adapter().provider_model(&connection).unwrap();
    assert_eq!(model.as_deref(), Some("test/model-1"));
}

fn max_context(body: &'static str) -> (u16, Receiver<(String, String)>) {
    serve(move |_, _| (200, body.to_owned()))
}

#[test]
fn koboldcpp_reads_the_launched_window() {
    let runtime = runtime("retrieval-koboldcpp");
    let (port, _requests) = max_context(r#"{"value":13312}"#);
    let id = koboldcpp_chat(&runtime, port, None);
    assert_eq!(runtime.connection(&id).unwrap().max_context_size(), Some(13312));
}

fn context_lengths(body: &str) -> Vec<Option<i64>> {
    decode_model_list(body, &mut ModelSlugs::default()).into_iter().map(|model| model.context_length).collect()
}

#[test]
fn openrouter_prefers_the_top_providers_window() {
    assert_eq!(context_lengths(&fixture("openrouter/models.json")), [Some(262144), Some(2000000), Some(8192)]);
}

#[test]
fn openrouter_reads_the_selected_models_window() {
    let runtime = runtime("retrieval-openrouter");
    let models = static_fixture("openrouter/models.json");
    let (port, requests) = serve(move |_, _| (200, models.to_owned()));
    let config = loopback_openrouter_config(&runtime, port);
    stage_stub_account(&runtime);
    let size = |connection: Value| {
        let mut connection = map(connection);
        connection.insert("account".to_owned(), json!(STUB_ACCOUNT));
        let chat = loopback_openrouter_chat(&config, Value::Object(connection));
        Connection::new(&runtime, &chat, &config).unwrap().max_context_size()
    };
    assert_eq!(size(json!({"model": "test/model-1"})), Some(262144));
    assert_eq!(size(json!({"model": "openrouter/auto"})), Some(2000000));
    assert_eq!(size(json!({"model": "test/absent"})), None);
    assert_eq!(size(json!({})), None);
    let paths: Vec<String> = received(&requests).into_iter().map(|(path, _)| path).collect();
    assert_eq!(paths, ["/api/v1/models"; 3]);
}

#[test]
fn koboldcpp_counts_each_item_and_stamps_the_messages() {
    let runtime = runtime("counts-koboldcpp");
    stage(&runtime, json!({}));
    let (port, requests) = serve(character_counter);
    let id = koboldcpp_chat(&runtime, port, Some("Be brief."));
    let message = add_user_turn(&runtime, &id, "Hello there.");
    let snapshot = freeze(&runtime, &id);
    let estimates: Vec<(Option<i64>, Method)> =
        snapshot.plan.candidates.iter().map(|item| (item.estimate.value, item.estimate.method)).collect();
    let system = "Be brief.".chars().count() as i64;
    let user = "User:\nHello there.\n\n".chars().count() as i64;
    assert_eq!(estimates, [(Some(system), Method::TokenCount), (Some(user), Method::TokenCount)]);
    let prompt = "Be brief.\n\nUser:\nHello there.\n\nAssistant:\n";
    let measured = prompt.chars().count() as i64 + 1;
    assert_eq!(snapshot.measured_count, Some(Estimate::measured(measured, Method::TokenCount)));
    let chat = runtime.open_chat(&id).unwrap();
    let stamped = chat.find_message(message).unwrap();
    assert_eq!(stamped.content_tokens().0, Some(12));
    let counted: Vec<String> = received(&requests).into_iter().map(|(_, body)| counted_prompt(&body)).collect();
    freeze(&runtime, &id);
    let recounted: Vec<String> = received(&requests).into_iter().map(|(_, body)| counted_prompt(&body)).collect();
    assert!(counted.contains(&"Hello there.".to_owned()));
    assert_eq!(recounted, [prompt]);
}

#[test]
fn koboldcpp_items_fall_back_to_estimates_without_a_backend() {
    let runtime = runtime("counts-koboldcpp-unreachable");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some("Be brief."));
    add_user_turn(&runtime, &id, "Hello there.");
    let snapshot = freeze(&runtime, &id);
    assert!(snapshot.plan.candidates.iter().all(|item| item.estimate.method == Method::ByteClasses));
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
            let turn = Arc::make_mut(&mut Arc::make_mut(&mut chat.turns)[1]);
            let Message::Model(message) = &mut turn.alternates[0] else {
                unreachable!("the second turn is the model's");
            };
            message.content_tokens = Some(7);
            message.content_hash = Some(chat::hash("An old reply."));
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
    assert_eq!(turns, [count("User:\nHello.\n\n"), count("Assistant:\nA reply.\n\n")]);
    let chat = runtime.open_chat(&id).unwrap();
    let stamp = |message_id: Uuid| {
        let (tokens, hash) = chat.find_message(message_id).unwrap().content_tokens();
        (tokens, hash)
    };
    assert_eq!(stamp(user), (Some(6), Some(chat::hash("Hello."))));
    assert_eq!(stamp(model), (Some(8), Some(chat::hash("A reply."))));
    let counted: Vec<String> = received(&requests).into_iter().map(|(_, body)| counted_prompt(&body)).collect();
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
fn koboldcpp_content_counts_subtract_the_empty_text_count() {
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
    let count = |text| koboldcpp::KEY.adapter().count_content_tokens(&connection, text);
    assert_eq!(count(""), None);
    assert!(received(&requests).is_empty());
    assert_eq!(count("The road is long."), Some(7));
    assert_eq!(count("Beyond the village."), Some(10));
    assert_eq!(count("After the well runs dry."), None);
    let counted: Vec<String> = received(&requests).into_iter().map(|(_, body)| counted_prompt(&body)).collect();
    assert_eq!(counted, ["", "The road is long.", "Beyond the village.", "After the well runs dry."]);
}

#[test]
fn the_model_list_resolves_aliases() {
    let mut slugs = ModelSlugs::default();
    let model = "mistralai/mistral-large";
    assert_eq!(vocabulary(model, &slugs), None);
    decode_model_list(&fixture("openrouter/models-alias.json"), &mut slugs);
    assert_eq!(canonicalize_model_name(model, &slugs), Some("mistral-large-2411"));
    assert_eq!(vocabulary(model, &slugs), Some("mistral"));
}

#[test]
fn the_model_list_drops_unresolvable_aliases() {
    let mut slugs = ModelSlugs::default();
    let models = decode_model_list(&fixture("openrouter/models-tilde-alias.json"), &mut slugs);
    let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, ["moonshotai/kimi-k3"]);
    let alias = "~moonshotai/kimi-latest";
    assert_eq!(vocabulary(alias, &slugs), None);
}

#[test]
fn listing_openrouter_models_records_their_slugs_for_counting() {
    let runtime = runtime("counts-openrouter-slugs");
    stage(&runtime, json!({}));
    let models = static_fixture("openrouter/models-alias.json");
    let (port, _requests) = serve(move |_, _| (200, models.to_owned()));
    let config = loopback_openrouter_config(&runtime, port);
    stage_stub_account(&runtime);
    let connection = json!({"model": "mistralai/mistral-large", "account": STUB_ACCOUNT});
    let chat = loopback_openrouter_chat(&config, connection);
    let adapter = Connection::new(&runtime, &chat, &config).unwrap();
    let before = adapter.freeze_prompt_snapshot(&chat, RequestType::Completion, None, None, None);
    assert_eq!(before.unwrap().measured_count, None);
    let models = adapter.list_models().unwrap();
    assert_eq!(models[0].name, "Mistral Large");
    let after = adapter.freeze_prompt_snapshot(&chat, RequestType::Completion, None, None, None);
    assert_eq!(after.unwrap().measured_count.unwrap().method, Method::Tokenizer);
}

#[test]
fn openrouter_counts_render_the_proxy_template() {
    let runtime = runtime("counts-openrouter-proxy");
    stage(&runtime, json!({}));
    let id = test_model_chat(&runtime, Some(SYSTEM_PROMPT), json!({}));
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
    let id = openrouter_chat(&runtime, LLAMA, Some(SYSTEM_PROMPT), json!({}));
    populate(&runtime, &id, populate_standard_transcript);
    let snapshot = freeze(&runtime, &id);
    let vocabulary = runtime.vocabulary("llama3").unwrap();
    let count = vocabulary.count(&render_proxy_prompt(&snapshot)).unwrap() as i64;
    assert_eq!(snapshot.measured_count, Some(Estimate::measured(count, Method::Tokenizer)));
    set_connection(&runtime, &id, json!({"model": "anthropic/claude-sonnet-5"}));
    assert_eq!(freeze(&runtime, &id).measured_count, None);
}

#[test]
fn openrouter_lists_its_models() {
    let runtime = runtime("listing-openrouter");
    let models = static_fixture("openrouter/models.json");
    let (port, requests) = serve(move |_, _| (200, models.to_owned()));
    let config = loopback_openrouter_config(&runtime, port);
    stage_stub_account(&runtime);
    let chat = loopback_openrouter_chat(&config, json!({"account": STUB_ACCOUNT}));
    let adapter = Connection::new(&runtime, &chat, &config).unwrap();
    let names: Vec<String> = adapter.list_models().unwrap().into_iter().map(|model| model.name).collect();
    assert_eq!(names, ["Model One", "Auto Router", "Model Three"]);
    let paths: Vec<String> = received(&requests).into_iter().map(|(path, _)| path).collect();
    assert_eq!(paths, ["/api/v1/models"]);
}

#[test]
fn a_routed_send_learns_provider_names_once_for_the_listing() {
    let runtime = runtime("listing-model-providers");
    stage(&runtime, json!({}));
    let providers = static_fixture("openrouter/providers.json");
    let reply =
        [r#"data: {"choices":[{"delta":{"content":"OK."},"finish_reason":"stop"}]}"#, "", "data: [DONE]", "", ""]
            .join("\n");
    let (port, requests) = serve(move |path, _| match path {
        "/api/v1/providers" => (200, providers.to_owned()),
        _ => (200, reply.clone()),
    });
    let config = loopback_openrouter_config(&runtime, port);
    stage_stub_account(&runtime);
    let generate = |id: &str| {
        let generation = runtime.prepare_chat_send(id, "Hello there.").unwrap();
        Connection::new(&runtime, &live_chat(&runtime, id), &config).unwrap().stream(generation);
    };
    let unrouted = test_model_chat(&runtime, None, json!({"account": STUB_ACCOUNT, "context_size": 8192}));
    generate(&unrouted);
    let routed = json!({"account": STUB_ACCOUNT, "context_size": 8192, "model_providers": ["chutes"]});
    let routed = test_model_chat(&runtime, None, routed);
    generate(&routed);
    generate(&routed);
    let paths: Vec<String> = received(&requests).into_iter().map(|(path, _)| path).collect();
    let completions = "/api/v1/chat/completions";
    assert_eq!(paths, [completions, "/api/v1/providers", completions, completions]);
    let listed: Vec<(String, String)> = runtime
        .list_model_providers(config.provider(openrouter::KEY))
        .unwrap()
        .into_iter()
        .map(|provider| (provider.id, provider.name))
        .collect();
    let named = |id: &str, name: &str| (id.to_owned(), name.to_owned());
    assert_eq!(listed, [named("atlas-cloud", "AtlasCloud"), named("chutes", "Chutes"), named("nameless", "nameless"),]);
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
        runtime.list_model_providers(config.provider(koboldcpp::KEY)).unwrap_err().to_string(),
        "Model providers are not available for provider \"KoboldCPP\"."
    );
}

#[test]
fn a_library_connection_lists_its_models_with_its_values_applied() {
    let runtime = runtime("listing-library");
    assert_eq!(
        runtime.list_library_connection_models(None, &Map::new()).unwrap_err().to_string(),
        "Choose a connection provider first."
    );
    let values = map(json!({"provider": "koboldcpp"}));
    assert_eq!(
        runtime.list_library_connection_models(None, &values).unwrap_err().to_string(),
        "Model picker is not available for provider \"KoboldCPP\"."
    );
    let values = map(json!({"provider": "koboldcpp", "protocol": "text_completions"}));
    let name = runtime.save_library_object(Kind::Connection, None, "Local", &values).unwrap();
    assert_eq!(
        runtime.list_library_connection_models(Some(&name), &Map::new()).unwrap_err().to_string(),
        "Model picker is not available for provider \"KoboldCPP\"."
    );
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
    let saved = Store::new(scratch::saved(&runtime, &id)).open().unwrap();
    assert!(!state_to_string(&saved.state).contains("context_size"));
}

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

fn inspect(runtime: &Runtime, id: &str) -> ItemizedPrompt {
    runtime.inspect_chat_send(id, "").unwrap().prompt
}

#[test]
fn inspecting_a_send_shows_its_formatted_content_and_changes_nothing() {
    let runtime = runtime("inspect-send");
    stage(&runtime, json!({}));
    let values = map(json!({"rows": [{"section": "system_prompt"}], "trim_spaces": true}));
    runtime.save_library_object(Kind::ContextTemplate, Some("Default"), "Default", &values).unwrap();
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate(&runtime, &id, populate_standard_transcript);
    let before = runtime.open_chat(&id).unwrap();
    let inspection = runtime.inspect_chat_send(&id, "  And then?  ").unwrap().prompt;
    assert!(inspection.artifact.ends_with("User:\nAnd then?\n\nAssistant:\n"));
    assert_eq!(inspection.items.len(), 6);
    assert_eq!(runtime.open_chat(&id).unwrap(), before);
    let blank = runtime.inspect_chat_send(&id, "   ").unwrap().prompt;
    let empty = runtime.inspect_chat_send(&id, "").unwrap().prompt;
    assert_eq!((blank.artifact, blank.overview, blank.budget), (empty.artifact, empty.overview, empty.budget));
}

#[test]
fn inspecting_a_continue_leaves_the_message_open() {
    let runtime = runtime("inspect-continue");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate(&runtime, &id, populate_standard_transcript);
    let tail = tail_turn_id(&runtime, &id);
    let inspection = runtime.inspect_chat_continue(&id, tail).unwrap().prompt;
    assert!(inspection.artifact.ends_with("Its first customer was the sunrise itself."));
}

#[test]
fn inspecting_refuses_as_generating_does() {
    let runtime = runtime("inspect-refusals");
    stage(&runtime, json!({}));
    let bare = runtime.create_chat(None);
    let error = runtime.inspect_chat_send(&bare, "Hello.").unwrap_err();
    assert_eq!(error.to_string(), "Choose a connection provider first.");
    let id = test_model_chat(&runtime, Some(SYSTEM_PROMPT), json!({}));
    populate(&runtime, &id, populate_standard_transcript);
    let tail = tail_turn_id(&runtime, &id);
    let error = runtime.inspect_chat_continue(&id, tail).unwrap_err();
    assert_eq!(error.to_string(), "Continuing a message requires a text-completions connection.");
    runtime.with_chat(&id, |chat| chat.streaming = true).unwrap();
    let error = runtime.inspect_chat_swipe(&id, tail).unwrap_err();
    assert_eq!(error.to_string(), "Streaming in progress.");
}

#[test]
fn an_inspection_budgets_by_the_backends_count_over_the_estimate() {
    let runtime = runtime("inspect-counts");
    stage(&runtime, json!({}));
    let id = koboldcpp_chat(&runtime, closed_port(), Some(SYSTEM_PROMPT));
    populate(&runtime, &id, populate_standard_transcript);
    set_connection(&runtime, &id, json!({"context_size": 4096}));
    let estimated = inspect(&runtime, &id);
    assert_eq!(estimated.snapshot.measured_count, None, "the backend is unreachable");
    assert_eq!(estimated.budget.unwrap().used, estimated.overview.total);
    let (port, _requests) = serve(fixed_counter(1234));
    set_connection(&runtime, &id, json!({"port": port}));
    let measured = inspect(&runtime, &id);
    assert_eq!(measured.snapshot.measured_count, Some(Estimate::measured(1234, Method::TokenCount)));
    assert_eq!(measured.budget.unwrap().used, 1234);
    let id = test_model_chat(&runtime, Some(SYSTEM_PROMPT), json!({}));
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(inspect(&runtime, &id).snapshot.measured_count, None, "the estimate path");
}

#[test]
fn openrouter_models_canonicalize_by_their_longest_known_fragment() {
    let cases: &[(&str, Option<&str>)] = &[
        ("thedrummer/rocinante-12b", Some("mistral-nemo")),
        ("microsoft/wizardlm-2-8x22b", Some("mixtral")),
        ("deepseek/deepseek-r1-distill-llama-70b", Some("llama-3")),
        ("gryphe/mythomax-l2-13b", Some("llama-2")),
        ("mancer/weaver", Some("llama-2")),
        ("meta-llama/llama-3.1-8b-instruct", Some("llama-3")),
        ("google/gemma-4-31b-it:free", Some("gemma-4")),
        ("google/gemini-2.5-flash", Some("gemini-2")),
        ("openai/gpt-5.4-mini:batch", Some("gpt-5")),
        ("openai/o3-mini-high", Some("o3")),
        ("mistralai/ministral-8b-2512", Some("ministral")),
        ("mistralai/mixtral-8x22b-instruct", Some("mixtral")),
        ("z-ai/glm-5.2", Some("glm-5")),
        ("qwen/qwen3.6-35b-a3b", Some("qwen-3.6")),
        ("moonshotai/kimi-k2.7-code", Some("kimi-k2")),
        ("Meta-Llama/Llama-3.1-8B-Instruct", Some("llama-3")),
        ("openai/gpt-4o-mini", Some("gpt-4o")),
        ("openai/gpt-4.1-nano", Some("gpt-4.1")),
        ("openai/gpt-4-turbo", Some("gpt-4")),
        ("cohere/command-r7b-12-2024", Some("command-r7b")),
        ("cohere/command-r-plus-08-2024", Some("command-r")),
        ("qwen/qwen3.5-27b", Some("qwen-3.5")),
        ("qwen/qwen3-coder-next", Some("qwen-3")),
        ("openrouter/auto", None),
        ("openrouter/free", None),
        ("anthropic/claude-sonnet-5", None),
        ("x-ai/grok-4.5", None),
        ("~moonshotai/kimi-latest", None),
        ("mistralai/mistral-large", None),
        ("", None),
        (":free", None),
    ];
    let slugs = ModelSlugs::default();
    for &(model, canonical) in cases {
        assert_eq!(canonicalize_model_name(model, &slugs), canonical, "{model}");
    }
    assert_eq!(vocabulary("thedrummer/rocinante-12b", &slugs), Some("mistral-tekken"));
}

#[test]
fn a_provider_without_canonicalization_selects_no_vocabulary() {
    let runtime = runtime("canonical-none");
    let adapter = koboldcpp::KEY.adapter();
    let model = "meta-llama/llama-3.1-8b-instruct";
    assert_eq!(adapter.canonicalize_model_name(&runtime, model), None);
    let adapter = openrouter::KEY.adapter();
    assert_eq!(adapter.canonicalize_model_name(&runtime, model), Some("llama-3"));
}

#[test]
fn the_registry_lists_each_provider_once_with_what_it_needs() {
    let keys: Vec<ProviderKey> = ProviderKey::all().collect();
    assert_eq!(keys, [koboldcpp::KEY, llamacpp::KEY, codex::KEY, openai_compatible::KEY, openrouter::KEY]);
    assert_eq!(ADAPTERS.len(), keys.len());
    let unique: HashSet<ProviderKey> = keys.iter().copied().collect();
    assert_eq!(unique.len(), keys.len());
    let config = Config::default();
    let shipped: Vec<ProviderKey> = (config.providers.iter()).map(|provider| provider.key).collect();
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
            assert!(ConnectionPreset::FIELDS.iter().any(|row| row.key == field && row.shown()), "{key:?}: {field}");
            assert!(!ConnectionPreset::is_universal_field(field), "{key:?}: {field}");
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
    assert_eq!(serde_json::to_value(koboldcpp::KEY).unwrap(), json!("koboldcpp"));
    assert_eq!(serde_json::to_value(llamacpp::KEY).unwrap(), json!("llamacpp"));
    assert_eq!(serde_json::to_value(openrouter::KEY).unwrap(), json!("openrouter"));
    assert_eq!(serde_json::to_value(codex::KEY).unwrap(), json!("openai-codex"));
    assert_eq!(serde_json::to_value(openai_compatible::KEY).unwrap(), json!("openai-compatible"));
    assert_eq!(ProviderKey::parse("ollama"), None);
    assert_eq!(ProviderKey::parse("KoboldCPP"), None);
    assert!(serde_json::from_value::<ProviderKey>(json!("ollama")).is_err());
}

#[test]
fn no_source_file_outside_the_provider_module_names_a_provider() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let names: Vec<String> =
        ProviderKey::all().flat_map(|key| [key.name(), key.label()]).map(str::to_lowercase).collect();
    let mut named = Vec::new();
    for path in files(&src) {
        let tests = |path: &Path| path.file_name().is_some_and(|name| name == "tests.rs" || name == "tests");
        if path.starts_with(src.join("provider")) || tests(&path) || path.parent().is_some_and(tests) {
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

#[test]
fn the_connection_test_and_the_model_listing_read_the_account() {
    let runtime = runtime("account-connection-test");
    stage(&runtime, json!({}));
    let models = static_fixture("openrouter/models.json");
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
    for (connection, refusal) in [(&none, "API key is required."), (&gone, "OpenRouter has no account named \"Gone\".")]
    {
        assert_eq!(connection.test_connection().unwrap_err().to_string(), refusal);
        assert_eq!(connection.list_models().unwrap_err().to_string(), refusal);
    }
    let sent: Vec<(String, Option<String>)> =
        (requests.try_iter()).map(|request| (request.path.clone(), request.bearer())).collect();
    let personal = Some("personal-key".to_owned());
    assert_eq!(
        sent,
        [("/api/v1/chat/completions".to_owned(), personal.clone()), ("/api/v1/models".to_owned(), personal)]
    );
    for (account, refusal) in
        [(Value::Null, "API key is required."), (json!("Gone"), "OpenRouter has no account named \"Gone\".")]
    {
        let values = map(json!({"provider": "openrouter", "account": account}));
        let listed = runtime.list_library_connection_models(None, &values);
        assert_eq!(listed.unwrap_err().to_string(), refusal, "the library's listing");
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
    assert_eq!(runtime.test_chat_connection(&id).unwrap_err().to_string(), "KoboldCPP has no account named \"Gone\".");
    let bearers: Vec<Option<String>> = (requests.try_iter())
        .filter(|request| request.path == "/api/extra/generate/stream")
        .map(|request| request.bearer())
        .collect();
    assert_eq!(bearers, [None, None, Some("home-key".to_owned())]);
}

#[test]
fn each_provider_holds_its_own_kind_of_credential() {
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

fn codex_connection<'a>(runtime: &'a Runtime, id: &str, backend: u16, issuer: u16) -> Connection<'a> {
    let config = loopback_codex_config(runtime, backend, issuer);
    Connection::new(runtime, &live_chat(runtime, id), &config).unwrap()
}

#[test]
fn codex_ships_its_endpoints_and_takes_a_login_and_model() {
    let adapter = codex::KEY.adapter();
    assert_eq!((codex::KEY.name(), adapter.label()), ("openai-codex", "OpenAI Codex"));
    let config = Config::default();
    let provider = config.provider(codex::KEY);
    assert_eq!(provider.category, ProviderCategory::OauthSubscription);
    assert!(!provider.category.auth_required());
    assert_eq!(provider.connection_fields(), ["model"]);
    let urls: Vec<(EndpointIntent, String)> = (provider.endpoints.iter())
        .map(|endpoint| (endpoint.intent, provider.endpoint_url(endpoint.intent).unwrap()))
        .collect();
    let url = |intent, url: &str| (intent, url.to_owned());
    assert_eq!(
        urls,
        [
            url(EndpointIntent::ChatCompletions, "https://chatgpt.com/backend-api/codex/responses"),
            url(EndpointIntent::ModelList, "https://chatgpt.com/backend-api/codex/models?client_version=99.0.0"),
            url(EndpointIntent::Authorize, "https://auth.openai.com/oauth/authorize"),
            url(EndpointIntent::Token, "https://auth.openai.com/oauth/token"),
            url(EndpointIntent::Revoke, "https://auth.openai.com/oauth/revoke"),
            url(EndpointIntent::DeviceUserCode, "https://auth.openai.com/api/accounts/deviceauth/usercode"),
            url(EndpointIntent::DeviceToken, "https://auth.openai.com/api/accounts/deviceauth/token"),
        ]
    );
    assert_eq!(
        adapter.supported_samplers(Protocol::ChatCompletions),
        [("reasoning_effort", "reasoning.effort"), ("verbosity", "text.verbosity")]
    );
    assert!(adapter.supported_samplers(Protocol::TextCompletions).is_empty());
    assert_eq!(provider.protocols(), [Protocol::ChatCompletions]);
}

#[test]
fn codex_sends_its_golden_with_its_login_in_the_headers() {
    let runtime = runtime("golden-codex-baseline");
    stage(&runtime, json!({}));
    stage_login(&runtime, CODEX_ACCOUNT, 3600);
    let id = codex_chat(&runtime, Some(SYSTEM_PROMPT), json!({}));
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(encode(&runtime, &id), golden("27_codex_responses_baseline_send"));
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
    assert_eq!(body.get("instructions"), None, "no system message, no instructions");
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
    assert_eq!(body["reasoning"], json!({"effort": "high", "summary": "auto"}));
    assert_eq!(body["text"], json!({"verbosity": "low"}));
    let keys: Vec<&str> = body.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, ["model", "instructions", "input", "stream", "store", "reasoning", "text"]);
    let test = decode(&encode_connection_test(&runtime, &id));
    assert_eq!(test["input"][0]["content"][0]["text"], "Reply with OK.");
    assert_eq!(test.get("max_tokens"), None, "the one-token override falls away");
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
            model: Some("gpt-5.3-codex".into()),
            provider: Some("openai".into()),
            ..Delta::default()
        }
    );
    let incomplete = last(json!({
        "type": "response.incomplete",
        "response": {"incomplete_details": {"reason": "max_output_tokens"}},
    }));
    assert_eq!(incomplete.finish_reason.as_deref(), Some("max_output_tokens"));
    let failed = json!({
        "type": "response.failed",
        "response": {"error": {"code": "server_error", "message": "The model failed."}},
    });
    assert_eq!(decode(failed), Event::Failed("The model failed. (server_error)".to_owned()));
    let error = json!({"type": "error", "code": "rate_limit_exceeded", "message": "Slow down."});
    assert_eq!(decode(error), Event::Failed("Slow down. (rate_limit_exceeded)".to_owned()));
    let other = delta(json!({"type": "response.output_item.added", "item": {}}));
    assert_eq!(other, Delta::default());
    assert_eq!(codex::decode_event(None).unwrap(), Event::Done);
}

#[test]
fn codex_reads_its_errors_and_replans_only_an_overflow() {
    let adapter = codex::KEY.adapter();
    let read = |body: Value| adapter.parse_error(&body);
    assert_eq!(read(json!({"error": {"message": "Bad model."}})), "Bad model.");
    assert_eq!(read(json!({"message": "Not found."})), "Not found.");
    assert_eq!(read(json!({"detail": "x"})), r#"{"detail":"x"}"#);
    let runtime = runtime("codex-overflow");
    stage(&runtime, json!({}));
    let id = codex_chat(&runtime, None, json!({}));
    add_user_turn(&runtime, &id, "Hello there.");
    let snapshot = freeze(&runtime, &id);
    let connection = codex_connection(&runtime, &id, closed_port(), closed_port());
    let refused =
        |status, body: &str| TransportError::RequestFailed { message: String::new(), status, body: body.to_owned() };
    let recover = |error| adapter.recover(&connection, &error, &snapshot);
    for body in [
        r#"{"error":{"code":"context_length_exceeded","message":"Too long."}}"#,
        r#"{"error":{"message":"This model's maximum context length is 400000 tokens."}}"#,
        "Context length exceeded",
    ] {
        assert_eq!(recover(refused(400, body)), Recovery::Replan, "{body}");
    }
    assert_eq!(recover(refused(400, r#"{"error":{"message":"Bad."}}"#)), Recovery::No);
    assert_eq!(recover(refused(500, "context_length_exceeded")), Recovery::No);
    let resent = Snapshot { resent: true, ..snapshot.clone() };
    let unauthorized = refused(401, "");
    assert_eq!(adapter.recover(&connection, &unauthorized, &resent), Recovery::No);
}

const CODEX_MODELS: &str = r#"{"models":[
    {"slug":"gpt-5.3-codex","display_name":"GPT-5.3-Codex","context_window":272000,"visibility":"list"},
    {"id":"gpt-5.2","display_name":"GPT-5.2","max_context_window":400000},
    {"slug":"codex-internal","display_name":"Internal","context_window":1000,"visibility":"hide"},
    {"display_name":"No id"}
]}"#;

#[test]
fn codex_lists_its_visible_models_and_reads_the_window() {
    let runtime = runtime("codex-models");
    stage_login(&runtime, CODEX_ACCOUNT, 3600);
    let (backend, requests) = serve_whole(|path, _| match path {
        "/backend-api/codex/models?client_version=99.0.0" => (200, CODEX_MODELS.to_owned()),
        _ => (404, String::new()),
    });
    let id = codex_chat(&runtime, None, json!({}));
    let connection = codex_connection(&runtime, &id, backend, closed_port());
    let models = connection.list_models().unwrap();
    let listed: Vec<(&str, &str, Option<i64>)> =
        (models.iter()).map(|model| (model.id.as_str(), model.name.as_str(), model.context_length)).collect();
    assert_eq!(listed, [("gpt-5.3-codex", "GPT 5.3 Codex", Some(272_000)), ("gpt-5.2", "GPT 5.2", Some(400_000)),]);
    assert_eq!(connection.max_context_size(), Some(272_000));
    let request = requests.recv().unwrap();
    assert_eq!(request.bearer().as_deref(), Some("access-1"));
    assert!((request.head.to_lowercase()).contains(&format!("chatgpt-account-id: {CODEX_ACCOUNT_ID}")));
}

#[test]
fn codex_refuses_to_reach_the_backend_without_a_login() {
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
    assert_eq!(connection.test_connection().unwrap_err().to_string(), "OpenAI Codex has no account named \"Gone\".");
    assert!(received(&requests).is_empty(), "the backend was asked nothing");
}

#[test]
fn codex_counts_its_slugs_by_the_shared_fragments_vocabulary() {
    let runtime = runtime("codex-vocabulary");
    let adapter = codex::KEY.adapter();
    assert_eq!(adapter.canonicalize_model_name(&runtime, "gpt-5.3-codex"), Some("gpt-5"));
    assert_eq!(adapter.canonicalize_model_name(&runtime, "GPT-5.1-Codex-Max"), Some("gpt-5"));
    assert_eq!(adapter.canonicalize_model_name(&runtime, "codex-mini"), None);
    assert!(find_canonical_vocabulary("gpt-5").is_some());
    stage(&runtime, json!({}));
    let id = codex_chat(&runtime, Some("Be brief."), json!({}));
    add_user_turn(&runtime, &id, "Hello there.");
    let connection = runtime.connection(&id).unwrap();
    let snapshot = freeze(&runtime, &id);
    let (count, method) = connection.count_prompt(&snapshot).unwrap();
    assert_eq!(method, Method::Tokenizer);
    assert_eq!(connection.adapter().provider_model(&connection).unwrap().as_deref(), Some("gpt-5.3-codex"));
    let vocabulary = runtime.vocabulary("gpt-oss").unwrap();
    let proxy = vocabulary.count(&render_proxy_prompt(&snapshot)).unwrap();
    assert_eq!(count, i64::try_from(proxy).unwrap());
}

#[test]
fn codex_usage_calibrates_the_envelope_and_drops_reasoning() {
    let runtime = runtime("codex-calibration");
    stage(&runtime, json!({}));
    let id = codex_chat(&runtime, Some("Be brief."), json!({"context_size": 8192}));
    add_user_turn(&runtime, &id, "Hello there.");
    assert_eq!(freeze(&runtime, &id).budget.unwrap().margin, 500);
    let adapter = runtime.connection(&id).unwrap();
    let chat = runtime.open_chat(&id).unwrap();
    let mut message = ModelMessage::new(&chat, &Config::default());
    let mut sample = |snapshot: &mut Snapshot, overhead: i64| {
        let items = estimated_candidates(snapshot);
        snapshot.backend_count = Some(items + overhead);
        snapshot.served_provider = Some(codex::SERVED_PROVIDER.to_owned());
        snapshot.served_model = Some("gpt-5.3-codex".into());
        message.completion_tokens = 40;
        message.reasoning_tokens = 25;
        finalize(&adapter, &mut message, 0, snapshot);
        assert_eq!(message.completion_tokens, 15, "reasoning dropped");
    };
    let mut two = freeze(&runtime, &id);
    sample(&mut two, 20);
    assert_ne!(freeze(&runtime, &id).budget.unwrap().margin, 500, "parity learned");
    add_model_turn(&runtime, &id, "Hi.");
    add_user_turn(&runtime, &id, "How are you?");
    let mut four = freeze(&runtime, &id);
    sample(&mut four, 30);
    let adapter = runtime.connection(&id).unwrap();
    let snapshot = freeze(&runtime, &id);
    let overhead = adapter.estimate_overhead(&snapshot).unwrap();
    let values: Vec<(Option<i64>, Method)> =
        (overhead.iter()).map(|(_, estimate)| (estimate.value, estimate.method)).collect();
    assert_eq!(values, [(Some(20), Method::Calibrated), (Some(10), Method::Calibrated)]);
}

#[test]
fn openai_compatible_sends_its_golden_and_merges_its_extra_request_fields_last() {
    let runtime = runtime("golden-openai-compatible");
    stage(&runtime, json!({}));
    let id = compatible_chat(&runtime, "http://127.0.0.1:1/v1", json!({"model": "deepseek-chat"}));
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(encode(&runtime, &id), golden("28_openai_compatible_chat_baseline_send"));
    set_samplers(&runtime, &id, json!({"temperature": null, "top_k": 40, "reasoning_effort": "none"}));
    let extra = json!({"top_k": 20, "stream_options": null, "thinking": {"type": "disabled"}});
    set_connection(&runtime, &id, json!({"model": null, "extra_request_fields": extra}));
    let snapshot = freeze(&runtime, &id);
    let body = decode(&encode_request(&snapshot));
    let keys: Vec<&str> = body.as_object().unwrap().keys().map(String::as_str).collect();
    let samplers = ["max_tokens", "top_k", "top_p", "frequency_penalty", "presence_penalty", "reasoning_effort"];
    assert_eq!(keys, [&["stream", "messages"][..], &samplers, &["thinking"]].concat());
    assert_eq!((&body["top_k"], &body["reasoning_effort"]), (&json!(20), &json!("none")));
    let message = add_model_turn(&runtime, &id, "Done.");
    runtime.with_chat(&id, |chat| chat.keep_snapshot(message, snapshot.clone())).unwrap();
    scratch::saved(&runtime, &id);
    let recorded = runtime.read_message_itemization(&id, message).unwrap().prompt.unwrap().snapshot.inputs;
    assert_eq!((recorded.base_url, recorded.extra_fields), (snapshot.inputs.base_url, snapshot.inputs.extra_fields));
}

#[test]
fn openai_compatible_reaches_its_endpoints_under_the_base_url_with_its_key() {
    let runtime = runtime("openai-compatible-endpoints");
    stage(&runtime, json!({}));
    let models = r#"{"data":[{"id":"a","context_length":4096},{"id":"b","max_model_len":8192},
        {"id":"c","context_window":16384},{"id":"d","max_context_length":32768},{"id":"e"}]}"#;
    let (port, requests) = serve_whole(move |path, _| match path {
        "/v1/models?key=1" => (200, models.to_owned()),
        _ => (200, "data: [DONE]\n\n".to_owned()),
    });
    let id = compatible_chat(&runtime, &format!("http://127.0.0.1:{port}/v1/?key=1"), json!({"model": "c"}));
    let connection = runtime.connection(&id).unwrap();
    let listed: Vec<(String, Option<i64>)> =
        (connection.list_models().unwrap().into_iter()).map(|model| (model.id, model.context_length)).collect();
    let windows = [("a", Some(4096)), ("b", Some(8192)), ("c", Some(16384)), ("d", Some(32768)), ("e", None)];
    assert_eq!(listed, windows.map(|(id, window)| (id.to_owned(), window)));
    stage_account(&runtime, openai_compatible::KEY, "Deep", "deep-key");
    set_connection(&runtime, &id, json!({"account": "Deep"}));
    runtime.connection(&id).unwrap().test_connection().unwrap();
    let sent: Vec<(String, Option<String>)> =
        (received(&requests).into_iter()).map(|request| (request.path.clone(), request.bearer())).collect();
    let models = ("/v1/models?key=1".to_owned(), None);
    let send = ("/v1/chat/completions?key=1".to_owned(), Some("deep-key".to_owned()));
    assert_eq!(sent, [models, send]);
}

#[test]
fn openai_compatible_replans_a_refusal_naming_the_context() {
    let runtime = runtime("openai-compatible-overflow");
    stage(&runtime, json!({}));
    let id = compatible_chat(&runtime, "http://127.0.0.1:1/v1", json!({}));
    add_user_turn(&runtime, &id, "Hello there.");
    let snapshot = freeze(&runtime, &id);
    let refusal = |status, body: &str| TransportError::RequestFailed {
        message: openai_compatible::KEY.adapter().parse_error(&serde_json::from_str(body).unwrap_or(Value::Null)),
        status,
        body: body.to_owned(),
    };
    for (error, replans) in [
        (refusal(400, r#"{"error":{"message":"This model's maximum context length is 8192 tokens."}}"#), true),
        (refusal(400, r#"{"error":"The request exceeds the available context size."}"#), true),
        (refusal(413, "Prompt Too Long"), true),
        (refusal(401, r#"{"error":{"message":"Invalid API key."}}"#), false),
    ] {
        assert_eq!(recoverable_overflow(&runtime, &id, &error, &snapshot), replans, "{error}");
    }
}

#[test]
fn openai_compatible_counts_a_reply_without_usage_and_calibrates_by_its_host_and_port() {
    let runtime = runtime("openai-compatible-calibration");
    stage(&runtime, json!({}));
    let id = compatible_chat(&runtime, "http://127.0.0.1:1/v1", json!({"model": LLAMA, "context_size": 8192}));
    add_user_turn(&runtime, &id, "Hello there.");
    let adapter = runtime.connection(&id).unwrap();
    let chat = runtime.open_chat(&id).unwrap();
    let mut message = ModelMessage::new(&chat, &Config::default());
    message.content = Arc::new("Hello there, traveler.".into());
    message.reasoning = Arc::new("A greeting.".into());
    message.completion_tokens = 3;
    let llama = runtime.vocabulary("llama3").unwrap();
    let count = |text: &str| u32::try_from(llama.count(text).unwrap()).unwrap();
    let streamed =
        |backend_count, streamed_reasoning| Snapshot { backend_count, streamed_reasoning, ..freeze(&runtime, &id) };
    finalize(&adapter, &mut message, 0, &streamed(None, true));
    let counted = (count("Hello there, traveler."), count("A greeting."));
    assert_eq!((message.completion_tokens, message.reasoning_tokens), counted, "a continued reply recounted");
    let mut sample = |snapshot: &mut Snapshot, overhead: i64| {
        snapshot.backend_count = Some(estimated_candidates(snapshot) + overhead);
        snapshot.streamed_reasoning = true;
        (message.completion_tokens, message.reasoning_tokens) = (40, 0);
        finalize(&adapter, &mut message, 0, snapshot);
        assert_eq!(message.completion_tokens, 40 - counted.1, "the counted reasoning taken out of the usage");
    };
    sample(&mut freeze(&runtime, &id), 20);
    add_model_turn(&runtime, &id, "Hi.");
    add_user_turn(&runtime, &id, "How are you?");
    sample(&mut freeze(&runtime, &id), 30);
    let calibrated = |id: &str| {
        let overhead = runtime.connection(id).unwrap().estimate_overhead(&freeze(&runtime, id));
        overhead.map(|overhead| overhead.iter().map(|(_, estimate)| estimate.method).collect::<Vec<_>>())
    };
    assert_eq!(calibrated(&id), Some(vec![Method::Calibrated, Method::Calibrated]));
    let elsewhere = compatible_chat(&runtime, "http://127.0.0.1:2/v1", json!({"model": LLAMA}));
    add_user_turn(&runtime, &elsewhere, "Hello there.");
    assert_eq!(calibrated(&elsewhere), None, "a server at another port learned nothing");
    set_connection(&runtime, &id, json!({"model": "unknown-model"}));
    (message.completion_tokens, message.reasoning_tokens) = (9, 5);
    finalize(&adapter, &mut message, 5, &streamed(None, true));
    assert_eq!((message.completion_tokens, message.reasoning_tokens), (9, 5), "no tokenizer keeps the counts");
    set_connection(&runtime, &id, json!({"model": LLAMA}));
    (message.reasoning, message.reasoning_tokens) = (Arc::new("".into()), 500);
    finalize(&adapter, &mut message, 500, &streamed(None, false));
    assert_eq!(message.reasoning_tokens, 500, "unseen reasoning keeps its reported count");
    (message.reasoning, message.completion_tokens) = (Arc::new("A greeting.".into()), 40);
    finalize(&adapter, &mut message, 500, &streamed(Some(100), false));
    let kept = (message.completion_tokens, message.reasoning_tokens);
    assert_eq!(kept, (40, 500), "a continuation adding no reasoning keeps its reported count");
    (message.completion_tokens, message.reasoning_tokens) = (50, 1);
    finalize(&adapter, &mut message, 1, &streamed(Some(100), true));
    let recounted = (message.completion_tokens, message.reasoning_tokens);
    assert_eq!(recounted, (50 - (counted.1 - 1), counted.1), "a continuation reasoning again counted out of the usage");
}

#[test]
fn openai_compatible_sends_its_text_golden_with_each_sampler_under_its_shared_names() {
    let runtime = runtime("golden-openai-compatible-text");
    stage(&runtime, json!({}));
    let connection = json!({"protocol": "text_completions", "model": "local-model"});
    let id = compatible_chat(&runtime, "http://127.0.0.1:1/v1", connection);
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(encode(&runtime, &id), golden("29_openai_compatible_text_baseline_send"));
    set_samplers(
        &runtime,
        &id,
        json!({
            "seed": 7, "temperature": 0.75, "dry_multiplier": 0.8, "adaptive_target": 0.5,
            "dynamic_temperature_range": 1.0, "ignore_eos_token": true, "grammar_string": "root ::= \"x\"",
            "banned_tokens": ["PresetBan"],
        }),
    );
    let body = decode(&encode(&runtime, &id));
    let expected = json!({
        "seed": 7, "dry_sequence_breakers": ["\n", ":", "\"", "*"], "banned_strings": ["PresetBan"],
        "adaptive_target": 0.5, "adaptive_decay": 0.9, "dynatemp_range": 1.0, "dynamic_temperature": true,
        "dynatemp_low": 0.0, "dynatemp_high": 1.75, "ban_eos_token": false, "ignore_eos": true,
        "grammar": "root ::= \"x\"", "grammar_string": "root ::= \"x\"",
    });
    let sent: Map<String, Value> =
        (expected.as_object().unwrap().keys()).map(|key| (key.clone(), body[key].clone())).collect();
    assert_eq!(Value::Object(sent), expected);
}

#[test]
fn openai_compatible_counts_a_text_prompt_whole_and_calibrates_only_from_chat_replies() {
    let runtime = runtime("openai-compatible-text-count");
    stage(&runtime, json!({}));
    let connection = json!({"protocol": "text_completions", "model": LLAMA, "context_size": 8192});
    let id = compatible_chat(&runtime, "http://127.0.0.1:1/v1", connection);
    add_user_turn(&runtime, &id, "Hello there.");
    let snapshot = freeze(&runtime, &id);
    let prompt = decode(&encode_request(&snapshot))["prompt"].as_str().unwrap().to_owned();
    let count = i64::try_from(runtime.vocabulary("llama3").unwrap().count(&prompt).unwrap()).unwrap();
    assert_eq!(snapshot.measured_count, Some(Estimate::measured(count, Method::Tokenizer)));
    assert_eq!(snapshot.budget.unwrap().margin, 500);
    let adapter = runtime.connection(&id).unwrap();
    let mut message = ModelMessage::new(&runtime.open_chat(&id).unwrap(), &Config::default());
    for overhead in [20, 30] {
        let mut snapshot = freeze(&runtime, &id);
        snapshot.backend_count = Some(estimated_candidates(&snapshot) + overhead);
        finalize(&adapter, &mut message, 0, &snapshot);
        add_model_turn(&runtime, &id, "Hi.");
        add_user_turn(&runtime, &id, "How are you?");
    }
    set_connection(&runtime, &id, json!({"protocol": "chat_completions"}));
    let overhead = runtime.connection(&id).unwrap().estimate_overhead(&freeze(&runtime, &id));
    assert_eq!(overhead, None, "a text reply taught the chat calibration nothing");
}

fn llama_server(path: &str, body: &str) -> (u16, String) {
    let answer = match path {
        "/tokenize" => {
            let body = decode(body);
            let count = body["content"].as_str().unwrap().chars().count() + usize::from(body["add_special"] == true);
            json!({"tokens": vec![1; count]})
        }
        "/props" => json!({"default_generation_settings": {"n_ctx": 8192}, "n_ctx": 16384}),
        "/props?model=org%2Fsecond.gguf" => json!({"n_ctx": 4096}),
        "/v1/models" => json!({"data": [{"id": "first.gguf"}, {"id": "org/second.gguf"}]}),
        _ => return (200, "data: [DONE]\n\n".to_owned()),
    };
    (200, answer.to_string())
}

#[test]
fn llamacpp_sends_the_compatible_text_golden() {
    let runtime = runtime("golden-llamacpp");
    stage(&runtime, json!({}));
    let id = llamacpp_chat(&runtime, closed_port(), json!({"model": "local-model"}));
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(encode(&runtime, &id), golden("29_openai_compatible_text_baseline_send"));
}

#[test]
fn llamacpp_counts_through_tokenize_adding_special_tokens_only_to_the_whole_prompt() {
    let runtime = runtime("counts-llamacpp");
    stage(&runtime, json!({}));
    let (port, requests) = serve(llama_server);
    let id = llamacpp_chat(&runtime, port, json!({"context_size": 8192}));
    add_user_turn(&runtime, &id, "Hello there.");
    let snapshot = freeze(&runtime, &id);
    let chars = |text: &str| text.chars().count() as i64;
    let counted = |count| Estimate::measured(count, Method::TokenCount);
    let prompt = "Be brief.\n\nUser:\nHello there.\n\nAssistant:\n";
    assert_eq!(snapshot.measured_count, Some(counted(chars(prompt) + 1)));
    assert_eq!(snapshot.budget.unwrap().margin, 0);
    let sent = || -> Vec<(String, Value, Value)> {
        (received(&requests).into_iter())
            .map(|(path, body)| {
                assert_eq!(path, "/tokenize");
                let body = decode(&body);
                (body["content"].as_str().unwrap().to_owned(), body["add_special"].clone(), body["model"].clone())
            })
            .collect()
    };
    let asked = |texts: &[&str], model: Value| -> Vec<(String, Value, Value)> {
        texts.iter().map(|&text| (text.to_owned(), json!(text == prompt), model.clone())).collect()
    };
    assert_eq!(sent(), asked(&["Be brief.", "Hello there.", "User:\n", "\n\n", prompt], Value::Null));
    set_connection(&runtime, &id, json!({"model": "org/second.gguf"}));
    freeze(&runtime, &id);
    let named = asked(&["Be brief.", "User:\n", "\n\n", prompt], json!("org/second.gguf"));
    assert_eq!(sent(), named, "the fragments counted again for the named model");
    let mut message = ModelMessage::new(&runtime.open_chat(&id).unwrap(), &Config::default());
    (message.content, message.reasoning) = (Arc::new("Hi.".into()), Arc::new("Greet.".into()));
    finalize(&runtime.connection(&id).unwrap(), &mut message, 0, &snapshot);
    assert_eq!((message.completion_tokens, message.reasoning_tokens), (3, 6));
}

#[test]
fn llamacpp_reads_its_window_from_props_and_names_the_loaded_or_named_model() {
    let runtime = runtime("llamacpp-server");
    stage(&runtime, json!({}));
    let (port, requests) = serve(llama_server);
    let id = llamacpp_chat(&runtime, port, json!({}));
    runtime.test_chat_connection(&id).unwrap();
    let config = runtime.config();
    let size = runtime.open_chat(&id).unwrap().setting(&config, Kind::Connection, "context_size").unwrap();
    assert_eq!(size.value, json!(8192), "refreshed once connected");
    let adapter = llamacpp::KEY.adapter();
    let connection = runtime.connection(&id).unwrap();
    assert_eq!(adapter.provider_model(&connection).unwrap().as_deref(), Some("first.gguf"));
    set_connection(&runtime, &id, json!({"model": "org/second.gguf"}));
    let connection = runtime.connection(&id).unwrap();
    assert_eq!(connection.max_context_size(), Some(4096));
    assert_eq!(adapter.provider_model(&connection).unwrap().as_deref(), Some("org/second.gguf"));
    let paths: Vec<String> = received(&requests).into_iter().map(|(path, _)| path).collect();
    assert_eq!(paths, ["/v1/completions", "/props", "/v1/models", "/props?model=org%2Fsecond.gguf"]);
}
