use std::fs;
use std::os::unix::fs::PermissionsExt;

use ashyo::chat::Chat;
use ashyo::config::{
    ChatCompletionsPreset, ChatSortBy, ColorScheme, Config, ConnectionPreset, Error, Greeting, InstructTemplate, Kind,
    MessageTimingDisplay, Persona, Protocol, ReadingFormat, ReasoningDisplay, Refusal, StopSequence, Ui, builtin,
    join_keys, split_keys,
};
use ashyo::provider::koboldcpp;
use serde_json::{Map, Value, json};

use crate::json::map;
use crate::scratch;

fn load(value: Value) -> Result<Config, Error> {
    Config::from_value(&value)
}

fn round_trip(value: Value) -> Value {
    load(value).unwrap().to_value()
}

fn error_path(value: Value) -> (Error, String) {
    let error = load(value).unwrap_err();
    let path = error.path().expect("a validation error").to_owned();
    (error, path)
}

fn keys(value: &Value) -> Vec<&str> {
    value.as_object().unwrap().keys().map(String::as_str).collect()
}

fn kobold_preset(extra: Value) -> Value {
    let mut preset = json!({
        "name": "Local",
        "provider": "koboldcpp",
        "protocol": "text_completions"
    });
    preset.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    preset
}

fn chatml(config: &mut Config) -> &mut InstructTemplate {
    config.instruct_templates.iter_mut().find(|t| t.name == "ChatML").unwrap()
}

#[test]
fn loading_fills_in_the_defaults_and_never_writes_the_file() {
    let dir = scratch::dir("load");
    let path = dir.join("ashyo.json");
    let config = Config::load(&path).unwrap();
    assert_eq!(config, Config::default());
    assert!(!dir.exists(), "nothing written for a missing file");
    assert_eq!(config.to_value(), json!({"version": 0}));
    assert_eq!(load(json!({"version": 0})).unwrap(), config);
    assert_eq!(load(json!({})).unwrap(), config);
    fs::create_dir_all(&dir).unwrap();
    let text = r#"{"backend": {"read_timeout": 60}}"#;
    fs::write(&path, text).unwrap();
    let config = Config::load(&path).unwrap();
    assert_eq!(config.backend.read_timeout, 60);
    assert_eq!(fs::read_to_string(&path).unwrap(), text, "never rewritten by a load");
}

#[test]
fn the_ui_preferences_defaults() {
    let ui = Config::default().ui;
    assert_eq!(
        ui,
        Ui {
            chat_sort_ascending: false,
            chat_sort_by: ChatSortBy::TimeModified,
            color_scheme: ColorScheme::AshyoDark,
            export_diagnostics: false,
            export_disabled_messages: false,
            export_metadata: false,
            export_reasoning: false,
            export_swipes: false,
            highlight_code_syntax: true,
            highlight_dialogue: true,
            message_timing_display: MessageTimingDisplay::Hidden,
            reading_format: ReadingFormat::FullWidth,
            reasoning_display: ReasoningDisplay::AlwaysCollapsed,
            render_markdown: true,
            show_message_duration: false,
            show_message_indices: true,
            show_message_timestamps: true,
            show_message_token_count: false,
        }
    );
    assert_eq!(load(json!({"ui": {}})).unwrap(), Config::default());
}

#[test]
fn the_chat_defaults_default_to_a_new_chat_s_settings() {
    let defaults = Config::default().defaults;
    assert_eq!(defaults, Chat::new(None).state);
    assert_eq!(defaults.connection.preset, None);
    assert_eq!(defaults.samplers.chat_completions.preset, None);
    assert_eq!(defaults.samplers.text_completions.preset, None);
    assert_eq!(defaults.prompt.system_prompt.preset.as_deref(), Some(builtin::DEFAULT_SYSTEM_PROMPT));
    assert_eq!(defaults.participants.persona.preset, builtin::DEFAULT_PERSONA);
    assert_eq!(defaults.leaf, None);
    assert_eq!(load(json!({"defaults": {}})).unwrap(), Config::default());
    assert_eq!(load(json!({"defaults": {"connection": {"preset": null}}})).unwrap(), Config::default());
}

