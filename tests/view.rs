use std::fs;
use std::path::PathBuf;

use ashyo::chat::{
    Bundle, HumanMessage, Message, Meta, ModelMessage, ParticipantSelection, Participants, Prompt,
    Role, SamplerSelection, Samplers, Selection, SettingsPatch, State, TemplateSelection,
    Timestamp, Turn, messages_to_string,
};
use ashyo::config::{Kind, Protocol, ProviderKey};
use ashyo::context::hash_context_content;
use ashyo::provider::{Model, ModelProvider};
use ashyo::runtime::{Answer, Error, Paths, Runtime, StreamEvent};
use ashyo::transport::{EndpointReport, Status, TransportStatus};
use ashyo::view::{
    ChatQuery, ChatSort, LibraryItem, MessageDeletion, TransportView, TurnView, appearance_fields,
    library_kinds,
};
use serde::Serialize;
use serde_json::{Map, Value, json};

fn config_value() -> Value {
    json!({
        "connection_presets": [
            {"name": "Local", "provider": "koboldcpp", "protocol": "text_completions", "port": 5002},
            {"name": "Router", "provider": "openrouter", "protocol": "chat_completions",
             "model": "m/one", "api_key": "key"}
        ],
        "sampler_presets": {
            "chat_completions": [{"name": "Creative", "temperature": 1.5}],
            "text_completions": [{"name": "Precise", "temperature": 0.5, "top_k": 40}]
        },
        "system_prompts": [{"name": "Neutral", "content": "Be brief."}],
        "context_templates": [{"name": "Story", "chat_start": "---",
                               "rows": [{"section": "character", "prefix": "C: "}]}],
        "instruct_templates": [{"name": "Plain", "user_prefix": "U: ", "include_names": "always"}],
        "personas": [{"name": "Ada", "description": "Me."}],
        "characters": [{"name": "Aria", "description": "Her.",
                        "greetings": ["Hi.", "Hello.", "Hey."]}]
    })
}

fn runtime(name: &str) -> (Paths, Runtime) {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("view")
        .join(name);
    let _ = fs::remove_dir_all(&root);
    let paths = Paths {
        config_file: root.join("config").join("ashyo.json"),
        chats_dir: root.join("chats"),
        shipped_tokenizers_dir: ashyo::tokenizer::shipped_tokenizers_dir(),
    };
    fs::create_dir_all(paths.config_file.parent().unwrap()).unwrap();
    fs::write(&paths.config_file, config_value().to_string()).unwrap();
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    (paths, runtime)
}

fn map(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

fn to_json(value: &impl Serialize) -> Value {
    serde_json::to_value(value).unwrap()
}

fn ts(text: &str) -> Timestamp {
    Timestamp(text.parse().unwrap())
}

/// A chat whose connection is the preset named `preset`.
fn chat(runtime: &Runtime, preset: &str) -> String {
    let id = runtime.create_chat(None);
    let patch = SettingsPatch {
        connection_preset: Some(Some(preset.to_owned())),
        ..Default::default()
    };
    runtime.update_chat_settings(&id, &patch).unwrap();
    id
}

/// The field with `key` in `payload`'s array `array`.
fn field<'a>(payload: &'a Value, array: &str, key: &str) -> &'a Value {
    payload[array]
        .as_array()
        .unwrap()
        .iter()
        .find(|field| field["key"] == key)
        .unwrap_or_else(|| panic!("no field {key} in {array}"))
}

fn field_keys(payload: &Value, array: &str) -> Vec<String> {
    payload[array]
        .as_array()
        .unwrap()
        .iter()
        .map(|field| field["key"].as_str().unwrap().to_owned())
        .collect()
}

fn group_keys(payload: &Value, array: &str) -> Vec<String> {
    payload[array]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| group["keys"].as_array().unwrap())
        .map(|key| key.as_str().unwrap().to_owned())
        .collect()
}

/// A field's keys, besides those of its value.
fn structure_keys(field: &Value, value_keys: &[&str]) -> Vec<String> {
    let mut keys: Vec<String> = field
        .as_object()
        .unwrap()
        .keys()
        .filter(|key| !value_keys.contains(&key.as_str()))
        .cloned()
        .collect();
    keys.sort();
    keys
}

const CHAT_VALUE_KEYS: &[&str] = &[
    "value",
    "inherited_value",
    "override_value",
    "overridden",
    "secret_present",
    "inherited_secret_present",
];

const LIBRARY_VALUE_KEYS: &[&str] = &["value", "secret_present", "display"];

fn library_item(
    runtime: &Runtime,
    kind: Kind,
    name: Option<&str>,
    provider: Option<Option<ProviderKey>>,
) -> Value {
    to_json(&runtime.library_item(kind, name, provider, None).unwrap())
}

// Field encoding.

#[test]
fn connection_fields_agree_between_a_chat_and_the_library() {
    let (_, runtime) = runtime("connection-agreement");
    let id = chat(&runtime, "Router");
    let settings = to_json(&runtime.chat_settings(&id).unwrap());
    let item = library_item(
        &runtime,
        Kind::Connection,
        None,
        Some(Some(ProviderKey::Openrouter)),
    );
    let keys = field_keys(&settings, "connection_fields");
    assert_eq!(keys, field_keys(&item, "connection_fields"));
    for key in &keys {
        assert_eq!(
            structure_keys(field(&settings, "connection_fields", key), CHAT_VALUE_KEYS),
            structure_keys(field(&item, "connection_fields", key), LIBRARY_VALUE_KEYS),
            "{key}"
        );
    }
    assert_eq!(group_keys(&settings, "connection_groups"), keys);
    assert_eq!(
        group_keys(&item, "connection_groups"),
        field_keys(&item, "connection_fields")
    );
}

#[test]
fn model_quantizations_offer_the_vocabulary() {
    let (_, runtime) = runtime("quantizations");
    let id = chat(&runtime, "Router");
    let settings = to_json(&runtime.chat_settings(&id).unwrap());
    let item = library_item(
        &runtime,
        Kind::Connection,
        None,
        Some(Some(ProviderKey::Openrouter)),
    );
    let options = field(&item, "connection_fields", "model_quantizations")["options"]
        .as_array()
        .unwrap();
    assert!(!options.is_empty());
    assert!(
        options
            .iter()
            .all(|option| option["value"] == option["name"])
    );
    assert_eq!(
        &field(&settings, "connection_fields", "model_quantizations")["options"],
        &Value::Array(options.clone())
    );
    assert_eq!(options[0], json!({"value": "int4", "name": "int4"}));
}

#[test]
fn the_port_is_an_integer_field() {
    let (_, runtime) = runtime("integer-flag");
    let item = library_item(&runtime, Kind::Connection, Some("Local"), None);
    let port = field(&item, "connection_fields", "port");
    assert_eq!(port["integer"], true);
    assert_eq!(port["step"], 1);
    assert_eq!(port["min"], 1);
    assert_eq!(port["max"], 65535);
}

