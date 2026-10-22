use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use ashyo::chat::{self, Message, SettingsPatch};
use ashyo::config::{Config, ConnectionPreset, Kind, Protocol};
use ashyo::context::{
    Estimate, ItemizedPrompt, Method, ProviderCounts, RequestType, Snapshot, estimate_token_weight,
    measure_token_weight,
};
use ashyo::prompt::Inputs;
use ashyo::provider::{
    ADAPTERS, CredentialState, ProviderKey, Recovery, codex, koboldcpp, openai_compatible, openrouter,
};
use ashyo::runtime::{Connection, Error as RuntimeError, Generate, Runtime};
use ashyo::settings_patch;
use ashyo::transport::{Delta, Error as TransportError, Event};
use serde_json::{Map, Value, json};

use crate::codex_support;
use crate::http;
use crate::json;
use crate::scratch;
use crate::staging;
use crate::transcript;

use codex_support::stage_login;
use http::{Routes, received};
use json::map;
use scratch::{files, runtime};
use staging::{
    KOBOLDCPP_ERROR_BODY, STUB_ACCOUNT, add_model_turn, add_user_turn, codex_chat, compatible_chat, fixture, golden,
    koboldcpp_chat, live_chat, llamacpp_chat, open_chat, openrouter_chat, populate, set_connection, stage,
    stage_account, stage_stub_account, staged, test_model_chat,
};
use transcript::{SYSTEM_PROMPT, populate_standard_transcript};
use uuid::Uuid;

#[track_caller]
fn routed(name: &str, routes: &Routes) -> Runtime {
    let runtime = scratch::prepare_on(scratch::paths(name), routes);
    stage(&runtime, json!({}));
    runtime
}

fn counted_prompt(body: &str) -> String {
    let body: Value = serde_json::from_str(body).unwrap();
    body["prompt"].as_str().unwrap().to_owned()
}

fn character_counter(path: &str, body: &str) -> (u16, String) {
    if !path.ends_with("tokencount") {
        return (404, String::new());
    }
    let count = counted_prompt(body).chars().count() + 1;
    (200, json!({"value": count}).to_string())
}