#[test]
fn the_chat_defaults_round_trip_and_write_only_what_differs() {
    let items = json!({
        "version": 0,
        "connection_presets": [kobold_preset(json!({}))],
        "sampler_presets": {"text_completions": [{"name": "Precise", "temperature": 0.5}]},
        "personas": [{"name": "Ada", "description": "Me."}]
    });
    let defaults = json!({
        "connection": {"preset": "Local", "overrides": {"port": 5002}},
        "samplers": {
            "chat_completions": {"overrides": {"temperature": 0.5}},
            "text_completions": {"preset": "Precise", "overrides": {"top_k": 40}}
        },
        "prompt": {
            "system_prompt": {"preset": null, "overrides": {"content": "Be terse."}},
            "instruct_template": {"preset": "ChatML"}
        },
        "participants": {"persona": {"preset": "Ada", "overrides": {"description": "Tired."}}}
    });
    let mut every = items.clone();
    every["defaults"] = defaults;
    let config = load(every.clone()).unwrap();
    let state = &config.defaults;
    assert_eq!(state.connection.preset.as_deref(), Some("Local"));
    assert_eq!(state.connection.overrides["port"], json!(5002));
    assert_eq!(state.samplers.chat_completions.overrides["temperature"], json!(0.5));
    assert_eq!(state.samplers.chat_completions.preset, None);
    assert_eq!(state.samplers.text_completions.preset.as_deref(), Some("Precise"));
    assert_eq!(state.prompt.system_prompt.preset, None);
    assert_eq!(state.prompt.context_template.preset.as_deref(), Some(builtin::DEFAULT_CONTEXT_TEMPLATE));
    assert_eq!(state.participants.character.preset, builtin::DEFAULT_CHARACTER);
    assert_eq!(config.to_value(), every);
    assert_eq!(load(config.to_value()).unwrap(), config);

    let mut config = load(items.clone()).unwrap();
    config.defaults.participants.persona.preset = "Ada".to_owned();
    config.defaults.prompt.context_template.preset = Some(builtin::DEFAULT_CONTEXT_TEMPLATE.to_owned());
    let mut expected = items;
    expected["defaults"] = json!({"participants": {"persona": {"preset": "Ada"}}});
    assert_eq!(config.to_value(), expected);
    assert_eq!(keys(&config.to_value()).last(), Some(&"defaults"));

    let overrides = json!({"api_key": "sk-1", "model": "m", "port": 5002});
    let saved = round_trip(json!({"defaults": {"connection": {"overrides": overrides}}}));
    assert_eq!(
        keys(&saved["defaults"]["connection"]["overrides"]),
        ["api_key", "model", "port"],
        "a key no provider holds keeps its place"
    );
}

#[test]
fn the_ui_preferences_round_trip_and_write_only_what_differs() {
    let every = json!({
        "version": 0,
        "ui": {
            "chat_sort_ascending": true,
            "chat_sort_by": "file_size",
            "color_scheme": "violet_mist",
            "highlight_code_syntax": false,
            "highlight_dialogue": false,
            "message_timing_display": "under_header",
            "reading_format": "classic",
            "reasoning_display": "last_expanded",
            "render_markdown": false,
            "show_message_duration": true,
            "show_message_indices": false,
            "show_message_timestamps": false,
            "show_message_token_count": true
        }
    });
    let config = load(every.clone()).unwrap();
    assert_eq!(config.ui.chat_sort_by, ChatSortBy::FileSize);
    assert_eq!(config.ui.color_scheme, ColorScheme::VioletMist);
    assert_eq!(config.ui.reasoning_display, ReasoningDisplay::LastExpanded);
    assert_eq!(config.ui.message_timing_display, MessageTimingDisplay::UnderHeader);
    assert_eq!(config.ui.reading_format, ReadingFormat::Classic);
    assert_eq!(config.to_value(), every);
    let mut config = Config::default();
    config.ui.show_message_token_count = true;
    config.ui.reasoning_display = ReasoningDisplay::AlwaysCollapsed;
    assert_eq!(config.to_value(), json!({"version": 0, "ui": {"show_message_token_count": true}}));
    assert_eq!(
        round_trip(json!({"ui": {"color_scheme": "ashyo_dark", "render_markdown": true}})),
        json!({"version": 0})
    );
}

#[test]
fn save_writes_pretty_sparse_json_atomically() {
    let dir = scratch::dir("save");
    let path = dir.join("nested").join("ashyo.json");
    let mut config = Config::default();
    config.backend.connect_timeout = 10;
    config.save(&path).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(text, "{\n  \"version\": 0,\n  \"backend\": {\n    \"connect_timeout\": 10\n  }\n}");
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    assert_eq!(Config::load(&path).unwrap(), config);
}

#[test]
fn a_customized_built_in_is_its_name_plus_changed_fields() {
    let mut config = Config::default();
    config.backend.read_timeout = 60;
    chatml(&mut config).user_prefix = "<|user|>".to_owned();
    let saved = config.to_value();
    assert_eq!(
        saved,
        json!({
            "version": 0,
            "backend": {"read_timeout": 60},
            "instruct_templates": [{"name": "ChatML", "user_prefix": "<|user|>"}]
        })
    );
    let loaded = load(saved.clone()).unwrap();
    assert_eq!(loaded, config);
    assert_eq!(loaded.to_value(), saved);
}