#[test]
fn a_connection_without_a_provider_has_no_fields() {
    let (_, runtime) = runtime("no-provider");
    let item = library_item(&runtime, Kind::Connection, Some("Local"), Some(None));
    assert_eq!(item["connection_groups"], json!([]));
    assert_eq!(item["connection_fields"], json!([]));
    assert_eq!(item["connection_provider"], Value::Null);
    assert_eq!(item["connection_protocols"], json!([]));
    let id = runtime.create_chat(None);
    let settings = to_json(&runtime.chat_settings(&id).unwrap());
    assert_eq!(settings["connection_fields"], json!([]));
    assert_eq!(settings["sampler_fields"], json!([]));
    assert_eq!(settings["sampler_groups"], json!([]));
    assert_eq!(settings["sampler_presets"], json!([]));
}

#[test]
fn chat_sampler_fields_are_grouped_and_related() {
    let (_, runtime) = runtime("sampler-structure");
    let id = chat(&runtime, "Local");
    let settings = to_json(&runtime.chat_settings(&id).unwrap());
    assert_eq!(
        group_keys(&settings, "sampler_groups"),
        field_keys(&settings, "sampler_fields")
    );
    let max_tokens = field(&settings, "sampler_fields", "max_tokens");
    assert_eq!(max_tokens["integer"], true);
    assert_eq!(max_tokens["min"], 1);
    assert_eq!(max_tokens["overridden"], false);
    let banned = field(&settings, "sampler_fields", "banned_tokens");
    assert_eq!(banned["related"].as_array().unwrap().len(), 1);
}

#[test]
fn library_sampler_fields_display_their_values() {
    let (_, runtime) = runtime("sampler-library");
    let item = library_item(&runtime, Kind::TextCompletions, None, None);
    assert_eq!(
        group_keys(&item, "sampler_groups"),
        field_keys(&item, "sampler_fields")
    );
    let temperature = field(&item, "sampler_fields", "temperature");
    assert_eq!(temperature["value"], json!(1.0));
    assert_eq!(temperature["display"], "1.0");
}

#[test]
fn a_library_enum_displays_its_option_label() {
    let (_, runtime) = runtime("enum-display");
    let item = library_item(&runtime, Kind::InstructTemplate, Some("Plain"), None);
    let include_names = field(&item, "fields", "include_names");
    let options = include_names["options"].as_array().unwrap();
    let chosen = options
        .iter()
        .find(|option| option["value"] == include_names["value"])
        .unwrap();
    assert!(!options.is_empty());
    assert_eq!(include_names["display"], chosen["label"]);
    assert_eq!(include_names["display"], "Always");
}

#[test]
fn a_context_template_shows_its_rows() {
    let (_, runtime) = runtime("context-rows");
    let item = library_item(&runtime, Kind::ContextTemplate, Some("Story"), None);
    let rows = field(&item, "fields", "rows");
    assert_eq!(rows["display"], "1 of 1 enabled");
    assert_eq!(
        rows["value"],
        json!([{"section": "character", "section_label": "Character", "prefix": "C: ",
                "enabled": true, "locked": false}])
    );
    let shipped = library_item(&runtime, Kind::ContextTemplate, None, None);
    let rows = field(&shipped, "fields", "rows");
    assert_eq!(rows["display"], "6 of 6 enabled");
    let locked: Vec<&Value> = (rows["value"].as_array().unwrap().iter())
        .map(|row| &row["locked"])
        .collect();
    assert_eq!(locked, [false, true, false, false, false, true]);
    let controls: Vec<&Value> = (item["fields"].as_array().unwrap().iter())
        .map(|field| &field["control"])
        .collect();
    assert_eq!(
        controls,
        [
            "context-rows",
            "boolean",
            "enum",
            "text",
            "text",
            "boolean",
            "boolean",
            "boolean",
            "boolean",
            "boolean"
        ]
    );
}

#[test]
fn a_character_shows_its_greetings_as_a_text_list() {
    let (_, runtime) = runtime("greetings");
    let item = library_item(&runtime, Kind::Character, Some("Aria"), None);
    let greetings = field(&item, "fields", "greetings");
    assert_eq!(greetings["control"], "text-list");
    assert_eq!(greetings["entry_label"], "Greeting");
    assert_eq!(greetings["display"], "3 entries");
    assert_eq!(greetings["value"], json!(["Hi.", "Hello.", "Hey."]));
    let examples = field(&item, "fields", "example_messages");
    assert_eq!(examples["display"], "None");
}

#[test]
fn the_library_kinds_name_their_items() {
    assert_eq!(
        to_json(&library_kinds()),
        json!([
            {"key": "connection", "label": "Connection presets",
             "singular": "Connection preset", "sampler": false},
            {"key": "chat_completions", "label": "Sampler presets (chat)",
             "singular": "Sampler preset", "sampler": true},
            {"key": "text_completions", "label": "Sampler presets (text)",
             "singular": "Sampler preset", "sampler": true},
            {"key": "system_prompt", "label": "System prompts", "singular": "System prompt",
             "sampler": false},
            {"key": "context_template", "label": "Context templates",
             "singular": "Context template", "sampler": false},
            {"key": "instruct_template", "label": "Instruct templates",
             "singular": "Instruct template", "sampler": false},
            {"key": "persona", "label": "Personas", "singular": "Persona", "sampler": false},
            {"key": "character", "label": "Characters", "singular": "Character",
             "sampler": false}
        ])
    );
}

#[test]
fn the_appearance_fields_encode_as_pinned() {
    let boolean = |key: &str, label: &str, description: &str| json!({"key": key, "label": label, "description": description, "control": "boolean"});
    let options = |options: &[(&str, &str)]| {
        (options.iter())
            .map(|(value, label)| json!({"value": value, "label": label}))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        to_json(&appearance_fields()),
        json!([
            {"key": "color_scheme", "label": "Theme colors",
             "description": "Choose the color scheme.", "control": "enum",
             "options": options(&[
                 ("blue_graphite", "Blue Graphite"),
                 ("blue_mist", "Blue Mist"),
                 ("rose_graphite", "Rose Graphite"),
                 ("rose_mist", "Rose Mist"),
                 ("violet_graphite", "Violet Graphite"),
                 ("violet_mist", "Violet Mist"),
                 ("graphite", "Graphite"),
                 ("mist", "Mist"),
             ])},
            boolean("show_message_timestamps", "Show message timestamps",
                    "Show the timestamp in each message header."),
            boolean("show_message_indices", "Show message indices",
                    "Show the numeric message index in each message header."),
            boolean("show_message_token_count", "Show message token count",
                    "Show generated token counts when available."),
            boolean("show_message_duration", "Show message duration",
                    "Show generation duration when available."),
            {"key": "message_timing_display", "label": "Message timing",
             "description": "Draw the timing lines under each message header when available.",
             "control": "enum",
             "options": options(&[("hidden", "Hidden"), ("under_header", "Under header")])},
            boolean("render_markdown", "Render markdown",
                    "Enable markdown rendering for message and reasoning text."),
            {"key": "reasoning_display", "label": "Reasoning display",
             "description": "Control the default expansion behavior of reasoning blocks.",
             "control": "enum",
             "options": options(&[
                 ("always_expanded", "Always expanded"),
                 ("always_collapsed", "Always collapsed"),
                 ("last_expanded", "Only last expanded"),
             ])},
            boolean("highlight_dialogue", "Highlight dialogue",
                    "Render dialogue in a distinct color from prose and action text."),
            boolean("highlight_code_syntax", "Code block syntax highlighting",
                    "Enable syntax highlighting for code blocks."),
        ])
    );
}

