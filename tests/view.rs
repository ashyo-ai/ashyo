use ashyo::chat::{Bundle, HumanMessage, Message, Meta, ModelMessage, Role, State, Turn, messages_to_string};
use ashyo::config::{ContextSection, Kind, Protocol, ProviderKey};
use ashyo::context::hash_context_content;
use ashyo::provider::{koboldcpp, openrouter};
use ashyo::runtime::{Error, Paths, Runtime};
use ashyo::settings_patch;
use ashyo::transport::{EndpointReport, Status, TransportStatus};
use ashyo::view::{
    ChatQuery, ChatSort, ConnectionField, ConnectionPresetOption, ContextRowView, Control, CredentialRow, Direction,
    EntryAction, Group, ItemValue, LabeledOption, LibraryConnection, LibraryField, LibraryFields, LibraryItem,
    LibrarySamplers, ListEntry, ModelView, NamedOption, Number, ParticipantOption, Related, SamplerField,
    SystemPromptOption, TransportView, TurnView, appearance_fields, display, library_kinds,
};
use serde_json::{Value, json};

use crate::bundle;
use crate::json;
use crate::scratch;

use bundle::{participants_state, ts, write};
use json::map;

fn config_value() -> Value {
    json!({
        "connection_presets": [
            {"name": "Local", "provider": "koboldcpp", "protocol": "text_completions", "port": 5002},
            {"name": "Router", "provider": "openrouter", "protocol": "chat_completions",
             "model": "m/one", "account": "Personal"}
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
                        "greetings": ["Hi.", {"text": "Hello.", "enabled": false}]}]
    })
}

fn runtime(name: &str) -> (Paths, Runtime) {
    scratch::seeded(name, &config_value().to_string())
}

fn chat(runtime: &Runtime, preset: &str) -> String {
    let id = runtime.create_chat(None);
    let patch = settings_patch!(connection_preset: Some(Some(preset.to_owned())));
    runtime.update_chat_settings(&id, &patch).unwrap();
    id
}

trait Keyed {
    fn key(&self) -> &str;
}

impl<V> Keyed for ConnectionField<V> {
    fn key(&self) -> &str {
        self.key
    }
}

impl<V> Keyed for SamplerField<V> {
    fn key(&self) -> &str {
        self.key
    }
}

impl<V> Keyed for LibraryField<V> {
    fn key(&self) -> &str {
        self.key
    }
}

fn keys<F: Keyed>(fields: &[F]) -> Vec<&str> {
    fields.iter().map(Keyed::key).collect()
}

fn find<'a, F: Keyed>(fields: &'a [F], key: &str) -> &'a F {
    fields.iter().find(|field| field.key() == key).unwrap_or_else(|| panic!("no field {key}"))
}

fn group_keys(groups: &[Group]) -> Vec<&str> {
    groups.iter().flat_map(|group| group.keys.iter().copied()).collect()
}

fn connection_item(runtime: &Runtime, name: Option<&str>, provider: Option<Option<ProviderKey>>) -> LibraryConnection {
    match runtime.library_item(Kind::Connection, name, provider, None).unwrap() {
        LibraryItem::Connection(item) => item,
        other => panic!("not a connection: {other:?}"),
    }
}

fn samplers_item(runtime: &Runtime, kind: Kind) -> LibrarySamplers {
    match runtime.library_item(kind, None, None, None).unwrap() {
        LibraryItem::Samplers(item) => item,
        other => panic!("not a sampler preset: {other:?}"),
    }
}

fn fields_item(runtime: &Runtime, kind: Kind, name: Option<&str>) -> LibraryFields {
    match runtime.library_item(kind, name, None, None).unwrap() {
        LibraryItem::Fields(item) => item,
        other => panic!("not a fields item: {other:?}"),
    }
}

#[test]
fn connection_fields_agree_between_a_chat_and_the_library() {
    let (_, runtime) = runtime("connection-agreement");
    let id = chat(&runtime, "Router");
    let settings = runtime.chat_settings(&id).unwrap();
    let item = connection_item(&runtime, None, Some(Some(openrouter::KEY)));
    let chat_keys = keys(&settings.connection.connection_fields);
    assert_eq!(chat_keys, keys(&item.fields.connection_fields));
    assert_eq!(group_keys(&settings.connection.connection_groups), chat_keys);
    assert_eq!(group_keys(&item.fields.connection_groups), chat_keys);
}

#[test]
fn model_quantizations_offer_the_vocabulary() {
    let (_, runtime) = runtime("quantizations");
    let id = chat(&runtime, "Router");
    let settings = runtime.chat_settings(&id).unwrap();
    let item = connection_item(&runtime, None, Some(Some(openrouter::KEY)));
    let options = &find(&item.fields.connection_fields, "model_quantizations").options;
    assert!(!options.is_empty());
    assert!(options.iter().all(|option| option.value == option.name));
    assert_eq!(&find(&settings.connection.connection_fields, "model_quantizations").options, options);
    assert_eq!(options[0], NamedOption { value: "int4", name: "int4" });
}