#[test]
fn a_value_set_back_to_its_default_disappears() {
    let mut config = load(json!({
        "backend": {"connect_timeout": 10},
        "instruct_templates": [{"name": "ChatML", "stop_sequence": "</s>"}]
    }))
    .unwrap();
    config.backend.connect_timeout = 30;
    chatml(&mut config).stop_sequence = Some(StopSequence::Text("<|im_end|>".to_owned()));
    assert_eq!(config.to_value(), json!({"version": 0}));
    let equal_to_default = json!({
        "backend": {"connect_timeout": 30},
        "instruct_templates": [{"name": "ChatML", "stop_sequence": "<|im_end|>"}],
        "sampler_presets": {"text_completions": [
            {"name": "tc", "temperature": 1, "top_p": 0.95}
        ]}
    });
    assert_eq!(
        round_trip(equal_to_default),
        json!({
            "version": 0,
            "sampler_presets": {"text_completions": [{"name": "tc"}]}
        })
    );
}

#[test]
fn empty_vectors_singletons_and_untouched_built_ins_are_omitted() {
    let mut config = Config::default();
    config
        .sampler_presets
        .chat_completions
        .push(ChatCompletionsPreset { name: "cc".to_owned(), samplers: Default::default() });
    config.sampler_globals.banned_tokens = vec!["x".to_owned()];
    assert_eq!(
        config.to_value(),
        json!({
            "version": 0,
            "sampler_globals": {"banned_tokens": ["x"]},
            "sampler_presets": {"chat_completions": [{"name": "cc"}]}
        })
    );
}

#[test]
fn rows_are_written_whole_when_they_differ() {
    let mut config = Config::default();
    config.context_templates[0].rows[2].prefix = "{{user}}:\n".to_owned();
    config.context_templates[0].rows[5].enabled = false;
    assert_eq!(
        config.to_value()["context_templates"],
        json!([{
            "name": "Default",
            "rows": [
                {"section": "system_prompt"},
                {"section": "lore_early"},
                {"section": "persona", "prefix": "{{user}}:\n"},
                {"section": "character"},
                {"section": "scenario"},
                {"section": "lore_late", "enabled": false}
            ]
        }])
    );
    assert_eq!(load(config.to_value()).unwrap(), config);
}

#[test]
fn plain_string_greetings_load_and_save_as_enabled_greetings() {
    let greetings = json!(["Hi.", {"text": "Back?", "enabled": false}]);
    let config = load(json!({"characters": [{"name": "Nyx", "description": "Cat.", "greetings": greetings}]})).unwrap();
    let nyx = config.characters.iter().find(|character| character.name == "Nyx").unwrap();
    let greeting = |text: &str, enabled| Greeting { text: text.to_owned(), enabled };
    assert_eq!(nyx.greetings, [greeting("Hi.", true), greeting("Back?", false)]);
    let saved = config.to_value();
    let nyx = saved["characters"].as_array().unwrap().iter().find(|character| character["name"] == "Nyx").unwrap();
    assert_eq!(nyx["greetings"], json!([{"text": "Hi.", "enabled": true}, {"text": "Back?", "enabled": false}]));
    assert_eq!(load(saved).unwrap(), config);
}

#[test]
fn absent_scalars_take_defaults_and_built_ins_are_seeded() {
    let config = load(json!({
        "backend": {"read_timeout": 5},
        "personas": [{"name": "Ada", "description": "Me."}]
    }))
    .unwrap();
    assert_eq!(config.backend.connect_timeout, 30);
    assert_eq!(config.personas.len(), 2);
    assert!(config.personas.iter().any(|p| p.name == "User"));
    assert_eq!(config.instruct_templates.len(), builtin::instruct_templates().len());
}

#[test]
fn a_partial_built_in_fills_in_from_its_shipped_values() {
    let mut config = load(json!({"instruct_templates": [{"name": "ChatML"}]})).unwrap();
    let shipped = builtin::instruct_templates().into_iter().find(|t| t.name == "ChatML").unwrap();
    assert_eq!(chatml(&mut config), &shipped);
    let config = load(json!({"personas": [{"name": "User"}]})).unwrap();
    assert_eq!(config.personas, builtin::personas());
}