#[test]
fn every_appearance_field_is_a_ui_preference_with_its_values_as_options() {
    let mut config = ashyo::config::Config::default();
    for field in appearance_fields() {
        let values: Vec<Value> = match field.options {
            [] => vec![json!(true), json!(false)],
            options => options.iter().map(|option| json!(option.value)).collect(),
        };
        for value in values {
            config
                .update_ui(&map(json!({field.key: value.clone()})))
                .unwrap();
            assert_eq!(
                config.to_value()["ui"].get(field.key).unwrap_or(&value),
                &value
            );
        }
    }
}

#[test]
fn an_unknown_library_item_is_refused() {
    let (_, runtime) = runtime("unknown-item");
    let error = runtime
        .library_item(Kind::Persona, Some("Nobody"), None, None)
        .unwrap_err();
    assert_eq!(error.to_string(), "No persona is named \"Nobody\".");
}

// The JSON a frontend relies on.

#[test]
fn a_system_prompt_item_encodes_as_pinned() {
    let (_, runtime) = runtime("system-prompt-item");
    let item = runtime
        .library_item(Kind::SystemPrompt, Some("Neutral"), None, None)
        .unwrap();
    assert!(matches!(item, LibraryItem::Fields(_)));
    assert_eq!(
        to_json(&item),
        json!({
            "name": "Neutral",
            "fields": [{"key": "content", "label": "System prompt", "control": "text-area",
                        "value": "Be brief.", "display": "Be brief."}]
        })
    );
}

#[test]
fn a_library_connection_encodes_as_pinned() {
    let (_, runtime) = runtime("connection-item");
    let item = library_item(&runtime, Kind::Connection, Some("Local"), None);
    assert_eq!(
        item,
        json!({
            "name": "Local",
            "connection_provider": "koboldcpp",
            "connection_provider_label": "KoboldCPP",
            "connection_protocol": "text_completions",
            "connection_protocol_label": "Text Completions",
            "connection_providers": [
                {"value": "koboldcpp", "name": "KoboldCPP"},
                {"value": "openrouter", "name": "OpenRouter"}
            ],
            "connection_protocols": [{"value": "text_completions", "name": "Text Completions"}],
            "connection_groups": [
                {"title": "Endpoint", "compact_size": 8, "keys": ["address", "port"]},
                {"title": "Authentication", "keys": ["api_key"]},
                {"title": "Context", "compact_size": 8,
                 "keys": ["context_size", "context_size_auto_update"]}
            ],
            "connection_fields": [
                {"key": "address", "label": "Address", "control": "text", "nullable": false,
                 "value": "127.0.0.1", "secret_present": false, "display": "127.0.0.1"},
                {"key": "port", "label": "Port", "control": "number", "nullable": true,
                 "integer": true, "min": 1, "max": 65535, "step": 1,
                 "value": 5002, "secret_present": false, "display": "5002"},
                {"key": "api_key", "label": "API key", "control": "secret", "nullable": false,
                 "value": null, "secret_present": false, "display": "No key"},
                {"key": "context_size", "label": "Context size", "control": "number",
                 "nullable": true, "integer": true, "min": 1, "step": 1,
                 "value": null, "secret_present": false, "display": "None"},
                {"key": "context_size_auto_update", "label": "Auto-update on connect",
                 "control": "boolean", "nullable": false,
                 "value": false, "secret_present": false, "display": "No"}
            ]
        })
    );
}

#[test]
fn chat_connection_fields_encode_as_pinned() {
    let (_, runtime) = runtime("chat-connection");
    let id = chat(&runtime, "Router");
    let patch = SettingsPatch {
        connection_overrides: map(json!({"model": "m/two", "api_key": "other"})),
        ..Default::default()
    };
    runtime.update_chat_settings(&id, &patch).unwrap();
    let settings = to_json(&runtime.chat_settings(&id).unwrap());
    assert_eq!(
        group_keys(&settings, "connection_groups"),
        [
            "api_key",
            "model",
            "model_providers",
            "model_quantizations",
            "allow_fallback_providers",
            "context_size",
            "context_size_auto_update"
        ]
    );
    assert_eq!(
        field(&settings, "connection_fields", "api_key"),
        &json!({"key": "api_key", "label": "API key", "control": "secret", "nullable": false,
                "value": null, "inherited_value": null, "override_value": null,
                "overridden": true, "secret_present": true, "inherited_secret_present": true})
    );
    assert_eq!(
        field(&settings, "connection_fields", "model"),
        &json!({"key": "model", "label": "Model", "control": "model-picker", "nullable": false,
                "value": "m/two", "inherited_value": "m/one", "override_value": "m/two",
                "overridden": true, "secret_present": false,
                "inherited_secret_present": false})
    );
}