fn update(runtime: &Runtime, id: &str, patch: &SettingsPatch) {
    runtime.update_chat_settings(id, patch).unwrap();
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
    assert_eq!(json!(snapshot.measured_count), golden["count"], "{name}");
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

fn reply(runtime: &Runtime, id: &str) -> Message {
    Message::model(&runtime.open_chat(id).unwrap(), &Config::default())
}

fn counts(message: &Message) -> (u32, u32) {
    let model = message.reply.as_deref().unwrap();
    (model.completion_tokens, model.reasoning_tokens)
}

fn finalize(connection: &Connection, message: &mut Message, base: u32, snapshot: &Snapshot) {
    let adapter = connection.adapter();
    adapter.finalize(connection, message, base, snapshot).unwrap();
}

#[test]
fn koboldcpp_sends_tests_the_connection_without_a_budget_and_inspects_a_budget_as_its_goldens() {
    let runtime = staged("golden-baseline");
    let id = koboldcpp_chat(&runtime, Some(SYSTEM_PROMPT));
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(encode(&runtime, &id), golden("01_kobold_text_baseline_send"));
    update(&runtime, &id, &settings_patch!(sampler_overrides: map(json!({"temperature": 0.5}))));
    assert_eq!(encode_connection_test(&runtime, &id), golden("15_kobold_text_connection_test"));
    let budgeted = koboldcpp_chat(&runtime, Some(SYSTEM_PROMPT));
    set_connection(&runtime, &budgeted, json!({"context_size": 4096}));
    populate(&runtime, &budgeted, populate_standard_transcript);
    assert_inspection(&inspect(&runtime, &budgeted), "22_kobold_text_inspect_budget");
    assert_eq!(runtime.connection(&budgeted).unwrap().connection_test_snapshot().unwrap().budget, None);
}

#[test]
fn a_text_request_bans_the_global_tokens_before_the_presets() {
    let runtime = staged("ban-merge");
    let id = koboldcpp_chat(&runtime, None);
    let patch = settings_patch!(
        global_banned_tokens: Some(vec!["GlobalBan".to_owned()]),
        sampler_overrides: map(json!({"banned_tokens": ["PresetBan", "AnotherBan"]})),
    );
    update(&runtime, &id, &patch);
    let inputs = Inputs::freeze(&live_chat(&runtime, &id), &runtime.config()).unwrap();
    assert_eq!(inputs.samplers["banned_tokens"], json!(["GlobalBan", "PresetBan", "AnotherBan"]));
}

#[test]
fn openrouter_sends_as_its_golden() {
    let runtime = staged("golden-openrouter-baseline");
    let id = test_model_chat(&runtime, Some(SYSTEM_PROMPT), json!({}));
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(encode(&runtime, &id), golden("16_openrouter_chat_baseline_send"));
}

#[test]
fn routing_follows_the_api_shape() {
    let runtime = staged("routing-shape");
    let id = test_model_chat(&runtime, None, json!({}));
    let routing = |values: Value| {
        set_connection(&runtime, &id, values);
        let routing = openrouter::KEY.adapter().assemble_routing(&live_chat(&runtime, &id), &runtime.config());
        Value::Object(routing.unwrap())
    };
    let providers = routing(json!({"model_providers": ["chutes", "atlas-cloud"]}));
    assert_eq!(providers, json!({"only": ["chutes", "atlas-cloud"]}));
    let full = json!({"allow_fallbacks": false, "only": ["chutes", "atlas-cloud"], "quantizations": ["fp8"]});
    assert_eq!(routing(json!({"model_quantizations": ["fp8"], "allow_fallback_providers": false})), full);
    let cleared = routing(json!({"model_providers": [], "model_quantizations": []}));
    assert_eq!(cleared, json!({"allow_fallbacks": false}));
}

#[test]
fn the_context_size_never_reaches_the_openrouter_request() {
    let runtime = staged("budget-request");
    let id = test_model_chat(&runtime, Some("Answer in one sentence."), json!({}));
    add_user_turn(&runtime, &id, "What is the tallest mountain?");
    set_connection(&runtime, &id, json!({"context_size": 32768}));
    let budgeted = freeze(&runtime, &id);
    assert!(budgeted.budget.is_some());
    let patch = settings_patch!(connection_resets: vec!["context_size".to_owned()]);
    update(&runtime, &id, &patch);
    let unbudgeted = freeze(&runtime, &id);
    assert_eq!(unbudgeted.budget, None);
    assert_eq!(encode_request(&budgeted), encode_request(&unbudgeted));
}

#[test]
fn openrouter_sends_a_set_reasoning_effort_and_none_turns_reasoning_off() {
    let runtime = staged("openrouter-reasoning");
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
    let codex = |json: Value| codex::KEY.adapter().parse_error(&json);
    assert_eq!(codex(json!({"error": {"message": "Bad model."}})), "Bad model.");
    assert_eq!(codex(json!({"message": "Not found."})), "Not found.");
    assert_eq!(codex(json!({"detail": "x"})), r#"{"detail":"x"}"#);
}

#[test]
fn a_passing_connection_test_refreshes_the_context_size() {
    let routes = Routes::default();
    let requests = routes.route("127.0.0.1:5001", |path, _| {
        if path.ends_with("true_max_context_length") {
            (200, r#"{"value":13312}"#.to_owned())
        } else {
            (200, "data: [DONE]\n\n".to_owned())
        }
    });
    let runtime = routed("connection-test-passes", &routes);
    let id = koboldcpp_chat(&runtime, Some("Be brief."));
    runtime.test_chat_connection(&id).unwrap();
    let paths: Vec<String> = received(&requests).into_iter().map(|request| request.path).collect();
    assert_eq!(paths, ["/api/extra/generate/stream", "/api/extra/true_max_context_length"]);
    let chat = runtime.open_chat(&id).unwrap();
    let config = runtime.config();
    let size = chat.state.setting(&config, Kind::Connection, "context_size").unwrap();
    assert_eq!(size.value, json!(13312));
}

fn refusal(status: u16, body: &str) -> TransportError {
    TransportError::RequestFailed { message: String::new(), status, body: body.to_owned() }
}

fn recovery(runtime: &Runtime, id: &str, error: &TransportError, snapshot: &Snapshot) -> Recovery {
    let connection = runtime.connection(id).unwrap();
    connection.adapter().recover(&connection, error, snapshot)
}

#[test]
fn each_provider_replans_only_a_refusal_it_reads_as_an_overflow() {
    let runtime = staged("overflow-recognition");
    let chat = |id: String| {
        add_user_turn(&runtime, &id, "Hello there.");
        id
    };
    let openrouter = chat(test_model_chat(&runtime, None, json!({})));
    let auto = chat(test_model_chat(&runtime, None, json!({"model": "openrouter/auto"})));
    let free = chat(test_model_chat(&runtime, None, json!({"model": "openrouter/free"})));
    let koboldcpp = chat(koboldcpp_chat(&runtime, None));
    let codex = chat(codex_chat(&runtime, None, json!({"model": "codex-mini"})));
    let compatible = chat(compatible_chat(&runtime, json!({})));
    let overflow = r#"{"error":{"message":"Maximum context length exceeded."}}"#;
    let cases = [
        (&openrouter, 400, overflow, Recovery::Replan),
        (&openrouter, 503, overflow, Recovery::No),
        (&auto, 400, overflow, Recovery::No),
        (&free, 400, overflow, Recovery::No),
        (&koboldcpp, 400, overflow, Recovery::No),
        (&codex, 400, r#"{"error":{"code":"context_length_exceeded","message":"Too long."}}"#, Recovery::Replan),
        (
            &codex,
            400,
            r#"{"error":{"message":"This model's maximum context length is 400000 tokens."}}"#,
            Recovery::Replan,
        ),
        (&codex, 400, "Context length exceeded", Recovery::Replan),
        (&codex, 400, r#"{"error":{"message":"Bad."}}"#, Recovery::No),
        (&codex, 500, "context_length_exceeded", Recovery::No),
        (
            &compatible,
            400,
            r#"{"error":{"message":"This model's maximum context length is 8192 tokens."}}"#,
            Recovery::Replan,
        ),
        (&compatible, 400, r#"{"error":"The request exceeds the available context size."}"#, Recovery::Replan),
        (&compatible, 413, "Prompt Too Long", Recovery::Replan),
        (&compatible, 401, r#"{"error":{"message":"Invalid API key."}}"#, Recovery::No),
    ];
    for (id, status, body, expected) in cases {
        let snapshot = freeze(&runtime, id);
        let provider = snapshot.inputs.provider;
        assert_eq!(recovery(&runtime, id, &refusal(status, body), &snapshot), expected, "{provider:?} {status} {body}");
    }
    let resent = Snapshot { resent: true, ..freeze(&runtime, &codex) };
    assert_eq!(recovery(&runtime, &codex, &refusal(401, ""), &resent), Recovery::No, "a resent 401 is not retried");
}

fn context_lengths(body: &str) -> Vec<Option<i64>> {
    openrouter::KEY.adapter().decode_model_list(body).into_iter().map(|model| model.context_length).collect()
}

#[test]
fn openrouter_prefers_the_top_providers_window() {
    assert_eq!(context_lengths(&fixture("openrouter/models.json")), [Some(262_144), Some(2_000_000), Some(8192)]);
}

#[test]
fn openrouter_reads_the_selected_models_window_and_llamacpp_lists_its_loaded_model_first() {
    let routes = Routes::default();
    let models = fixture("openrouter/models.json");
    let requests = routes.route("openrouter.ai", move |_, _| (200, models.clone()));
    routes.route("127.0.0.1:8080", |_, _| (200, r#"{"data":[{"id":"first.gguf"}]}"#.to_owned()));
    let runtime = routed("retrieval-openrouter", &routes);
    stage_stub_account(&runtime);
    let size = |connection: Value| {
        let mut connection = map(connection);
        connection.insert("account".to_owned(), json!(STUB_ACCOUNT));
        let id = open_chat(&runtime, openrouter::KEY, Some("Be brief."), Value::Object(connection));
        runtime.connection(&id).unwrap().max_context_size()
    };
    assert_eq!(size(json!({"model": "test/model-1"})), Some(262_144));
    assert_eq!(size(json!({"model": "openrouter/auto"})), Some(2_000_000));
    assert_eq!(size(json!({"model": "test/absent"})), None);
    assert_eq!(size(json!({})), None);
    let paths: Vec<String> = received(&requests).into_iter().map(|request| request.path).collect();
    assert_eq!(paths, ["/api/v1/models"; 3]);
    let id = llamacpp_chat(&runtime, json!({}));
    let models = runtime.connection(&id).unwrap().list_models().unwrap();
    let listed: Vec<(&str, &str)> = models.iter().map(|model| (model.id.as_str(), model.name.as_str())).collect();
    assert_eq!(listed, [("", "Loaded model"), ("first.gguf", "first.gguf")]);
}

fn tokenizer(path: &str, body: &str) -> (u16, String) {
    if path != "/tokenize" {
        return (404, String::new());
    }
    let body = decode(body);
    let count = body["content"].as_str().unwrap().chars().count() + usize::from(body["add_special"] == true);
    (200, json!({"tokens": vec![1; count]}).to_string())
}

#[test]
fn counting_backends_count_each_item_stamp_the_messages_again_when_stale_and_add_special_tokens_only_to_the_prompt() {
    let routes = Routes::default();
    let requests = routes.route("127.0.0.1:5001", character_counter);
    let tokenized = routes.route("127.0.0.1:8080", tokenizer);
    let runtime = routed("counts-koboldcpp", &routes);
    let id = koboldcpp_chat(&runtime, Some("Be brief."));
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
    assert_eq!(stamped.content_tokens, Some(12));
    let counted: Vec<String> = received(&requests).into_iter().map(|request| counted_prompt(&request.body)).collect();
    freeze(&runtime, &id);
    let recounted: Vec<String> = received(&requests).into_iter().map(|request| counted_prompt(&request.body)).collect();
    assert!(counted.contains(&"Hello there.".to_owned()));
    assert_eq!(recounted, [prompt]);
    let model = add_model_turn(&runtime, &id, "A reply.");
    runtime
        .with_chat(&id, |chat| {
            let message = &mut Arc::make_mut(&mut Arc::make_mut(&mut chat.turns)[1]).alternates[0];
            message.content_tokens = Some(7);
            message.content_hash = Some(chat::hash("An old reply."));
        })
        .unwrap();
    freeze(&runtime, &id);
    let chat = runtime.open_chat(&id).unwrap();
    let restamped = chat.find_message(model).unwrap();
    assert_eq!((restamped.content_tokens, restamped.content_hash), (Some(8), Some(chat::hash("A reply."))));
    let id = llamacpp_chat(&runtime, json!({"context_size": 8192}));
    add_user_turn(&runtime, &id, "Hello there.");
    freeze(&runtime, &id);
    let special: Vec<(String, bool)> = (received(&tokenized).into_iter())
        .map(|request| {
            let body = decode(&request.body);
            (body["content"].as_str().unwrap().to_owned(), body["add_special"] == true)
        })
        .collect();
    let asked = ["Be brief.", "Hello there.", "User:\n", "\n\n", prompt].map(|text| (text.to_owned(), text == prompt));
    assert_eq!(special, asked);
}

#[test]
fn the_model_list_drops_unresolvable_aliases() {
    let models = openrouter::KEY.adapter().decode_model_list(&fixture("openrouter/models-tilde-alias.json"));
    let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, ["moonshotai/kimi-k3"]);
}

#[test]
fn openrouter_lists_its_model_providers_by_their_names_or_else_their_slugs() {
    let routes = Routes::default();
    let providers = fixture("openrouter/providers.json");
    routes.route("openrouter.ai", move |_, _| (200, providers.clone()));
    let runtime = routed("listing-model-providers", &routes);
    let config = runtime.config();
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
    let id = koboldcpp_chat(&runtime, None);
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

fn set_samplers(runtime: &Runtime, id: &str, values: Value) {
    let patch = settings_patch!(sampler_overrides: map(values));
    update(runtime, id, &patch);
}

fn inspect(runtime: &Runtime, id: &str) -> ItemizedPrompt {
    runtime.inspect(id, &Generate::Send(String::new())).unwrap().prompt
}

#[test]
fn inspecting_a_send_shows_its_formatted_content_and_changes_nothing() {
    let runtime = staged("inspect-send");
    let values = map(json!({"rows": [{"section": "system_prompt"}], "trim_spaces": true}));
    runtime.save_library_object(Kind::ContextTemplate, Some("Default"), "Default", &values).unwrap();
    let id = koboldcpp_chat(&runtime, Some(SYSTEM_PROMPT));
    populate(&runtime, &id, populate_standard_transcript);
    let contents = || {
        let chat = runtime.open_chat(&id).unwrap();
        (chat.meta(), chat.state, chat.turns, chat.draft)
    };
    let before = contents();
    let inspection = runtime.inspect(&id, &Generate::Send("  And then?  ".to_owned())).unwrap().prompt;
    assert!(inspection.artifact.ends_with("User:\nAnd then?\n\nAssistant:\n"));
    assert_eq!(inspection.items.len(), 6);
    assert_eq!(contents(), before);
    let blank = runtime.inspect(&id, &Generate::Send("   ".to_owned())).unwrap().prompt;
    let empty = inspect(&runtime, &id);
    assert_eq!((blank.artifact, blank.overview, blank.budget), (empty.artifact, empty.overview, empty.budget));
}

#[test]
fn inspecting_a_continue_leaves_the_message_open() {
    let runtime = staged("inspect-continue");
    let id = koboldcpp_chat(&runtime, Some(SYSTEM_PROMPT));
    populate(&runtime, &id, populate_standard_transcript);
    let tail = tail_turn_id(&runtime, &id);
    let inspection = runtime.inspect(&id, &Generate::Continue(tail)).unwrap().prompt;
    assert!(inspection.artifact.ends_with("Its first customer was the sunrise itself."));
}

#[test]
fn the_registry_lists_each_provider_once_with_what_it_needs() {
    let keys: Vec<ProviderKey> = ProviderKey::all().collect();
    let unique: HashSet<ProviderKey> = keys.iter().copied().collect();
    assert_eq!(unique.len(), keys.len());
    for adapter in ADAPTERS {
        let key = adapter.key();
        assert!(!key.label().trim().is_empty(), "{key:?}");
        let provider = adapter.shipped();
        assert_eq!(provider.key, key);
        for protocol in [Protocol::TextCompletions, Protocol::ChatCompletions] {
            if !adapter.supported_samplers(protocol).is_empty() {
                assert!(provider.protocols().contains(&protocol), "{key:?}: no endpoint for its {protocol:?} samplers");
            }
        }
        for &field in adapter.connection_fields() {
            assert!(ConnectionPreset::FIELDS.iter().any(|row| row.key == field && row.shown()), "{key:?}: {field}");
            assert!(!ConnectionPreset::is_universal_field(field), "{key:?}: {field}");
        }
    }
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
fn each_provider_s_headers_carry_its_account_s_key_and_refuse_a_missing_key_login_or_account() {
    let runtime = staged("account-headers");
    stage_account(&runtime, openrouter::KEY, "Personal", "personal-key");
    runtime.add_account(koboldcpp::KEY, "Home").unwrap();
    runtime.add_account(codex::KEY, "Empty").unwrap();
    let headers = |id: &str| {
        let connection = runtime.connection(id).unwrap();
        connection.adapter().headers(&connection)
    };
    let refusal = |id: &str| headers(id).unwrap_err().to_string();
    let bearer = |key: &str| vec![("Authorization".to_owned(), format!("Bearer {key}"))];
    let openrouter = |account: Value| test_model_chat(&runtime, None, json!({"account": account}));
    assert_eq!(headers(&openrouter(json!("Personal"))).unwrap(), bearer("personal-key"));
    assert_eq!(refusal(&openrouter(Value::Null)), "API key is required.");
    assert_eq!(refusal(&openrouter(json!("Gone"))), "OpenRouter has no account named \"Gone\".");
    let koboldcpp = koboldcpp_chat(&runtime, None);
    assert!(headers(&koboldcpp).unwrap().is_empty());
    set_connection(&runtime, &koboldcpp, json!({"account": "Home"}));
    assert!(headers(&koboldcpp).unwrap().is_empty());
    stage_account(&runtime, koboldcpp::KEY, "Home", "home-key");
    assert_eq!(headers(&koboldcpp).unwrap(), bearer("home-key"));
    set_connection(&runtime, &koboldcpp, json!({"account": "Gone"}));
    assert_eq!(refusal(&koboldcpp), "KoboldCPP has no account named \"Gone\".");
    let logged_out = "OpenAI Codex is not logged in; log in from the connection settings' Login row.";
    for account in [Value::Null, json!("Empty")] {
        let error = headers(&codex_chat(&runtime, None, json!({"account": account}))).unwrap_err();
        assert!(matches!(error, RuntimeError::NotLoggedIn(key) if key == codex::KEY));
        assert_eq!(error.to_string(), logged_out);
    }
    let gone = codex_chat(&runtime, None, json!({"account": "Gone"}));
    assert_eq!(refusal(&gone), "OpenAI Codex has no account named \"Gone\".");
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

#[test]
fn codex_sends_its_golden_and_no_instructions_without_a_system_prompt() {
    let runtime = staged("golden-codex-baseline");
    let id = codex_chat(&runtime, Some(SYSTEM_PROMPT), json!({"model": "codex-mini"}));
    populate(&runtime, &id, populate_standard_transcript);
    assert_eq!(encode(&runtime, &id), golden("27_codex_responses_baseline_send"));
    let id = codex_chat(&runtime, None, json!({"model": "codex-mini"}));
    add_user_turn(&runtime, &id, "Hello there.");
    let body = decode(&encode(&runtime, &id));
    assert_eq!(body.get("instructions"), None, "no system message, no instructions");
}

#[test]
fn codex_places_its_two_samplers_and_sends_no_other() {
    let runtime = staged("codex-samplers");
    let id = codex_chat(&runtime, Some("Be brief."), json!({"model": "codex-mini"}));
    add_user_turn(&runtime, &id, "Hello there.");
    let patch = settings_patch!(sampler_overrides: map(json!({
        "reasoning_effort": "high",
        "verbosity": "low",
        "temperature": 0.5,
        "max_tokens": 1,
    })));
    update(&runtime, &id, &patch);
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

const CODEX_MODELS: &str = r#"{"models":[
    {"slug":"gpt-5.3-codex","display_name":"GPT-5.3-Codex","context_window":272000,"visibility":"list"},
    {"id":"gpt-5.2","display_name":"GPT-5.2","max_context_window":400000},
    {"slug":"codex-internal","display_name":"Internal","context_window":1000,"visibility":"hide"},
    {"display_name":"No id"}
]}"#;

#[test]
fn codex_lists_its_visible_models_with_their_windows() {
    let models = codex::KEY.adapter().decode_model_list(CODEX_MODELS);
    let listed: Vec<(&str, &str, Option<i64>)> =
        (models.iter()).map(|model| (model.id.as_str(), model.name.as_str(), model.context_length)).collect();
    assert_eq!(listed, [("gpt-5.3-codex", "GPT 5.3 Codex", Some(272_000)), ("gpt-5.2", "GPT 5.2", Some(400_000)),]);
}

#[test]
fn a_remote_provider_prices_every_item_by_its_byte_classes_and_measures_no_prompt() {
    let runtime = staged("byte-class-plans");
    for id in [
        openrouter_chat(&runtime, "meta-llama/llama-3.1-8b-instruct", Some("Be brief."), json!({})),
        codex_chat(&runtime, Some("Be brief."), json!({"model": "gpt-5.3-codex"})),
        compatible_chat(&runtime, json!({"model": "meta-llama/llama-3.1-8b-instruct"})),
        compatible_chat(&runtime, json!({"model": "meta-llama/llama-3.1-8b", "protocol": "text_completions"})),
    ] {
        add_user_turn(&runtime, &id, "Hello there.");
        let snapshot = freeze(&runtime, &id);
        let shape = (snapshot.inputs.provider, snapshot.inputs.protocol);
        assert!(snapshot.plan.candidates.iter().all(|item| item.estimate.method == Method::ByteClasses), "{shape:?}");
        assert_eq!(snapshot.measured_count, None, "{shape:?}");
    }
}

#[test]
fn openai_compatible_sends_its_golden_and_merges_its_extra_request_fields_last() {
    let runtime = staged("golden-openai-compatible");
    let id = compatible_chat(&runtime, json!({"model": "deepseek-chat"}));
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
fn openai_compatible_reads_each_models_window_under_any_of_its_keys() {
    let models = r#"{"data":[{"id":"a","context_length":4096},{"id":"b","max_model_len":8192},
        {"id":"c","context_window":16384},{"id":"d","max_context_length":32768},{"id":"e"}]}"#;
    let listed: Vec<(String, Option<i64>)> = (openai_compatible::KEY.adapter().decode_model_list(models))
        .into_iter()
        .map(|model| (model.id, model.context_length))
        .collect();
    let windows = [("a", Some(4096)), ("b", Some(8192)), ("c", Some(16384)), ("d", Some(32768)), ("e", None)];
    assert_eq!(listed, windows.map(|(id, window)| (id.to_owned(), window)));
}

#[test]
fn openai_compatible_counts_a_reply_without_usage_by_its_byte_classes() {
    let runtime = staged("openai-compatible-reply-counts");
    let id = compatible_chat(&runtime, json!({"model": "local-model"}));
    add_user_turn(&runtime, &id, "Hello there.");
    let adapter = runtime.connection(&id).unwrap();
    let mut message = reply(&runtime, &id);
    message.content = Arc::new("Hello there, traveler.".into());
    message.reply_mut().reasoning = Arc::new("A greeting.".into());
    message.reply_mut().completion_tokens = 3;
    let count = |text: &str| u32::try_from(estimate_token_weight(measure_token_weight(text)).value.unwrap()).unwrap();
    let streamed = |reported: Option<i64>, streamed_reasoning| {
        let measured_count = reported.map(|count| Estimate::measured(count, Method::TokenCount));
        Snapshot { measured_count, streamed_reasoning, ..freeze(&runtime, &id) }
    };
    finalize(&adapter, &mut message, 0, &streamed(None, true));
    let counted = (count("Hello there, traveler."), count("A greeting."));
    assert_eq!(counts(&message), counted, "a continued reply recounted");
    (message.reply_mut().completion_tokens, message.reply_mut().reasoning_tokens) = (40, 0);
    finalize(&adapter, &mut message, 0, &streamed(Some(100), true));
    assert_eq!(message.reply_mut().completion_tokens, 40 - counted.1, "the counted reasoning taken from the usage");
    (message.reply_mut().reasoning, message.reply_mut().reasoning_tokens) = (Arc::new("".into()), 500);
    finalize(&adapter, &mut message, 500, &streamed(None, false));
    assert_eq!(message.reply_mut().reasoning_tokens, 500, "unseen reasoning keeps its reported count");
    (message.reply_mut().reasoning, message.reply_mut().completion_tokens) = (Arc::new("A greeting.".into()), 40);
    finalize(&adapter, &mut message, 500, &streamed(Some(100), false));
    let kept = counts(&message);
    assert_eq!(kept, (40, 500), "a continuation adding no reasoning keeps its reported count");
    (message.reply_mut().completion_tokens, message.reply_mut().reasoning_tokens) = (50, 1);
    finalize(&adapter, &mut message, 1, &streamed(Some(100), true));
    let recounted = counts(&message);
    assert_eq!(recounted, (50 - (counted.1 - 1), counted.1), "a continuation reasoning again counted out of the usage");
}

#[test]
fn openai_compatible_sends_its_text_golden_with_each_sampler_under_its_shared_names() {
    let runtime = staged("golden-openai-compatible-text");
    let connection = json!({"protocol": "text_completions", "model": "local-model"});
    let id = compatible_chat(&runtime, connection);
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