#[test]
fn a_user_item_is_its_required_keys_plus_changed_fields() {
    let mut config = Config::default();
    let copy = InstructTemplate { name: "My ChatML".to_owned(), ..chatml(&mut config).clone() };
    config.instruct_templates.push(copy);
    config.personas.push(Persona {
        name: "Ada".to_owned(),
        display_name: "Ada".to_owned(),
        description: String::new(),
    });
    let saved = config.to_value();
    assert_eq!(saved["personas"], json!([{"name": "Ada", "description": ""}]));
    assert_eq!(
        saved["instruct_templates"],
        json!([{
            "name": "My ChatML",
            "stop_sequence": "<|im_end|>",
            "wrap_sequences_with_newlines": true,
            "user_prefix": "<|im_start|>user",
            "user_suffix": "<|im_end|>\n",
            "assistant_prefix": "<|im_start|>assistant",
            "assistant_suffix": "<|im_end|>\n",
            "system_prefix": "<|im_start|>system",
            "system_suffix": "<|im_end|>\n",
            "story_string_prefix": "<|im_start|>system",
            "story_string_suffix": "<|im_end|>\n"
        }])
    );
    let loaded = load(saved).unwrap();
    let copy = loaded.instruct_templates.iter().find(|t| t.name == "My ChatML").unwrap();
    assert_eq!(copy.stop_sequence, Some(StopSequence::Text("<|im_end|>".to_owned())));
    config.connection_presets.push(ConnectionPreset {
        name: "New".to_owned(),
        provider: koboldcpp::KEY,
        protocol: Protocol::TextCompletions,
        address: None,
        account: None,
        port: None,
        model: None,
        context_size: None,
        context_size_auto_update: false,
        model_providers: Vec::new(),
        model_quantizations: Vec::new(),
        allow_fallback_providers: true,
    });
    assert_eq!(
        config.to_value()["connection_presets"],
        json!([{"name": "New", "provider": "koboldcpp", "protocol": "text_completions"}]),
        "a preset built in code, its required keys alone"
    );
}

#[test]
fn a_display_name_reads_as_the_library_name_until_one_is_set_apart() {
    let config = load(json!({
        "personas": [{"name": "Ada", "description": ""}],
        "characters": [
            {"name": "Ivy", "description": "", "personality": "Shy.", "scenario": "Tea."},
            {"name": "Nyx", "display_name": "Night", "description": ""}
        ]
    }))
    .unwrap();
    assert_eq!(
        config.personas.iter().map(|persona| persona.display_name.as_str()).collect::<Vec<_>>(),
        ["Ada", "User"]
    );
    let saved = config.to_value();
    assert_eq!(saved["characters"][1], json!({"name": "Nyx", "display_name": "Night", "description": ""}));
    assert_eq!(keys(&saved["characters"][0]), ["name", "description", "personality", "scenario"], "the rest in order");
    let (error, path) = error_path(json!({"personas": [{"name": "Ada", "display_name": " ", "description": ""}]}));
    assert!(matches!(error, Error::InvalidValue { reason: Refusal::Required, .. }), "{error:?}");
    assert_eq!(path, "config.personas[0].display_name");
}

#[test]
fn the_display_name_follows_the_library_name_while_the_two_match() {
    let display = |config: &Config, name: &str| {
        config.personas.iter().find(|persona| persona.name == name).unwrap().display_name.clone()
    };
    let mut config = Config::default();
    config.update_item(Kind::Persona, "User", &map(json!({"display_name": "Mike"}))).unwrap();
    config.create_item(Kind::Persona, None, "Ada", &Map::new()).unwrap();
    assert_eq!(display(&config, "Ada"), "Ada", "a new item's display name is its name");
    config.rename_item(Kind::Persona, "Ada", "Bea").unwrap();
    assert_eq!(display(&config, "Bea"), "Bea");
    config.create_item(Kind::Persona, Some("Bea"), "Cat", &Map::new()).unwrap();
    assert_eq!(display(&config, "Cat"), "Cat", "a copy of an item whose names match");
    config.create_item(Kind::Persona, Some("User"), "Dot", &Map::new()).unwrap();
    assert_eq!(display(&config, "Dot"), "Mike", "a copy of an item whose names differ");
    config.rename_item(Kind::Persona, "Dot", "Eve").unwrap();
    assert_eq!(display(&config, "Eve"), "Mike");
}

#[test]
fn named_vectors_sort_case_insensitively_at_load() {
    let persona = |name: &str| json!({"name": name, "description": ""});
    let config = load(json!({"personas": [
        persona("bob"),
        persona("Alice"),
        persona("carol"),
    ]}))
    .unwrap();
    let names: Vec<&str> = config.personas.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["Alice", "bob", "carol", "User"]);
    let names: Vec<&str> = config.instruct_templates.iter().map(|t| t.name.as_str()).collect();
    let mut sorted = names.clone();
    sorted.sort_by_key(|name| name.to_lowercase());
    assert_eq!(names, sorted);
}