#[test]
fn chat_sampler_fields_encode_as_pinned() {
    let (_, runtime) = runtime("chat-samplers");
    let id = chat(&runtime, "Local");
    let patch = SettingsPatch {
        sampler_preset: Some(Some("Precise".to_owned())),
        sampler_overrides: map(json!({"temperature": 0.7, "sampler_order": [5, 5, 9, 0]})),
        sampler_hidden_groups: Some(vec!["Mirostat".to_owned()]),
        ..Default::default()
    };
    runtime.update_chat_settings(&id, &patch).unwrap();
    let settings = to_json(&runtime.chat_settings(&id).unwrap());
    assert_eq!(settings["sampler_preset"], "Precise");
    assert_eq!(settings["sampler_presets"], json!(["Precise"]));
    assert_eq!(settings["sampler_hidden_groups"], json!(["Mirostat"]));
    assert_eq!(
        settings["sampler_groups"][0],
        json!({"title": "Output", "compact_size": 9, "keys": ["max_tokens", "seed", "num_beams"]})
    );
    assert_eq!(
        field(&settings, "sampler_fields", "temperature"),
        &json!({"key": "temperature", "label": "Temperature", "short_label": "Temperature",
                "control": "number", "integer": false, "nullable": false,
                "min": 0.0, "max": 2.0, "step": 0.01,
                "value": 0.7, "default_value": 1.0, "override_value": 0.7,
                "overridden": true})
    );
    assert_eq!(
        field(&settings, "sampler_fields", "sampler_order"),
        &json!({"key": "sampler_order", "label": "Sampler order", "short_label": "Order",
                "control": "orderable", "integer": false, "nullable": false,
                "order": ["Top K", "Top A", "Top P", "TFS", "Typical P", "Temperature",
                          "Repetition penalty"],
                "value": [5, 0, 1, 2, 3, 4, 6], "default_value": [6, 0, 1, 3, 4, 2, 5],
                "override_value": [5, 5, 9, 0], "overridden": true})
    );
    assert_eq!(
        field(&settings, "sampler_fields", "banned_tokens"),
        &json!({"key": "banned_tokens", "label": "Banned tokens/strings",
                "short_label": "Banned", "control": "banned-tokens", "integer": false,
                "nullable": false, "value": [], "default_value": [], "override_value": null,
                "overridden": false,
                "related": [{"scope": "samplers.global", "settings_key": "global_banned_tokens",
                             "key": "banned_tokens", "label": "Global bans",
                             "control": "banned-tokens"}]})
    );
}

#[test]
fn chat_settings_list_the_choices() {
    let (_, runtime) = runtime("chat-settings");
    let id = chat(&runtime, "Router");
    let patch = SettingsPatch {
        system_prompt_preset: Some(Some("Neutral".to_owned())),
        system_prompt: Some(Some("Be terse.".to_owned())),
        persona: Some("Ada".to_owned()),
        ..Default::default()
    };
    runtime.update_chat_settings(&id, &patch).unwrap();
    let settings = to_json(&runtime.chat_settings(&id).unwrap());
    let pick = |key: &str| settings[key].clone();
    assert_eq!(pick("connection_preset"), "Router");
    assert_eq!(pick("connection_provider"), "openrouter");
    assert_eq!(pick("connection_protocol"), "chat_completions");
    assert_eq!(pick("prompt_serialized"), false);
    assert_eq!(pick("can_continue"), false);
    assert_eq!(pick("context_template"), "Default");
    assert_eq!(pick("instruct_template"), "Raw role labels");
    assert_eq!(pick("system_prompt_preset"), "Neutral");
    assert_eq!(pick("system_prompt_default"), "Be brief.");
    assert_eq!(pick("system_prompt"), "Be terse.");
    assert_eq!(pick("persona"), "Ada");
    assert_eq!(pick("character"), "Assistant");
    assert_eq!(
        pick("personas"),
        json!([{"name": "Ada", "description": "Me.", "default": false},
               {"name": "User", "description": "A curious human.", "default": true}])
    );
    assert_eq!(
        pick("connection_presets"),
        json!([
            {"name": "Local", "provider": "koboldcpp", "provider_label": "KoboldCPP",
             "protocol": "text_completions", "protocol_label": "Text Completions"},
            {"name": "Router", "provider": "openrouter", "provider_label": "OpenRouter",
             "protocol": "chat_completions", "protocol_label": "Chat Completions"}
        ])
    );
    assert_eq!(
        pick("connection_protocols"),
        json!([{"value": "chat_completions", "name": "Chat Completions"}])
    );
    assert_eq!(
        pick("system_prompts"),
        json!([{"name": "Default", "prompt": ""}, {"name": "Neutral", "prompt": "Be brief."}])
    );
    let story = &settings["context_templates"][1];
    assert_eq!(story["name"], "Story");
    assert_eq!(story["chat_start"], "---");
    assert_eq!(
        story["rows"],
        json!([{"section": "character", "section_label": "Character", "prefix": "C: ",
                "enabled": true, "locked": false}])
    );
    let plain = (settings["instruct_templates"].as_array().unwrap().iter())
        .find(|template| template["name"] == "Plain")
        .unwrap();
    assert_eq!(plain["name"], "Plain");
    assert_eq!(plain["include_names"], "always");
    assert_eq!(
        field(&settings, "context_template_fields", "chat_start"),
        &json!({"key": "chat_start", "label": "Chat start", "control": "text", "text_only": true})
    );
    assert_eq!(
        field(
            &settings,
            "context_template_fields",
            "prompt_post_processing"
        )["options"][1],
        json!({"value": "merge_consecutive", "label": "Merge consecutive"})
    );
    assert_eq!(field_keys(&settings, "instruct_template_fields").len(), 19);
}

#[test]
fn a_text_completions_chat_serializes_its_prompt_and_continues() {
    let (_, runtime) = runtime("text-settings");
    let id = chat(&runtime, "Local");
    let settings = runtime.chat_settings(&id).unwrap();
    assert!(settings.prompt_serialized);
    assert!(settings.can_continue);
    assert_eq!(
        settings.connection_protocol,
        Some(Protocol::TextCompletions)
    );
    assert!(runtime.chat_view(&id).unwrap().can_continue);
}

// Chats and turns.

fn selection() -> Selection {
    Selection {
        preset: None,
        overrides: Map::new(),
    }
}

fn sampler_selection() -> SamplerSelection {
    SamplerSelection {
        preset: None,
        overrides: Map::new(),
        hidden_groups: Vec::new(),
    }
}

fn participant(name: &str) -> ParticipantSelection {
    ParticipantSelection {
        preset: name.to_owned(),
        overrides: Map::new(),
    }
}

fn human(id: &str, content: &str) -> Message {
    Message::Human(HumanMessage {
        id: id.to_owned(),
        role: Role::User,
        participant: "User".to_owned(),
        time_created: ts("2026-08-02T10:01:00.000000Z"),
        time_modified: None,
        content: content.to_owned(),
        content_tokens: Some(2),
        content_hash: Some(hash_context_content(content)),
    })
}

fn model(id: &str, content: &str) -> ModelMessage {
    ModelMessage {
        id: id.to_owned(),
        role: Role::Assistant,
        participant: "Assistant".to_owned(),
        time_created: ts("2026-08-02T10:02:00.000000Z"),
        time_modified: None,
        content: content.to_owned(),
        content_tokens: None,
        content_hash: None,
        provider: Some("KoboldCPP".to_owned()),
        model: Some("tiny".to_owned()),
        reasoning: String::new(),
        completion_tokens: 3,
        reasoning_tokens: 0,
        reasoning_hash: None,
        content_duration: 1.5,
        reasoning_duration: 0.0,
        reply_received_time: Some(ts("2026-08-02T10:02:01.500000Z")),
        finish_reason: Some("stop".to_owned()),
    }
}