#[test]
fn the_port_is_an_integer_field() {
    let (_, runtime) = runtime("integer-flag");
    let item = connection_item(&runtime, Some("Local"), None);
    let port = find(&item.fields.connection_fields, "port");
    assert!(port.integer);
    assert_eq!(
        (port.min, port.max, port.step),
        (Some(Number::Integer(1)), Some(Number::Integer(65535)), Some(Number::Integer(1)))
    );
}

#[test]
fn a_connection_without_a_provider_has_no_fields() {
    let (_, runtime) = runtime("no-provider");
    let item = connection_item(&runtime, Some("Local"), Some(None));
    assert!(item.fields.connection_groups.is_empty());
    assert!(item.fields.connection_fields.is_empty());
    assert_eq!(item.connection_provider, None);
    assert!(item.connection_protocols.is_empty());
    let id = runtime.create_chat(None);
    let settings = runtime.chat_settings(&id).unwrap();
    assert!(settings.connection.connection_fields.is_empty());
    assert!(settings.samplers.sampler_fields.is_empty());
    assert!(settings.samplers.sampler_groups.is_empty());
    assert!(settings.sampler_presets.is_empty());
}

#[test]
fn chat_sampler_fields_are_grouped_and_related() {
    let (_, runtime) = runtime("sampler-structure");
    let id = chat(&runtime, "Local");
    let settings = runtime.chat_settings(&id).unwrap();
    let fields = &settings.samplers.sampler_fields;
    assert_eq!(group_keys(&settings.samplers.sampler_groups), keys(fields));
    let max_tokens = find(fields, "max_tokens");
    assert!(max_tokens.integer);
    assert_eq!(max_tokens.min, Some(Number::Integer(1)));
    assert!(!max_tokens.value.overridden);
    assert_eq!(find(fields, "banned_tokens").value.related.len(), 1);
}

#[test]
fn library_sampler_fields_display_their_values() {
    let (_, runtime) = runtime("sampler-library");
    let item = samplers_item(&runtime, Kind::TextCompletions);
    assert_eq!(group_keys(&item.fields.sampler_groups), keys(&item.fields.sampler_fields));
    let temperature = find(&item.fields.sampler_fields, "temperature");
    assert_eq!(temperature.value.value, json!(1.0));
    assert_eq!(temperature.value.display, "1.0");
}

#[test]
fn display_is_the_one_text_of_a_value_for_every_control() {
    use Control::*;
    let names = [LabeledOption { value: "always", label: "Always" }];
    let order = ["Top K", "Top A", "Temperature"];
    let rows = json!([{"section": "persona", "enabled": true}, {"section": "character", "enabled": false}]);
    let cases: [(Control, Value, &str); 29] = [
        (Enum, json!("always"), "Always"),
        (Enum, json!("never"), "never"),
        (Boolean, json!(false), "[ ]"),
        (Boolean, json!(true), "[x]"),
        (Secret, json!(" "), "No key"),
        (Secret, json!("sk-1"), "Saved key"),
        (TextList, json!([]), "None"),
        (TextList, json!(["Hi."]), "1 entry"),
        (TextList, json!(["Hi.", "Hey."]), "2 entries"),
        (CheckboxList, rows, "1 of 2 enabled"),
        (Orderable, json!([2, 0, 1]), "Temperature > Top K > Top A"),
        (ModelProviderPicker, json!([]), "Any provider"),
        (ModelProviderPicker, Value::Null, "Any provider"),
        (ModelProviderPicker, json!(["cerebras", "stepfun"]), "cerebras, stepfun"),
        (MultiSelect, json!(["fp8", "bf16"]), "fp8, bf16"),
        (BannedTokens, json!(["one", "two"]), "one, two"),
        (BannedTokens, json!([]), "None"),
        (TextArea, json!("Line one.\nLine \"two\"."), "Line one.\nLine \"two\"."),
        (TextArea, json!(""), "None"),
        (Text, json!("\n\"User\": "), "\n\"User\": "),
        (MultiSelect, json!(["a \"b\"", "c"]), "a \"b\", c"),
        (Text, Value::Null, "None"),
        (Number, json!(1.0), "1.0"),
        (Number, json!(-1), "-1"),
        (ModelPicker, json!("openrouter/auto"), "openrouter/auto"),
        (Account, json!("Work"), "Work"),
        (Json, json!([[1, -1]]), "1, -1"),
        (Json, json!({"1": -1}), "{\"1\":-1}"),
        (Login, json!("logged_in"), "logged_in"),
    ];
    for (control, value, shown) in cases {
        assert_eq!(display(&value, control, &names, &order), shown, "{control:?} {value}");
    }
}