#[test]
fn code_owned_nodes_are_never_written() {
    let config = Config::default();
    assert_eq!(config.providers, builtin::providers());
    assert_eq!(config.sampler_defaults.text_completions.temperature, 1.0);
    let saved = config.to_value();
    assert!(saved.get("providers").is_none());
    assert!(saved.get("sampler_defaults").is_none());
}

#[test]
fn unknown_keys_are_errors_at_every_level() {
    let row_template = json!({
        "name": "t",
        "rows": [{"section": "persona", "color": "red"}]
    });
    let cases = [
        (json!({"future": 1}), "config.future"),
        (json!({"backend": {"retries": 3}}), "config.backend.retries"),
        (json!({"ui": {"message_font_size": "large"}}), "config.ui.message_font_size"),
        (json!({"personas": [{"name": "Ada", "description": "", "mood": "happy"}]}), "config.personas[0].mood"),
        (json!({"instruct_templates": [{"name": "ChatML", "id": ""}]}), "config.instruct_templates[0].id"),
        (
            json!({"sampler_presets": {"text_completions": [
                {"name": "tc", "temperature": 1, "top_z": 0}
            ]}}),
            "config.sampler_presets.text_completions[0].top_z",
        ),
        (json!({"context_templates": [row_template]}), "config.context_templates[0].rows[0].color"),
        (json!({"sampler_presets": {"other": []}}), "config.sampler_presets.other"),
        (
            json!({"connection_presets": [kobold_preset(json!({"legacy": true}))]}),
            "config.connection_presets[0].legacy",
        ),
        (json!({"defaults": {"leaf": "t"}}), "config.defaults.leaf"),
        (
            json!({"defaults": {"samplers": {"chat_completions": {"hidden": []}}}}),
            "config.defaults.samplers.chat_completions.hidden",
        ),
        (
            json!({"defaults": {"prompt": {"instruct_template": {"overrides": {}}}}}),
            "config.defaults.prompt.instruct_template.overrides",
        ),
        (
            json!({"defaults": {"participants": {"persona": {"overrides": {"mood": "x"}}}}}),
            "config.defaults.participants.persona.overrides.mood",
        ),
        (
            json!({"defaults": {"connection": {"overrides": {"name": "x"}}}}),
            "config.defaults.connection.overrides.name",
        ),
    ];
    for (file, expected) in cases {
        let (error, path) = error_path(file);
        assert!(matches!(error, Error::UnknownKey { .. }), "{error}");
        assert_eq!(path, expected);
    }
}

#[test]
fn connection_presets_persist_only_their_provider_fields() {
    let mut config = load(json!({"connection_presets": [
        kobold_preset(json!({"port": 5001, "api_key": "  "})),
        {
            "name": "Router",
            "provider": "openrouter",
            "protocol": "chat_completions",
            "model": "some/model",
            "allow_fallback_providers": false
        }
    ]}))
    .unwrap();
    let local = &config.connection_presets[0];
    assert_eq!(local.provider, koboldcpp::KEY);
    assert_eq!(local.protocol, Protocol::TextCompletions);
    assert_eq!(local.account, None);
    assert_eq!(local.model, None);
    config.connection_presets[0].model = Some("not persisted".to_owned());
    config.connection_presets[0].context_size = Some(8192);
    let saved = config.to_value();
    assert_eq!(
        saved["connection_presets"][0],
        json!({
            "name": "Local",
            "provider": "koboldcpp",
            "protocol": "text_completions",
            "port": 5001,
            "context_size": 8192
        })
    );
    assert_eq!(
        keys(&saved["connection_presets"][1]),
        ["name", "provider", "protocol", "model", "allow_fallback_providers"]
    );
}

#[test]
fn numbers_keep_their_types() {
    let config = load(json!({"sampler_presets": {"text_completions": [
        {"name": "tc", "temperature": 1, "dry_multiplier": 2.0}
    ]}}))
    .unwrap();
    let samplers = &config.sampler_presets.text_completions[0].samplers;
    assert_eq!(samplers.temperature, 1.0);
    assert_eq!(samplers.dry_multiplier, 2.0);
    let saved = config.to_value();
    assert_eq!(saved["sampler_presets"]["text_completions"][0]["dry_multiplier"], json!(2));
    let (_, path) = error_path(json!({"backend": {"read_timeout": 60.0}}));
    assert_eq!(path, "config.backend.read_timeout");
}