fn turn(id: &str, messages: Vec<Message>) -> Turn {
    Turn {
        id: id.to_owned(),
        parent: None,
        label: None,
        enabled: true,
        time_created: ts("2026-08-02T10:01:00.000000Z"),
        time_modified: None,
        active_message: Some(messages.len() - 1),
        alternates: messages,
    }
}

/// The bundle of a chat whose `turns` never branched: each hanging from the one before it, the
/// last the leaf.
fn bundle(id: &str, mut turns: Vec<Turn>) -> Bundle {
    for index in 1..turns.len() {
        turns[index].parent = Some(turns[index - 1].id.clone());
    }
    let leaf = turns.last().map(|turn| turn.id.clone());
    Bundle {
        meta: Meta {
            id: id.to_owned(),
            name: Some("Tea".to_owned()),
            time_created: ts("2026-08-02T10:00:00.000000Z"),
            time_modified: None,
            time_saved: None,
            duration: 0,
            turn_count: turns.len() as u64,
            last_message_excerpt: String::new(),
            persona: "User".to_owned(),
            personas: Vec::new(),
            character: "Assistant".to_owned(),
            characters: Vec::new(),
        },
        state: State {
            connection: selection(),
            samplers: Samplers {
                chat_completions: sampler_selection(),
                text_completions: sampler_selection(),
            },
            prompt: Prompt {
                system_prompt: selection(),
                context_template: TemplateSelection { preset: None },
                instruct_template: TemplateSelection { preset: None },
            },
            participants: Participants {
                persona: participant("User"),
                character: participant("Assistant"),
            },
            leaf,
        },
        turns,
    }
}

fn write(paths: &Paths, bundle: &Bundle) {
    bundle
        .write(&paths.chats_dir.join(&bundle.meta.id))
        .unwrap();
}

#[test]
fn a_chat_encodes_as_pinned() {
    let (paths, runtime) = runtime("chat-view");
    let turns = vec![
        turn("t1", vec![human("m1", "Hello.")]),
        turn(
            "t2",
            vec![
                Message::Model(model("m2", "Hi.")),
                Message::Model(model("m3", "Hey.")),
            ],
        ),
    ];
    write(&paths, &bundle("c1", turns));
    let runtime = {
        drop(runtime);
        Runtime::prepare(paths).unwrap()
    };
    runtime.open_chat("c1").unwrap();
    assert_eq!(
        to_json(&runtime.chat_view("c1").unwrap()),
        json!({
            "id": "c1",
            "name": "Tea",
            "time_created": "2026-08-02T10:00:00.000000Z",
            "time_modified": null,
            "temporary": false,
            "can_continue": false,
            "turns": [
                {"id": "t1", "index": 0, "enabled": true, "active_message": 0,
                 "message_count": 1,
                 "message": {"id": "m1", "role": "user", "participant": "User",
                             "time_created": "2026-08-02T10:01:00.000000Z",
                             "time_modified": null, "content": "Hello.",
                             "content_tokens": 2,
                             "content_hash": hash_context_content("Hello."),
                             "generated": false}},
                {"id": "t2", "index": 1, "enabled": true, "active_message": 1,
                 "message_count": 2,
                 "message": {"id": "m3", "role": "assistant", "participant": "Assistant",
                             "time_created": "2026-08-02T10:02:00.000000Z",
                             "time_modified": null, "content": "Hey.",
                             "content_tokens": null, "content_hash": null, "generated": true,
                             "provider": "KoboldCPP", "model": "tiny", "reasoning": "",
                             "completion_tokens": 3, "reasoning_tokens": 0,
                             "reasoning_hash": null, "content_duration": 1.5,
                             "reasoning_duration": 0.0,
                             "reply_received_time": "2026-08-02T10:02:01.500000Z",
                             "finish_reason": "stop"}}
            ]
        })
    );
    let turn = runtime.turn_view("c1", "t1").unwrap();
    assert_eq!(turn.index, 0);
    assert!(matches!(
        runtime.turn_view("c1", "nope"),
        Err(Error::Chat(ashyo::chat::Error::TurnNotFound))
    ));
}

#[test]
fn the_tree_encodes_every_turn_on_every_branch_and_the_leaf_as_pinned() {
    let (paths, runtime) = runtime("tree-view");
    let mut empty = turn("t0", vec![human("m0", "unused")]);
    empty.alternates.clear();
    empty.active_message = None;
    let turns = vec![
        turn("t1", vec![human("m1", "Hello,\n\n  there.")]),
        turn(
            "t2",
            vec![
                Message::Model(model("m2", "Hi.")),
                Message::Model(model("m3", "Hey.")),
            ],
        ),
        turn("t3", vec![human("m4", "Tell me a story.")]),
    ];
    write(&paths, &bundle("c1", turns));
    let runtime = {
        drop(runtime);
        Runtime::prepare(paths).unwrap()
    };
    runtime.open_chat("c1").unwrap();
    runtime.switch_leaf("c1", Some("t1")).unwrap();
    runtime
        .with_chat("c1", |chat| {
            chat.register_turn(turn("x1", vec![human("m5", "Something else.")]));
            chat.register_turn(empty);
        })
        .unwrap();
    runtime.label_turn("c1", "t2", "first reply").unwrap();
    let fork = runtime.fork_chat("c1", "x1").unwrap();
    runtime.label_turn(&fork, "x1", "the other way").unwrap();
    assert_eq!(
        to_json(&runtime.tree_view("c1").unwrap()),
        json!({
            "turns": [
                {"id": "t1", "parent": null, "role": "user", "participant": "User",
                 "content": "Hello, there.", "label": null},
                {"id": "t2", "parent": "t1", "role": "assistant", "participant": "Assistant",
                 "content": "Hey.", "label": "first reply"},
                {"id": "t3", "parent": "t2", "role": "user", "participant": "User",
                 "content": "Tell me a story.", "label": null},
                {"id": "x1", "parent": "t1", "role": "user", "participant": "User",
                 "content": "Something else.", "label": null},
                {"id": "t0", "parent": "x1", "role": null, "participant": null,
                 "content": "", "label": null}
            ],
            "leaf": "t0"
        })
    );
    assert_eq!(
        to_json(&runtime.tree_view(&fork).unwrap()),
        json!({
            "turns": [
                {"id": "t1", "parent": null, "role": "user", "participant": "User",
                 "content": "Hello, there.", "label": null},
                {"id": "x1", "parent": "t1", "role": "user", "participant": "User",
                 "content": "Something else.", "label": "the other way"}
            ],
            "leaf": "x1"
        })
    );
    assert!(matches!(
        runtime.tree_view("nope"),
        Err(Error::ChatNotLoaded)
    ));
}