#[test]
fn a_checkbox_list_hands_each_entry_s_text_flag_and_actions() {
    use EntryAction::{Delete, EditPrefix, EditText, MoveDown, MoveUp};
    let entry = |index, enabled: bool, text: &str, locked, actions: &[EntryAction]| ListEntry {
        index,
        enabled,
        checkbox: if enabled { "[x]" } else { "[ ]" }.to_owned(),
        text: text.to_owned(),
        locked,
        actions: actions.to_vec(),
    };
    let (_, runtime) = runtime("checkbox-lists");
    let item = fields_item(&runtime, Kind::ContextTemplate, Some("Story"));
    let rows = find(&item.fields, "rows");
    assert_eq!((rows.control, rows.value.display.as_str()), (Control::CheckboxList, "1 of 1 enabled"));
    assert_eq!(rows.value.value, json!([{"section": "character", "prefix": "C: ", "enabled": true}]));
    assert_eq!(rows.value.entries, [entry(Some(0), true, "Character · C: ", false, &[EditPrefix])]);
    let shipped = fields_item(&runtime, Kind::ContextTemplate, None);
    let rows = &find(&shipped.fields, "rows").value.entries;
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[0], entry(Some(0), true, "System prompt", false, &[MoveDown, EditPrefix]));
    assert_eq!(rows[1], entry(Some(1), true, "Lore (early)", true, &[MoveUp, MoveDown, EditPrefix]));
    assert_eq!(rows[5].actions, [MoveUp, EditPrefix]);

    let item = fields_item(&runtime, Kind::Character, Some("Aria"));
    let greetings = find(&item.fields, "greetings");
    assert_eq!((greetings.control, greetings.value.display.as_str()), (Control::CheckboxList, "1 of 2 enabled"));
    assert_eq!(greetings.value.value, json!([{"text": "Hi.", "enabled": true}, {"text": "Hello.", "enabled": false}]));
    assert_eq!(
        greetings.value.entries,
        [
            entry(Some(0), true, "Hi.", false, &[EditText, Delete]),
            entry(Some(1), false, "Hello.", false, &[EditText, Delete]),
            entry(None, false, "", false, &[]),
        ]
    );
}

#[test]
fn the_library_kinds_name_their_items() {
    let kinds: Vec<(Kind, &str, &str, bool)> =
        library_kinds().iter().map(|kind| (kind.key, kind.label, kind.singular, kind.sampler)).collect();
    assert_eq!(
        kinds,
        [
            (Kind::Connection, "Connection presets", "Connection preset", false),
            (Kind::ChatCompletions, "Sampler presets (chat)", "Sampler preset", true),
            (Kind::TextCompletions, "Sampler presets (text)", "Sampler preset", true),
            (Kind::SystemPrompt, "System prompts", "System prompt", false),
            (Kind::ContextTemplate, "Context templates", "Context template", false),
            (Kind::InstructTemplate, "Instruct templates", "Instruct template", false),
            (Kind::Persona, "Personas", "Persona", false),
            (Kind::Character, "Characters", "Character", false),
        ]
    );
}

#[test]
fn the_appearance_fields_offer_each_preference_with_its_options() {
    let fields: Vec<(&str, Control, Vec<&str>)> = appearance_fields()
        .iter()
        .map(|field| (field.key, field.control, field.options.iter().map(|option| option.value).collect()))
        .collect();
    use Control::{Boolean, Enum};
    let schemes = vec![
        "blue_graphite",
        "blue_mist",
        "rose_graphite",
        "rose_mist",
        "violet_graphite",
        "violet_mist",
        "graphite",
        "mist",
    ];
    assert_eq!(
        fields,
        [
            ("color_scheme", Enum, schemes),
            ("show_message_timestamps", Boolean, vec![]),
            ("show_message_indices", Boolean, vec![]),
            ("show_message_token_count", Boolean, vec![]),
            ("show_message_duration", Boolean, vec![]),
            ("message_timing_display", Enum, vec!["hidden", "under_header"]),
            ("render_markdown", Boolean, vec![]),
            ("reasoning_display", Enum, vec!["always_expanded", "always_collapsed", "last_expanded"]),
            ("highlight_dialogue", Boolean, vec![]),
            ("highlight_code_syntax", Boolean, vec![]),
        ]
    );
    assert!(appearance_fields().iter().all(|field| !field.label.is_empty() && !field.description.is_empty()));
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
            config.update_ui(&map(json!({field.key: value.clone()}))).unwrap();
            assert_eq!(config.to_value()["ui"].get(field.key).unwrap_or(&value), &value);
        }
    }
}

#[test]
fn an_unknown_library_item_is_refused() {
    let (_, runtime) = runtime("unknown-item");
    let error = runtime.library_item(Kind::Persona, Some("Nobody"), None, None).unwrap_err();
    assert_eq!(error.to_string(), "No persona is named \"Nobody\".");
}