#[test]
fn invalid_values_name_their_path() {
    let cases = [
        (json!({"backend": {"connect_timeout": 0}}), "config.backend.connect_timeout"),
        (json!({"backend": "fast"}), "config.backend"),
        (json!({"ui": {"color_scheme": "red"}}), "config.ui.color_scheme"),
        (json!({"ui": {"reasoning_display": "always-expanded"}}), "config.ui.reasoning_display"),
        (json!({"ui": {"message_timing_display": "tooltip"}}), "config.ui.message_timing_display"),
        (json!({"ui": {"render_markdown": "yes"}}), "config.ui.render_markdown"),
        (json!({"ui": []}), "config.ui"),
        (json!({"sampler_globals": {"banned_tokens": [1]}}), "config.sampler_globals.banned_tokens"),
        (json!({"connection_presets": [kobold_preset(json!({"port": 70000}))]}), "config.connection_presets[0].port"),
        (
            json!({"connection_presets": [kobold_preset(json!({"protocol": "text-completions"}))]}),
            "config.connection_presets[0].protocol",
        ),
        (
            json!({"connection_presets": [kobold_preset(json!({"provider": "ollama"}))]}),
            "config.connection_presets[0].provider",
        ),
        (
            json!({"sampler_presets": {"chat_completions": [
                {"name": "cc", "logit_bias": {"42": 101}}
            ]}}),
            "config.sampler_presets.chat_completions[0].logit_bias",
        ),
        (
            json!({"context_templates": [
                {"name": "t", "rows": [{"section": "persona", "enabled": "yes"}]}
            ]}),
            "config.context_templates[0].rows[0].enabled",
        ),
        (json!({"personas": [{"name": 7}]}), "config.personas[0].name"),
        (json!({"personas": {}}), "config.personas"),
        (json!({"defaults": []}), "config.defaults"),
        (json!({"defaults": {"connection": {"preset": "Nowhere"}}}), "config.defaults.connection.preset"),
        (
            json!({"defaults": {"participants": {"character": {"preset": null}}}}),
            "config.defaults.participants.character.preset",
        ),
        (
            json!({"defaults": {"samplers": {"text_completions": {"overrides": {"top_p": 2}}}}}),
            "config.defaults.samplers.text_completions.overrides.top_p",
        ),
    ];
    for (file, expected) in cases {
        let (error, path) = error_path(file);
        assert!(matches!(error, Error::InvalidValue { .. }), "{error}");
        assert_eq!(path, expected);
    }
}

#[test]
fn version_other_than_zero_is_invalid() {
    for version in [json!(11), json!(1), json!("0"), json!(null)] {
        let (error, path) = error_path(json!({"version": version}));
        assert!(matches!(error, Error::InvalidValue { .. }));
        assert_eq!(path, "config.version");
    }
    assert_eq!(load(json!({})).unwrap().version, 0);
    assert_eq!(Config::default().to_value()["version"], 0);
}

#[test]
fn missing_required_keys_are_errors() {
    let cases = [
        (json!({"personas": [{"name": "Ada"}]}), "config.personas[0].description"),
        (json!({"system_prompts": [{"content": "Hi."}]}), "config.system_prompts[0].name"),
        (
            json!({"context_templates": [{"name": "t", "rows": [{"prefix": ""}]}]}),
            "config.context_templates[0].rows[0].section",
        ),
        (
            json!({"connection_presets": [{"name": "x", "provider": "koboldcpp"}]}),
            "config.connection_presets[0].protocol",
        ),
    ];
    for (file, expected) in cases {
        let (error, path) = error_path(file);
        assert!(matches!(error, Error::MissingKey { .. }), "{error}");
        assert_eq!(path, expected);
    }
}

#[test]
fn duplicate_names_within_a_vector_are_errors() {
    let (error, path) = error_path(json!({"system_prompts": [
        {"name": "Mine"},
        {"name": "Mine", "content": "Other."}
    ]}));
    assert!(matches!(error, Error::DuplicateName { .. }), "{error}");
    assert_eq!(path, "config.system_prompts[1].name");
    let (error, path) = error_path(json!({"instruct_templates": [
        {"name": "ChatML"},
        {"name": "ChatML", "user_prefix": "x"}
    ]}));
    assert!(matches!(error, Error::DuplicateName { .. }), "{error}");
    assert_eq!(path, "config.instruct_templates[1].name");
    let ok = json!({
        "system_prompts": [{"name": "Same"}],
        "personas": [{"name": "Same", "description": ""}]
    });
    assert!(load(ok).is_ok());
}

#[test]
fn connection_preset_keys_outside_the_provider_field_set_are_errors() {
    let cases = [
        (kobold_preset(json!({"model": "x"})), "config.connection_presets[0].model"),
        (
            kobold_preset(json!({"allow_fallback_providers": true})),
            "config.connection_presets[0].allow_fallback_providers",
        ),
        (
            json!({
                "name": "Router",
                "provider": "openrouter",
                "protocol": "chat_completions",
                "address": "localhost"
            }),
            "config.connection_presets[0].address",
        ),
    ];
    for (preset, expected) in cases {
        let (error, path) = error_path(json!({"connection_presets": [preset]}));
        assert!(matches!(error, Error::UnknownKey { .. }), "{error}");
        assert_eq!(path, expected);
    }
}