#[test]
fn the_temporary_chat_is_marked() {
    let (_, runtime) = runtime("temporary");
    let id = runtime.create_temporary_chat(None);
    let view = runtime.chat_view(&id).unwrap();
    assert!(view.temporary);
    assert!(view.turns.is_empty());
    assert!(matches!(
        runtime.chat_view("nope"),
        Err(Error::ChatNotLoaded)
    ));
}

#[test]
fn the_frontend_view_hides_stale_counts() {
    let (paths, runtime) = runtime("stale-counts");
    let mut message = model("m2", "A reply.");
    message.completion_tokens = 7;
    message.reasoning = "Thinking.".to_owned();
    message.reasoning_tokens = 3;
    let turns = vec![
        turn("t1", vec![human("m1", "Hello.")]),
        turn("t2", vec![Message::Model(message)]),
    ];
    write(&paths, &bundle("c1", turns));
    drop(runtime);
    let runtime = Runtime::prepare(paths).unwrap();
    runtime.open_chat("c1").unwrap();
    let tokens = || {
        let model = runtime
            .turn_view("c1", "t2")
            .unwrap()
            .message
            .unwrap()
            .model
            .unwrap();
        (model.completion_tokens, model.reasoning_tokens)
    };
    assert_eq!(tokens(), (Some(7), Some(3)));
    let stamp = |chat: &mut ashyo::chat::Chat| {
        let Message::Model(message) = &mut chat.turns[1].alternates[0] else {
            unreachable!()
        };
        message.content_hash = Some(hash_context_content("A reply."));
        message.reasoning_hash = Some(hash_context_content("Thinking."));
    };
    runtime.with_chat("c1", stamp).unwrap();
    assert_eq!(tokens(), (Some(7), Some(3)));
    runtime
        .edit_message("c1", "m2", "An edited reply.")
        .unwrap();
    assert_eq!(tokens(), (None, Some(3)));
    let edit_reasoning = |chat: &mut ashyo::chat::Chat| {
        chat.change_message("m2", |message| {
            let Message::Model(message) = message else {
                unreachable!()
            };
            message.edit_reasoning("Edited thinking.".to_owned());
        })
    };
    runtime.with_chat("c1", edit_reasoning).unwrap().unwrap();
    assert_eq!(tokens(), (None, None));
    let content = runtime.turn_view("c1", "t2").unwrap().message.unwrap();
    assert_eq!(content.content_tokens, None);
    let chat = runtime.open_chat("c1").unwrap();
    let record = messages_to_string(&chat.turns);
    let line: Value = serde_json::from_str(record.lines().nth(1).unwrap()).unwrap();
    assert_eq!(line["alternates"][0]["completion_tokens"], 7);
    assert_eq!(line["alternates"][0]["reasoning_tokens"], 3);
}

#[test]
fn a_human_message_hides_its_edited_content_count() {
    let (paths, runtime) = runtime("stale-human");
    write(
        &paths,
        &bundle("c1", vec![turn("t1", vec![human("m1", "Hello.")])]),
    );
    drop(runtime);
    let runtime = Runtime::prepare(paths).unwrap();
    runtime.open_chat("c1").unwrap();
    let count = || {
        let turn: TurnView = runtime.turn_view("c1", "t1").unwrap();
        turn.message.unwrap().content_tokens
    };
    assert_eq!(count(), Some(2));
    runtime.edit_message("c1", "m1", "Goodbye.").unwrap();
    assert_eq!(count(), None);
}

// The chat list.

fn listed(runtime: &Runtime, query: &ChatQuery) -> Vec<String> {
    let list = runtime.list_chats(query);
    list.items
        .unwrap_or_default()
        .iter()
        .map(|entry| entry.meta.id.clone())
        .collect()
}

fn query(sort_by: ChatSort, ascending: bool, text: &str) -> ChatQuery {
    ChatQuery {
        page: 1,
        page_size: 20,
        sort_by,
        ascending,
        query: text.to_owned(),
    }
}

#[test]
fn the_chat_list_filters_sorts_and_pages() {
    let (paths, runtime) = runtime("chat-list");
    drop(runtime);
    let mut first = bundle("a", Vec::new());
    first.meta.name = Some("Tea party".to_owned());
    first.meta.turn_count = 3;
    first.meta.time_modified = Some(ts("2026-08-05T10:00:00.000000Z"));
    let mut second = bundle("b", Vec::new());
    second.meta.name = None;
    second.meta.turn_count = 1;
    second.meta.characters = vec!["Nyx".to_owned()];
    let mut third = bundle("c", Vec::new());
    third.meta.name = Some("Coffee".to_owned());
    third.meta.turn_count = 2;
    third.meta.time_created = ts("2026-08-03T10:00:00.000000Z");
    third.meta.last_message_excerpt = "Tea time.".to_owned();
    for bundle in [&first, &second, &third] {
        write(&paths, bundle);
    }
    let runtime = Runtime::prepare(paths).unwrap();
    assert_eq!(
        listed(&runtime, &query(ChatSort::TimeModified, false, "")),
        ["a", "c", "b"]
    );
    assert_eq!(
        listed(&runtime, &query(ChatSort::TurnCount, true, "")),
        ["b", "c", "a"]
    );
    assert_eq!(
        listed(&runtime, &query(ChatSort::DisplayName, true, "")),
        ["c", "a", "b"]
    );
    assert_eq!(
        listed(&runtime, &query(ChatSort::TurnCount, false, "  tEA ")),
        ["a", "c"]
    );
    assert_eq!(
        listed(&runtime, &query(ChatSort::TurnCount, false, "nyx")),
        ["b"]
    );
    let page = ChatQuery {
        page: 2,
        page_size: 2,
        ..query(ChatSort::TurnCount, false, "")
    };
    let list = runtime.list_chats(&page);
    assert_eq!(list.total, 3);
    assert_eq!(listed(&runtime, &page), ["b"]);
    let past = ChatQuery { page: 3, ..page };
    let list = runtime.list_chats(&past);
    assert_eq!((list.items, list.total), (None, 3));
}

#[test]
fn a_chat_list_entry_encodes_as_pinned() {
    let (paths, runtime) = runtime("chat-list-entry");
    drop(runtime);
    write(&paths, &bundle("a", Vec::new()));
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    let list = to_json(&runtime.list_chats(&query(ChatSort::FileSize, false, "")));
    let entry = &list["items"][0];
    let size = entry["file_size"].as_u64().unwrap();
    assert!(size > 0);
    assert_eq!(
        list,
        json!({
            "items": [{
                "id": "a", "name": "Tea", "time_created": "2026-08-02T10:00:00.000000Z",
                "time_modified": null, "time_saved": null, "duration": 0, "turn_count": 0,
                "last_message_excerpt": "", "persona": "User", "personas": [],
                "character": "Assistant", "characters": [], "display_name": "Tea",
                "file_path": paths.chats_dir.join("a"), "file_size": size
            }],
            "total": 1
        })
    );
    let request: ChatQuery = serde_json::from_value(json!({
        "page": 1, "page_size": 20, "sort_by": "time_modified", "ascending": false, "query": ""
    }))
    .unwrap();
    assert_eq!(request, query(ChatSort::TimeModified, false, ""));
}