#[test]
fn chat_connection_fields_carry_their_override_and_inherited_values() {
    let (_, runtime) = runtime("chat-connection");
    let id = chat(&runtime, "Router");
    let patch = settings_patch!(
        connection_overrides: map(json!({"model": "m/two", "account": "Work"})),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    let credential = json!({"type": "api_key", "api_key": "work-key"});
    runtime.set_credential(openrouter::KEY, "Work", credential).unwrap();
    let settings = runtime.chat_settings(&id).unwrap();
    assert_eq!(
        group_keys(&settings.connection.connection_groups),
        [
            "account",
            "model",
            "model_providers",
            "model_quantizations",
            "allow_fallback_providers",
            "context_size",
            "context_size_auto_update"
        ]
    );
    let account = find(&settings.connection.connection_fields, "account");
    assert_eq!((account.label, account.control, account.nullable), ("Account", Control::Account, false));
    assert_eq!(
        (&account.value.value, &account.value.inherited_value, &account.value.override_value),
        (&json!("Work"), &json!("Personal"), &json!("Work"))
    );
    assert!(account.value.overridden);
    assert_eq!((account.value.display.as_str(), account.value.inherited_display.as_str()), ("Work", "Personal"));
    assert_eq!(settings.connection_credential, Some(CredentialRow::Key { account: "Work".to_owned(), present: true }));
    let model = find(&settings.connection.connection_fields, "model");
    assert_eq!(model.control, Control::ModelPicker);
    assert_eq!(
        (&model.value.value, &model.value.inherited_value, &model.value.override_value, model.value.overridden),
        (&json!("m/two"), &json!("m/one"), &json!("m/two"), true)
    );
}

#[test]
fn chat_sampler_fields_carry_the_preset_and_override_values() {
    let (_, runtime) = runtime("chat-samplers");
    let id = chat(&runtime, "Local");
    let patch = settings_patch!(
        sampler_preset: Some(Some("Precise".to_owned())),
        sampler_overrides: map(json!({"temperature": 0.7, "sampler_order": [5, 5, 9, 0]})),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    let settings = runtime.chat_settings(&id).unwrap();
    assert_eq!(settings.sampler_preset.as_deref(), Some("Precise"));
    assert_eq!(settings.sampler_presets, ["Precise"]);
    let group = |title, compact_size, keys| Group { title, compact_size, keys };
    assert_eq!(
        settings.samplers.sampler_groups,
        [
            group("Output", Some(9), vec!["max_tokens", "seed"]),
            group(
                "Sampling",
                Some(8),
                vec!["temperature", "min_p", "top_p", "top_k", "top_a", "typical_p", "tfs", "top_n_sigma"],
            ),
            group("XTC", Some(9), vec!["xtc_threshold", "xtc_probability"]),
            group(
                "DRY",
                Some(8),
                vec!["dry_multiplier", "dry_base", "dry_allowed_length", "dry_penalty_last_n", "dry_sequence_breakers"],
            ),
            group("Filters / bans", None, vec!["banned_tokens", "logit_bias", "stop"]),
            group("Mirostat", Some(9), vec!["mirostat_mode", "mirostat_tau", "mirostat_eta"]),
            group(
                "Repetition",
                Some(9),
                vec!["repetition_penalty", "repetition_penalty_range", "repetition_penalty_slope", "presence_penalty"],
            ),
            group("Smoothing", Some(9), vec!["smoothing_factor", "smoothing_curve"]),
            group("Adaptive", Some(8), vec!["adaptive_target", "adaptive_decay"]),
            group("Dynamic temperature", Some(8), vec!["dynamic_temperature_range", "dynamic_temperature_exponent"]),
            group("EOS token", Some(10), vec!["ban_eos_token", "ignore_eos_token"]),
            group("Grammar", None, vec!["grammar_string", "grammar_retain_state"]),
            group("Sampler order", None, vec!["sampler_order"]),
        ]
    );
    let fields = &settings.samplers.sampler_fields;
    let temperature = find(fields, "temperature");
    assert_eq!((temperature.label.as_str(), temperature.short_label.as_str()), ("Temperature", "Temperature"));
    assert_eq!((temperature.control, temperature.integer, temperature.nullable), (Control::Number, false, false));
    assert_eq!(
        (temperature.min, temperature.max, temperature.step),
        (None, None, Some(Number::Real(0.01))),
        "KoboldCPP bounds no temperature"
    );
    let value = &temperature.value;
    assert_eq!(
        (&value.value, &value.default_value, &value.override_value, value.overridden),
        (&json!(0.7), &json!(1.0), &json!(0.7), true)
    );
    let order = find(fields, "sampler_order");
    assert_eq!(
        (order.label.as_str(), order.short_label.as_str(), order.control),
        ("Sampler order", "Order", Control::Orderable)
    );
    assert_eq!(order.order, ["Top K", "Top A", "Top P", "TFS", "Typical P", "Temperature", "Repetition penalty"]);
    let value = &order.value;
    assert_eq!(
        (&value.value, &value.default_value, &value.override_value, value.overridden),
        (&json!([5, 0, 1, 2, 3, 4, 6]), &json!([6, 0, 1, 3, 4, 2, 5]), &json!([5, 5, 9, 0]), true)
    );
    let banned = find(fields, "banned_tokens");
    assert_eq!(
        (banned.label.as_str(), banned.short_label.as_str(), banned.control),
        ("Banned tokens/strings", "Banned", Control::BannedTokens)
    );
    let value = &banned.value;
    assert_eq!(
        (&value.value, &value.default_value, &value.override_value, value.overridden),
        (&json!([]), &json!([]), &Value::Null, false)
    );
    assert_eq!(
        value.related,
        [Related {
            scope: "samplers.global",
            settings_key: "global_banned_tokens",
            key: "banned_tokens",
            label: "Global bans",
            control: Control::BannedTokens,
        }]
    );
}

#[test]
fn chat_settings_list_the_choices() {
    let (_, runtime) = runtime("chat-settings");
    let id = chat(&runtime, "Router");
    let patch = settings_patch!(
        system_prompt_preset: Some(Some("Neutral".to_owned())),
        system_prompt: Some(Some("Be terse.".to_owned())),
        persona: Some("Ada".to_owned()),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    let settings = runtime.chat_settings(&id).unwrap();
    assert_eq!(settings.connection_preset.as_deref(), Some("Router"));
    assert_eq!(settings.connection_provider, Some(openrouter::KEY));
    assert_eq!(settings.connection_protocol, Some(Protocol::ChatCompletions));
    assert!(!settings.prompt_serialized && !settings.can_continue);
    assert_eq!(
        (settings.context_template.as_str(), settings.instruct_template.as_str()),
        ("Default", "Raw role labels")
    );
    assert_eq!(settings.system_prompt_preset.as_deref(), Some("Neutral"));
    assert_eq!(settings.system_prompt_default, "Be brief.");
    assert_eq!(settings.system_prompt.as_deref(), Some("Be terse."));
    assert_eq!((settings.persona.as_str(), settings.character.as_str()), ("Ada", "Assistant"));
    let participant = |name: &str, description: &str, default: bool| ParticipantOption {
        name: name.to_owned(),
        description: description.to_owned(),
        default,
    };
    assert_eq!(settings.personas, [participant("Ada", "Me.", false), participant("User", "A curious human.", true)]);
    let preset = |name: &str, provider: ProviderKey, protocol: Protocol| ConnectionPresetOption {
        name: name.to_owned(),
        provider,
        provider_label: provider.label(),
        protocol,
        protocol_label: protocol.label(),
    };
    assert_eq!(
        settings.connection_presets,
        [
            preset("Local", koboldcpp::KEY, Protocol::TextCompletions),
            preset("Router", openrouter::KEY, Protocol::ChatCompletions)
        ]
    );
    assert_eq!(settings.connection_presets[0].provider_label, "KoboldCPP");
    assert_eq!(settings.connection_presets[1].protocol_label, "Chat Completions");
    assert_eq!(
        settings.connection_protocols,
        [NamedOption { value: Protocol::ChatCompletions, name: "Chat Completions" }]
    );
    let prompt = |name: &str, prompt: &str| SystemPromptOption { name: name.to_owned(), prompt: prompt.to_owned() };
    assert_eq!(settings.system_prompts, [prompt("Default", ""), prompt("Neutral", "Be brief.")]);
    let story = &settings.context_templates[1];
    assert_eq!((&story.fields["name"], &story.fields["chat_start"]), (&json!("Story"), &json!("---")));
    assert_eq!(
        story.rows,
        [ContextRowView {
            section: ContextSection::Character,
            section_label: "Character",
            prefix: "C: ".to_owned(),
            enabled: true,
            locked: false,
        }]
    );
    let plain = (settings.instruct_templates.iter()).find(|template| template["name"] == "Plain").unwrap();
    assert_eq!(plain["include_names"], "always");
    assert_eq!(
        *find(&settings.context_template_fields, "chat_start"),
        LibraryField {
            key: "chat_start",
            label: "Chat start",
            control: Control::Text,
            text_only: true,
            chat_only: false,
            options: &[],
            value: ItemValue { value: json!(""), display: "None".to_owned(), entries: Vec::new() },
        }
    );
    assert_eq!(
        find(&settings.context_template_fields, "prompt_post_processing").options[1],
        LabeledOption { value: "merge_consecutive", label: "Merge consecutive" }
    );
    assert_eq!(settings.instruct_template_fields.len(), 19);
}

#[test]
fn a_text_completions_chat_serializes_its_prompt_and_continues() {
    let (_, runtime) = runtime("text-settings");
    let id = chat(&runtime, "Local");
    let settings = runtime.chat_settings(&id).unwrap();
    assert!(settings.prompt_serialized);
    assert!(settings.can_continue);
    assert_eq!(settings.connection_protocol, Some(Protocol::TextCompletions));
    assert!(runtime.chat_view(&id).unwrap().can_continue);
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
        state: State { leaf, ..participants_state("User", "Assistant") },
        turns,
    }
}

#[test]
fn a_chat_view_lists_its_path_with_each_turns_active_message() {
    let (paths, runtime) = runtime("chat-view");
    let turns = vec![
        turn("t1", vec![human("m1", "Hello.")]),
        turn("t2", vec![Message::Model(model("m2", "Hi.")), Message::Model(model("m3", "Hey."))]),
    ];
    write(&paths, &bundle("c1", turns));
    let runtime = {
        drop(runtime);
        scratch::prepare(paths)
    };
    runtime.open_chat("c1").unwrap();
    let view = runtime.chat_view("c1").unwrap();
    assert_eq!(
        (view.id.as_str(), view.name.as_deref(), view.temporary, view.can_continue),
        ("c1", Some("Tea"), false, false)
    );
    assert_eq!(view.time_created, ts("2026-08-02T10:00:00.000000Z"));
    let [first, second] = view.turns.as_slice() else { panic!("two turns on the path") };
    assert_eq!(
        (first.id.as_str(), first.index, first.enabled, first.active_message, first.message_count),
        ("t1", 0, true, Some(0), 1)
    );
    let message = first.message.as_ref().unwrap();
    assert_eq!((message.id.as_str(), message.role, message.participant.as_str()), ("m1", Role::User, "User"));
    assert_eq!((message.content.as_str(), message.content_tokens, message.generated), ("Hello.", Some(2), false));
    assert_eq!(message.content_hash.as_deref(), Some(hash_context_content("Hello.").as_str()));
    assert_eq!(message.model, None);
    assert_eq!((second.id.as_str(), second.index, second.active_message, second.message_count), ("t2", 1, Some(1), 2));
    let message = second.message.as_ref().unwrap();
    assert_eq!((message.id.as_str(), message.role, message.content.as_str()), ("m3", Role::Assistant, "Hey."));
    assert_eq!((message.content_tokens, message.content_hash.as_deref(), message.generated), (None, None, true));
    assert_eq!(
        message.model,
        Some(ModelView {
            provider: Some("KoboldCPP".to_owned()),
            model: Some("tiny".to_owned()),
            reasoning: String::new(),
            completion_tokens: Some(3),
            reasoning_tokens: Some(0),
            reasoning_hash: None,
            content_duration: 1.5,
            reasoning_duration: 0.0,
            reply_received_time: Some(ts("2026-08-02T10:02:01.500000Z")),
            finish_reason: Some("stop".to_owned()),
        })
    );
    let turn = runtime.turn_view("c1", "t1").unwrap();
    assert_eq!(turn.index, 0);
    assert!(matches!(runtime.turn_view("c1", "nope"), Err(Error::Chat(ashyo::chat::Error::TurnNotFound))));
}

#[test]
fn the_tree_lists_every_turn_on_every_branch_and_the_leaf() {
    let (paths, runtime) = runtime("tree-view");
    let mut empty = turn("t0", vec![human("m0", "unused")]);
    empty.alternates.clear();
    empty.active_message = None;
    let turns = vec![
        turn("t1", vec![human("m1", "Hello,\n\n  there.")]),
        turn("t2", vec![Message::Model(model("m2", "Hi.")), Message::Model(model("m3", "Hey."))]),
        turn("t3", vec![human("m4", "Tell me a story.")]),
    ];
    write(&paths, &bundle("c1", turns));
    let runtime = {
        drop(runtime);
        scratch::prepare(paths)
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
    type Row = (String, Option<String>, String, Option<String>);
    let rows = |id: &str| -> (Vec<Row>, Option<String>) {
        let tree = runtime.tree_view(id).unwrap();
        let turns = (tree.turns.iter())
            .map(|turn| (turn.id.clone(), turn.parent.clone(), turn.content.clone(), turn.label.clone()))
            .collect();
        (turns, tree.leaf)
    };
    let row = |id: &str, parent: Option<&str>, content: &str, label: Option<&str>| {
        (id.to_owned(), parent.map(str::to_owned), content.to_owned(), label.map(str::to_owned))
    };
    assert_eq!(
        rows("c1"),
        (
            vec![
                row("t1", None, "Hello, there.", None),
                row("t2", Some("t1"), "Hey.", Some("first reply")),
                row("t3", Some("t2"), "Tell me a story.", None),
                row("x1", Some("t1"), "Something else.", None),
                row("t0", Some("x1"), "", None),
            ],
            Some("t0".to_owned())
        )
    );
    let tree = runtime.tree_view("c1").unwrap();
    assert_eq!((tree.turns[0].role, tree.turns[0].participant.as_deref()), (Some(Role::User), Some("User")));
    assert_eq!((tree.turns[4].role, tree.turns[4].participant.as_deref()), (None, None), "a turn without messages");
    assert_eq!(
        rows(&fork),
        (
            vec![
                row("t1", None, "Hello, there.", None),
                row("x1", Some("t1"), "Something else.", Some("the other way"))
            ],
            Some("x1".to_owned())
        )
    );
    assert!(matches!(runtime.tree_view("nope"), Err(Error::ChatNotLoaded)));
}

#[test]
fn the_temporary_chat_is_marked() {
    let (_, runtime) = runtime("temporary");
    let id = runtime.create_temporary_chat(None);
    let view = runtime.chat_view(&id).unwrap();
    assert!(view.temporary);
    assert!(view.turns.is_empty());
    assert!(matches!(runtime.chat_view("nope"), Err(Error::ChatNotLoaded)));
}

#[test]
fn the_frontend_view_hides_stale_counts() {
    let (paths, runtime) = runtime("stale-counts");
    let mut message = model("m2", "A reply.");
    message.completion_tokens = 7;
    message.reasoning = "Thinking.".to_owned();
    message.reasoning_tokens = 3;
    let turns = vec![turn("t1", vec![human("m1", "Hello.")]), turn("t2", vec![Message::Model(message)])];
    write(&paths, &bundle("c1", turns));
    drop(runtime);
    let runtime = scratch::prepare(paths);
    runtime.open_chat("c1").unwrap();
    let tokens = || {
        let model = runtime.turn_view("c1", "t2").unwrap().message.unwrap().model.unwrap();
        (model.completion_tokens, model.reasoning_tokens)
    };
    assert_eq!(tokens(), (Some(7), Some(3)));
    let stamp = |chat: &mut ashyo::chat::Chat| {
        let Message::Model(message) = &mut chat.turns[1].alternates[0] else { unreachable!() };
        message.content_hash = Some(hash_context_content("A reply."));
        message.reasoning_hash = Some(hash_context_content("Thinking."));
    };
    runtime.with_chat("c1", stamp).unwrap();
    assert_eq!(tokens(), (Some(7), Some(3)));
    runtime.edit_message("c1", "m2", "An edited reply.").unwrap();
    assert_eq!(tokens(), (None, Some(3)));
    let edit_reasoning = |chat: &mut ashyo::chat::Chat| {
        chat.change_message("m2", |message| {
            let Message::Model(message) = message else { unreachable!() };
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
    write(&paths, &bundle("c1", vec![turn("t1", vec![human("m1", "Hello.")])]));
    drop(runtime);
    let runtime = scratch::prepare(paths);
    runtime.open_chat("c1").unwrap();
    let count = || {
        let turn: TurnView = runtime.turn_view("c1", "t1").unwrap();
        turn.message.unwrap().content_tokens
    };
    assert_eq!(count(), Some(2));
    runtime.edit_message("c1", "m1", "Goodbye.").unwrap();
    assert_eq!(count(), None);
}

fn listed(runtime: &Runtime, query: &ChatQuery) -> Vec<String> {
    let list = runtime.list_chats(query);
    list.items.unwrap_or_default().iter().map(|entry| entry.meta.id.clone()).collect()
}

fn query(sort_by: ChatSort, ascending: bool, text: &str) -> ChatQuery {
    ChatQuery { page: 1, page_size: 20, sort_by, ascending, query: text.to_owned() }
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
    let runtime = scratch::prepare(paths);
    assert_eq!(listed(&runtime, &query(ChatSort::TimeModified, false, "")), ["a", "c", "b"]);
    assert_eq!(listed(&runtime, &query(ChatSort::TurnCount, true, "")), ["b", "c", "a"]);
    assert_eq!(listed(&runtime, &query(ChatSort::DisplayName, true, "")), ["c", "a", "b"]);
    assert_eq!(listed(&runtime, &query(ChatSort::TurnCount, false, "  tEA ")), ["a", "c"]);
    assert_eq!(listed(&runtime, &query(ChatSort::TurnCount, false, "nyx")), ["b"]);
    let page = ChatQuery { page: 2, page_size: 2, ..query(ChatSort::TurnCount, false, "") };
    let list = runtime.list_chats(&page);
    assert_eq!(list.total, 3);
    assert_eq!(listed(&runtime, &page), ["b"]);
    let past = ChatQuery { page: 3, ..page };
    let list = runtime.list_chats(&past);
    assert_eq!((list.items, list.total), (None, 3));
}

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
fn the_transport_view_labels_each_status_with_its_detail() {
    let status = TransportStatus {
        now: 1000,
        endpoints: vec![
            EndpointReport { last_connected_at: Some(990), ..report("a:1", Status::Connected) },
            EndpointReport { probe_started_at: Some(995), ..report("b:2", Status::Probing) },
            EndpointReport {
                cause_message: Some("refused".to_owned()),
                attempt: 2,
                next_probe_at: Some(3000),
                ..report("c:3", Status::Refused)
            },
            EndpointReport { next_probe_at: Some(2000), ..report("d:4", Status::NoAnswer) },
            report("e:5", Status::Unverified),
            report("f:6", Status::Connected),
        ],
    };
    let view = TransportView::from(&status);
    assert_eq!(view.now, 1000);
    let details: Vec<_> = (view.endpoints.iter())
        .map(|endpoint| {
            (endpoint.status_label, endpoint.detail_template, endpoint.detail_anchor, endpoint.detail_direction)
        })
        .collect();
    assert_eq!(
        details,
        [
            ("Connected", Some("verified {seconds}s ago"), Some(990), Some(Direction::Since)),
            ("Checking", Some("waiting {seconds}s for an answer"), Some(995), Some(Direction::Since)),
            ("Refused", Some("next check in {seconds}s"), Some(3000), Some(Direction::Until)),
            ("No answer", Some("next check in {seconds}s"), Some(2000), Some(Direction::Until)),
            ("Not connected", None, None, None),
            ("Connected", None, None, None),
        ]
    );
    let refused = &view.endpoints[2];
    assert_eq!((refused.label.as_str(), refused.cause.as_deref(), refused.attempt), ("c:3", Some("refused"), 2));
    assert!(view.endpoints.iter().all(|endpoint| endpoint.last_activity_at == Some(900)));
    let (_, runtime) = runtime("transport-view");
    assert_eq!(runtime.transport_view().endpoints, Vec::new());
}

#[test]
fn every_spec_field_is_a_field_of_its_kind() {
    let (_, runtime) = runtime("spec-keys");
    let config = runtime.config();
    for kind in library_kinds().into_iter().map(|kind| kind.key) {
        let known = config.current_fields(kind, None).unwrap();
        let providers = match kind {
            Kind::Connection => vec![Some(Some(koboldcpp::KEY)), Some(Some(openrouter::KEY))],
            _ => vec![None],
        };
        for provider in providers {
            let item = runtime.library_item(kind, None, provider, None).unwrap();
            let keys: Vec<&str> = match &item {
                LibraryItem::Connection(item) => keys(&item.fields.connection_fields),
                LibraryItem::Samplers(item) => keys(&item.fields.sampler_fields),
                LibraryItem::Fields(item) => keys(&item.fields),
            };
            assert!(!keys.is_empty(), "{kind:?}");
            for key in keys {
                assert!(known.contains_key(key), "{kind:?} {key}");
            }
        }
    }
}

#[test]
fn a_chat_shows_the_connection_fields_its_provider_takes() {
    let (_, runtime) = runtime("gating");
    let local = runtime.chat_settings(&chat(&runtime, "Local")).unwrap();
    let fields = &local.connection.connection_fields;
    assert_eq!(keys(fields), ["address", "port", "account", "context_size", "context_size_auto_update"]);
    let auto_update = find(fields, "context_size_auto_update");
    assert_eq!((auto_update.control, auto_update.label), (Control::Boolean, "Auto-update on connect"));
    assert_eq!(auto_update.value.value, json!(false));
    let router = runtime.chat_settings(&chat(&runtime, "Router")).unwrap();
    let fields = &router.connection.connection_fields;
    let keys = keys(fields);
    assert!(!keys.contains(&"address"));
    assert!(keys.contains(&"model"));
    let quantizations = find(fields, "model_quantizations");
    assert_eq!(quantizations.control, Control::MultiSelect);
    let values: Vec<&str> = quantizations.options.iter().map(|option| option.value).collect();
    assert_eq!(
        values,
        ["int4", "int8", "fp4", "mxfp4", "nvfp4", "fp6", "fp8", "mxfp8", "fp16", "bf16", "fp32", "unknown"]
    );
    let providers = find(fields, "model_providers");
    assert_eq!(providers.control, Control::ModelProviderPicker);
    assert!(providers.options.is_empty());
    assert_eq!(find(fields, "allow_fallback_providers").value.value, json!(true));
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
    let name = runtime.save_library_object(Kind::Connection, None, "Routing preset", &values).unwrap();
    let item = connection_item(&runtime, Some(&name), None);
    let providers = find(&item.fields.connection_fields, "model_providers");
    assert_eq!(providers.value.value, json!(["chutes"]));
    assert_eq!(providers.value.display, "chutes");
    assert!(item.fields.connection_groups.iter().any(|group| group.title == "Routing"));
}

#[test]
fn context_template_fields_mark_their_protocol() {
    let (_, runtime) = runtime("template-fields");
    let settings = runtime.chat_settings(&runtime.create_chat(None)).unwrap();
    let marked = |marker: fn(&LibraryField<ItemValue>) -> bool| -> Vec<&str> {
        settings.context_template_fields.iter().filter(|field| marker(field)).map(|field| field.key).collect()
    };
    assert_eq!(
        marked(|field| field.text_only),
        ["example_separator", "chat_start", "separators_as_stop_strings", "names_as_stop_strings"]
    );
    assert_eq!(marked(|field| field.chat_only), ["squash_system_messages", "prompt_post_processing"]);
    let shipped = &settings.context_templates[0];
    assert_eq!((&shipped.fields["name"], &shipped.fields["example_separator"]), (&json!("Default"), &json!("")));
    let rows = &shipped.rows;
    use ContextSection::{Character, LoreEarly, LoreLate, Persona, Scenario, SystemPrompt};
    let sections: Vec<ContextSection> = rows.iter().map(|row| row.section).collect();
    assert_eq!(sections, [SystemPrompt, LoreEarly, Persona, Character, Scenario, LoreLate]);
    let labels: Vec<&str> = rows.iter().map(|row| row.section_label).collect();
    assert_eq!(labels, ["System prompt", "Lore (early)", "Persona", "Character", "Scenario", "Lore (late)"]);
    let locked: Vec<bool> = rows.iter().map(|row| row.locked).collect();
    assert_eq!(locked, [false, true, false, false, false, true]);
    assert!(rows.iter().all(|row| row.enabled));
}