#[test]
fn parse_errors_and_non_object_roots_are_reported() {
    let dir = scratch::dir("parse");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("ashyo.json");
    fs::write(&path, "{").unwrap();
    assert!(matches!(Config::load(&path), Err(Error::Parse(_))));
    assert_eq!(error_path(json!([])).1, "config");
}

fn api_key(value: &str) -> Value {
    json!({"type": "api_key", "api_key": value})
}

fn all_keys(value: &Value) -> Vec<String> {
    match value {
        Value::Object(object) => {
            object.iter().flat_map(|(key, value)| std::iter::once(key.clone()).chain(all_keys(value))).collect()
        }
        Value::Array(items) => items.iter().flat_map(all_keys).collect(),
        _ => Vec::new(),
    }
}

#[test]
fn a_presets_api_key_becomes_an_account_its_preset_names() {
    use ashyo::provider::openrouter;
    use ashyo::runtime::Runtime;
    let router = |name: &str, key: &str| {
        json!({"name": name, "provider": "openrouter", "protocol": "chat_completions",
               "api_key": key})
    };
    let text = json!({
        "connection_presets": [
            router("Router  One", "shared"),
            router("Router Two", "shared"),
            router("Clash", "own"),
            kobold_preset(json!({"api_key": "local"})),
            {"name": "Blank", "provider": "koboldcpp", "protocol": "text_completions",
             "api_key": "  "}
        ],
        "defaults": {"connection": {"preset": "Clash", "overrides": {"api_key": "defaults"}}}
    })
    .to_string();
    let paths = scratch::paths("held-keys");
    fs::create_dir_all(paths.config_file.parent().unwrap()).unwrap();
    fs::write(&paths.config_file, &text).unwrap();
    let file = &paths.credentials_file;
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let seeded = json!({"version": 1, "accounts": {"openrouter": {"Clash": api_key("taken")}}});
    fs::write(file, seeded.to_string()).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();

    let check = |runtime: &Runtime| {
        let config = runtime.config();
        let account = |name: &str| {
            let preset = config.connection_presets.iter().find(|p| p.name == name);
            preset.unwrap().account.clone()
        };
        assert_eq!(account("Router  One").as_deref(), Some("Router One"));
        assert_eq!(account("Router Two").as_deref(), Some("Router One"), "one key, one account");
        assert_eq!(account("Clash").as_deref(), Some("Clash-2"), "a clash suffixed");
        assert_eq!(account("Local").as_deref(), Some("Local"));
        assert_eq!(account("Blank"), None, "a blank key moves nowhere");
        let overrides = &config.defaults.connection.overrides;
        assert_eq!(overrides.get("account"), Some(&json!("Defaults")));
        assert!(!overrides.contains_key("api_key"));
        assert_eq!(runtime.accounts(openrouter::KEY).unwrap(), ["Clash", "Clash-2", "Defaults", "Router One"]);
        assert_eq!(runtime.accounts(koboldcpp::KEY).unwrap(), ["Local"]);
        let key = |provider, name| runtime.api_key(provider, name).unwrap().unwrap();
        assert_eq!(key(openrouter::KEY, "Router One"), "shared");
        assert_eq!(key(openrouter::KEY, "Clash"), "taken");
        assert_eq!(key(openrouter::KEY, "Clash-2"), "own");
        assert_eq!(key(openrouter::KEY, "Defaults"), "defaults");
        assert_eq!(key(koboldcpp::KEY, "Local"), "local");
    };
    let runtime = scratch::prepare(paths.clone());
    check(&runtime);
    assert_eq!(fs::read_to_string(&paths.config_file).unwrap(), text, "the config is not rewritten by the load");
    drop(runtime);
    let runtime = scratch::prepare(paths.clone());
    check(&runtime);
    assert_eq!(runtime.accounts(openrouter::KEY).unwrap().len(), 4, "a second load moves nothing again");
    runtime.update_ui(&serde_json::Map::new()).unwrap();
    let saved: Value = serde_json::from_str(&fs::read_to_string(&paths.config_file).unwrap()).unwrap();
    assert!(!all_keys(&saved).contains(&"api_key".to_owned()), "{saved}");
    assert_eq!(saved["connection_presets"][1]["account"], "Clash-2");
    drop(runtime);
    check(&scratch::prepare(paths));
}