// Transport and stream events.

fn report(label: &str, status: Status) -> EndpointReport {
    EndpointReport {
        label: label.to_owned(),
        status,
        cause: None,
        cause_message: None,
        attempt: 0,
        probe_started_at: None,
        next_probe_at: None,
        last_connected_at: None,
        last_activity_at: Some(900),
    }
}

#[test]
fn the_transport_view_encodes_as_pinned() {
    let status = TransportStatus {
        now: 1000,
        endpoints: vec![
            EndpointReport {
                last_connected_at: Some(990),
                ..report("a:1", Status::Connected)
            },
            EndpointReport {
                probe_started_at: Some(995),
                ..report("b:2", Status::Probing)
            },
            EndpointReport {
                cause_message: Some("refused".to_owned()),
                attempt: 2,
                next_probe_at: Some(3000),
                ..report("c:3", Status::Refused)
            },
            EndpointReport {
                next_probe_at: Some(2000),
                ..report("d:4", Status::NoAnswer)
            },
            report("e:5", Status::Unverified),
            report("f:6", Status::Connected),
        ],
    };
    let detail = |label: &str,
                  status: &str,
                  status_label: &str,
                  template: Value,
                  anchor: Value,
                  direction: Value| {
        json!({"label": label, "status": status, "status_label": status_label, "cause": null,
               "attempt": 0, "detail_template": template, "detail_anchor": anchor,
               "detail_direction": direction, "last_activity_at": 900})
    };
    let mut refused = detail(
        "c:3",
        "refused",
        "Refused",
        json!("next check in {seconds}s"),
        json!(3000),
        json!("until"),
    );
    refused["cause"] = json!("refused");
    refused["attempt"] = json!(2);
    assert_eq!(
        to_json(&TransportView::from(&status)),
        json!({
            "now": 1000,
            "endpoints": [
                detail("a:1", "connected", "Connected", json!("verified {seconds}s ago"),
                       json!(990), json!("since")),
                detail("b:2", "probing", "Checking", json!("waiting {seconds}s for an answer"),
                       json!(995), json!("since")),
                refused,
                detail("d:4", "no_answer", "No answer", json!("next check in {seconds}s"),
                       json!(2000), json!("until")),
                detail("e:5", "unverified", "Not connected", Value::Null, Value::Null,
                       Value::Null),
                detail("f:6", "connected", "Connected", Value::Null, Value::Null, Value::Null)
            ]
        })
    );
    let (_, runtime) = runtime("transport-view");
    assert_eq!(runtime.transport_view().endpoints, Vec::new());
}

#[test]
fn stream_events_encode_as_pinned() {
    let delta = StreamEvent::Delta {
        chat_id: "c1".to_owned(),
        turn_id: "t1".to_owned(),
        content: "Hi".to_owned(),
        reasoning: String::new(),
        content_duration: 0.5,
        reasoning_duration: 0.0,
        reply_received_time: None,
    };
    assert_eq!(
        to_json(&delta),
        json!({"event": "delta", "chat_id": "c1", "turn_id": "t1", "content": "Hi",
               "reasoning": "", "content_duration": 0.5, "reasoning_duration": 0.0,
               "reply_received_time": null})
    );
    let turn = TurnView {
        id: "t1".to_owned(),
        index: 2,
        enabled: true,
        active_message: None,
        message_count: 0,
        message: None,
    };
    let fields = json!({"id": "t1", "index": 2, "enabled": true, "active_message": null,
                        "message_count": 0});
    let with_turn = |event: &str| {
        let mut expected = json!({"event": event, "chat_id": "c1"});
        expected
            .as_object_mut()
            .unwrap()
            .extend(map(fields.clone()));
        expected
    };
    let chat_id = || "c1".to_owned();
    let events = [
        (
            "start",
            StreamEvent::Start {
                chat_id: chat_id(),
                turn: turn.clone(),
            },
        ),
        (
            "append",
            StreamEvent::Append {
                chat_id: chat_id(),
                turn: turn.clone(),
            },
        ),
        (
            "update",
            StreamEvent::Update {
                chat_id: chat_id(),
                turn: turn.clone(),
            },
        ),
        (
            "finished",
            StreamEvent::Finished {
                chat_id: chat_id(),
                turn: turn.clone(),
            },
        ),
        (
            "stopped",
            StreamEvent::Stopped {
                chat_id: chat_id(),
                turn: turn.clone(),
            },
        ),
        (
            "discarded",
            StreamEvent::Discarded {
                chat_id: chat_id(),
                turn: Some(turn.clone()),
            },
        ),
    ];
    for (name, event) in events {
        assert_eq!(to_json(&event), with_turn(name));
    }
    let discarded = StreamEvent::Discarded {
        chat_id: chat_id(),
        turn: None,
    };
    assert_eq!(
        to_json(&discarded),
        json!({"event": "discarded", "chat_id": "c1"})
    );
    let failed = StreamEvent::Failed {
        chat_id: "c1".to_owned(),
        error: Error::ChatNotLoaded,
    };
    assert_eq!(
        to_json(&failed),
        json!({"event": "failed", "chat_id": "c1", "message": "Error: Chat not loaded."})
    );
}

#[test]
fn provider_request_events_encode_as_pinned() {
    let model = Model {
        id: "test/model-1".to_owned(),
        name: "Model One".to_owned(),
        context_length: Some(8192),
    };
    let answers = [
        (
            Answer::Models(vec![model]),
            json!({"models": [{"id": "test/model-1", "name": "Model One",
                               "context_length": 8192}]}),
        ),
        (
            Answer::ModelProviders(vec![ModelProvider {
                id: "chutes".to_owned(),
                name: "Chutes".to_owned(),
            }]),
            json!({"model_providers": [{"id": "chutes", "name": "Chutes"}]}),
        ),
        (Answer::ConnectionTested, json!("connection_tested")),
    ];
    for (answer, expected) in answers {
        assert_eq!(
            to_json(&StreamEvent::Answered { request: 3, answer }),
            json!({"event": "answered", "request": 3, "answer": expected})
        );
    }
    let refused = StreamEvent::Refused {
        request: 3,
        error: Error::ChatNotLoaded,
    };
    assert_eq!(
        to_json(&refused),
        json!({"event": "refused", "request": 3, "message": "Error: Chat not loaded."})
    );
    let refreshed = StreamEvent::Refreshed {
        chat_id: "c1".to_owned(),
    };
    assert_eq!(
        to_json(&refreshed),
        json!({"event": "refreshed", "chat_id": "c1"})
    );
    let failed = StreamEvent::RefreshFailed {
        chat_id: "c1".to_owned(),
        error: Error::ChatNotLoaded,
    };
    assert_eq!(
        to_json(&failed),
        json!({"event": "refresh_failed", "chat_id": "c1", "message": "Error: Chat not loaded."})
    );
}

#[test]
fn a_message_deletion_encodes_as_pinned() {
    let turn = TurnView {
        id: "t1".to_owned(),
        index: 0,
        enabled: true,
        active_message: None,
        message_count: 0,
        message: None,
    };
    let kept = MessageDeletion {
        id: "t1".to_owned(),
        deleted: false,
        turn: Some(turn),
    };
    assert_eq!(
        to_json(&kept),
        json!({"id": "t1", "deleted": false, "turn": {"id": "t1", "index": 0, "enabled": true,
               "active_message": null, "message_count": 0}})
    );
    let gone = MessageDeletion {
        id: "t1".to_owned(),
        deleted: true,
        turn: None,
    };
    assert_eq!(to_json(&gone), json!({"id": "t1", "deleted": true}));
}

#[test]
fn model_lists_encode_as_pinned() {
    let model = ashyo::provider::Model {
        id: "m/one".to_owned(),
        name: "One".to_owned(),
        context_length: Some(4096),
    };
    assert_eq!(
        to_json(&model),
        json!({"id": "m/one", "name": "One", "context_length": 4096})
    );
    let provider = ashyo::provider::ModelProvider {
        id: "chutes".to_owned(),
        name: "Chutes".to_owned(),
    };
    assert_eq!(
        to_json(&provider),
        json!({"id": "chutes", "name": "Chutes"})
    );
}

#[test]
fn every_spec_field_is_a_field_of_its_kind() {
    let (_, runtime) = runtime("spec-keys");
    let config = runtime.config();
    for kind in library_kinds().into_iter().map(|kind| kind.key) {
        let known = config.current_fields(kind, None).unwrap();
        let providers = match kind {
            Kind::Connection => vec![
                Some(Some(ProviderKey::Koboldcpp)),
                Some(Some(ProviderKey::Openrouter)),
            ],
            _ => vec![None],
        };
        for provider in providers {
            let item = library_item(&runtime, kind, None, provider);
            let array = ["connection_fields", "sampler_fields", "fields"]
                .into_iter()
                .find(|array| item.get(array).is_some())
                .unwrap();
            let keys = field_keys(&item, array);
            assert!(!keys.is_empty(), "{kind:?}");
            for key in keys {
                assert!(known.contains_key(&key), "{kind:?} {key}");
            }
        }
    }
}

#[test]
fn a_chat_shows_the_connection_fields_its_provider_takes() {
    let (_, runtime) = runtime("gating");
    let local = to_json(&runtime.chat_settings(&chat(&runtime, "Local")).unwrap());
    assert_eq!(
        field_keys(&local, "connection_fields"),
        [
            "address",
            "port",
            "api_key",
            "context_size",
            "context_size_auto_update"
        ]
    );
    let auto_update = field(&local, "connection_fields", "context_size_auto_update");
    assert_eq!(auto_update["control"], "boolean");
    assert_eq!(auto_update["label"], "Auto-update on connect");
    assert_eq!(auto_update["value"], false);
    let router = to_json(&runtime.chat_settings(&chat(&runtime, "Router")).unwrap());
    let keys = field_keys(&router, "connection_fields");
    assert!(!keys.contains(&"address".to_owned()));
    assert!(keys.contains(&"model".to_owned()));
    let quantizations = field(&router, "connection_fields", "model_quantizations");
    assert_eq!(quantizations["control"], "multi-select");
    let values: Vec<&Value> = (quantizations["options"].as_array().unwrap().iter())
        .map(|option| &option["value"])
        .collect();
    assert_eq!(
        values,
        [
            "int4", "int8", "fp4", "mxfp4", "nvfp4", "fp6", "fp8", "mxfp8", "fp16", "bf16", "fp32",
            "unknown"
        ]
    );
    let providers = field(&router, "connection_fields", "model_providers");
    assert_eq!(providers["control"], "model-provider-picker");
    assert_eq!(providers.get("options"), None);
    assert_eq!(
        field(&router, "connection_fields", "allow_fallback_providers")["value"],
        true
    );
}

#[test]
fn a_saved_routing_preset_shows_its_routing() {
    let (_, runtime) = runtime("routing-preset");
    let values = map(json!({
        "provider": "openrouter",
        "protocol": "chat_completions",
        "model_providers": ["chutes"],
        "allow_fallback_providers": false
    }));
    let name = runtime
        .save_library_object(Kind::Connection, None, "Routing preset", &values)
        .unwrap();
    let item = library_item(&runtime, Kind::Connection, Some(&name), None);
    let providers = field(&item, "connection_fields", "model_providers");
    assert_eq!(providers["value"], json!(["chutes"]));
    assert_eq!(providers["display"], "chutes");
    let titles: Vec<&Value> = (item["connection_groups"].as_array().unwrap().iter())
        .map(|group| &group["title"])
        .collect();
    assert!(titles.contains(&&json!("Routing")));
}

#[test]
fn context_template_fields_mark_their_protocol() {
    let (_, runtime) = runtime("template-fields");
    let settings = to_json(&runtime.chat_settings(&runtime.create_chat(None)).unwrap());
    let marked = |marker: &str| -> Vec<String> {
        (settings["context_template_fields"]
            .as_array()
            .unwrap()
            .iter())
        .filter(|field| field.get(marker) == Some(&json!(true)))
        .map(|field| field["key"].as_str().unwrap().to_owned())
        .collect()
    };
    assert_eq!(
        marked("text_only"),
        [
            "example_separator",
            "chat_start",
            "separators_as_stop_strings",
            "names_as_stop_strings"
        ]
    );
    assert_eq!(
        marked("chat_only"),
        ["squash_system_messages", "prompt_post_processing"]
    );
    let shipped = &settings["context_templates"][0];
    assert_eq!(shipped["name"], "Default");
    assert_eq!(shipped["example_separator"], "");
    let rows = shipped["rows"].as_array().unwrap();
    let column = |key: &str| -> Vec<Value> { rows.iter().map(|row| row[key].clone()).collect() };
    assert_eq!(
        column("section"),
        [
            "system_prompt",
            "lore_early",
            "persona",
            "character",
            "scenario",
            "lore_late"
        ]
    );
    assert_eq!(
        column("section_label"),
        [
            "System prompt",
            "Lore (early)",
            "Persona",
            "Character",
            "Scenario",
            "Lore (late)"
        ]
    );
    assert_eq!(column("locked"), [false, true, false, false, false, true]);
    assert_eq!(column("enabled"), [true; 6]);
}