#[test]
fn a_lore_book_writes_its_name_and_the_entry_fields_it_changed() {
    let book = json!({"name": "World", "entries": [{"keys": ["mill"], "content": "It burned."}, {}]});
    let nyx = json!({"name": "Nyx", "description": "A courier.", "lore_book": "World"});
    let value = json!({"version": 0, "characters": [nyx], "lore_books": [book]});
    assert_eq!(round_trip(value.clone()), value);
    let config = load(value).unwrap();
    let world = config.lore_book("World").unwrap();
    assert_eq!((world.scan_depth, world.entries[1].insertion_order, world.entries[1].enabled), (2, 100, true));
    let (error, path) = error_path(json!({"characters": [nyx], "lore_books": [{"name": "Other"}]}));
    assert!(matches!(error, Error::InvalidValue { reason: Refusal::WrongType, .. }));
    assert_eq!(path, "config.characters[0].lore_book", "a character naming a missing book is refused");
    let (_, path) = error_path(json!({"lore_books": [{"name": "World", "scan_depth": -1}]}));
    assert_eq!(path, "config.lore_books[0].scan_depth");
}

#[test]
fn a_book_s_characters_follow_its_rename_and_lose_it_at_its_deletion() {
    let mut config = Config::default();
    config.create_item(Kind::LoreBook, None, "World", &Map::new()).unwrap();
    let error = config.update_item(Kind::Character, "Assistant", &map(json!({"lore_book": "Other"}))).unwrap_err();
    assert_eq!(error.to_string(), "No lore book is named \"Other\".");
    config.update_item(Kind::Character, "Assistant", &map(json!({"lore_book": "World"}))).unwrap();
    config.create_item(Kind::Character, Some("Assistant"), "Nyx", &Map::new()).unwrap();
    let books = |config: &Config| -> Vec<Option<String>> {
        config.characters.iter().map(|character| character.lore_book.clone()).collect()
    };
    config.rename_item(Kind::LoreBook, "World", "Realm").unwrap();
    assert_eq!(books(&config), [Some("Realm".to_owned()), Some("Realm".to_owned())], "several share a book");
    config.delete_item(Kind::LoreBook, "Realm").unwrap();
    assert_eq!(books(&config), [None, None]);
}

#[test]
fn a_chat_cannot_override_its_character_s_book() {
    let mut config = Config::default();
    config.create_item(Kind::LoreBook, None, "World", &Map::new()).unwrap();
    let mut chat = Chat::new(None);
    let error = chat.set_setting(&config, Kind::Character, "lore_book", &json!("World")).unwrap_err();
    assert_eq!(error.to_string(), "Cannot override config key \"lore_book\".");
    let defaults = json!({"participants": {"character": {"overrides": {"lore_book": "World"}}}});
    let value = json!({"lore_books": [{"name": "World"}], "defaults": defaults});
    let (_, path) = error_path(value);
    assert_eq!(path, "config.defaults.participants.character.overrides.lore_book");
}

#[test]
fn an_entry_edit_changes_that_entry_and_refuses_a_bad_value_by_its_label() {
    let mut config = Config::default();
    let entries = json!([{"content": "One."}, {"content": "Two."}]);
    config.create_item(Kind::LoreBook, None, "World", &map(json!({"entries": entries}))).unwrap();
    config.update_lore_entry("World", 1, &map(json!({"keys": ["mill"], "priority": 4}))).unwrap();
    let world = config.lore_book("World").unwrap();
    assert_eq!((world.entries[1].keys.clone(), world.entries[1].priority), (vec!["mill".to_owned()], Some(4)));
    assert_eq!(world.entries[0].content, "One.");
    let refusal = |config: &mut Config, index: usize, values: Value| {
        let error = config.update_lore_entry("World", index, &map(values)).unwrap_err();
        ashyo::runtime::Error::from(error).to_string()
    };
    assert_eq!(refusal(&mut config, 0, json!({"priority": "high"})), "Priority must be an integer.");
    assert_eq!(
        refusal(&mut config, 0, json!({"position": "middle"})),
        "Position must be one of: before_char, after_char."
    );
    assert_eq!(refusal(&mut config, 2, json!({"priority": 1})), "This lore book has no entry 3.");
}

#[test]
fn keys_split_at_commas_outside_a_regular_expression() {
    assert_eq!(split_keys(" mill, old road ,,  "), ["mill", "old road"]);
    assert_eq!(split_keys("/a{1,3}/i, b, /x,y/"), ["/a{1,3}/i", "b", "/x,y/"]);
    assert_eq!(split_keys("/path/x, y"), ["/path/x", "y"], "a slash pair followed by text is no expression");
    assert_eq!(join_keys(split_keys("/a{1,3}/i, b").iter().map(String::as_str)), "/a{1,3}/i, b");
}
