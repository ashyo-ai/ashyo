use std::fs;
use std::path::PathBuf;

use ashyo::config::{
    Config, ConnectionPreset, Error, InstructTemplate, Meta, Protocol, StopSequence, builtin,
};
use serde_json::{Value, json};

const KOBOLDCPP: &str = "201647b9-06eb-4ed2-818d-158551c4a8d1";
const OPENROUTER: &str = "41ccc35f-bbad-4961-9e31-a063ea42800d";
const CHATML: &str = "43d87983-bdd8-4d77-9649-037e424c92a4";
const USER_ID: &str = "0b0b3d6e-1c1f-4c55-9a64-3f5f3c3f0a01";
const USER_ID_2: &str = "0b0b3d6e-1c1f-4c55-9a64-3f5f3c3f0a02";

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    dir
}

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

fn find<'a>(array: &'a Value, id: &str) -> &'a Value {
    array
        .as_array()
        .unwrap()
        .iter()
        .find(|element| element["id"] == id)
        .unwrap()
}

fn keys(value: &Value) -> Vec<&str> {
    value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect()
}

fn minimal() -> Value {
    let named = |items: Vec<(String, String)>| -> Value {
        items
            .into_iter()
            .map(|(id, name)| json!({"id": id, "name": name}))
            .collect()
    };
    let mut instruct: Vec<(String, String)> = builtin::instruct_templates()
        .into_iter()
        .map(|t| (t.id, t.name))
        .collect();
    instruct.sort_by_key(|(_, name)| name.to_lowercase());
    json!({
        "version": 0,
        "backend": {"id": "6ae448ba-9e21-4734-9bc6-04ceac8b522e"},
        "context": {"id": "cbbaa9af-50c0-4864-9d50-e0b3859c0ecc"},
        "connection_presets": [],
        "sampler_globals": {"id": "e61f6d77-46ed-44e1-901b-067c06400c74"},
        "sampler_presets": {"text_completions": [], "chat_completions": []},
        "context_templates": [{
            "id": builtin::DEFAULT_CONTEXT_TEMPLATE_ID,
            "name": "Default",
            "rows": [
                {"section": "system_prompt"},
                {"section": "lore_early"},
                {"section": "persona"},
                {"section": "character"},
                {"section": "scenario"},
                {"section": "lore_late"}
            ]
        }],
        "instruct_templates": named(instruct),
        "system_prompts": [{"id": builtin::DEFAULT_SYSTEM_PROMPT_ID, "name": "Default"}],
        "personas": [{
            "id": builtin::DEFAULT_PERSONA_ID,
            "name": "User",
            "description": "A curious human."
        }],
        "characters": [{
            "id": builtin::DEFAULT_CHARACTER_ID,
            "name": "Assistant",
            "description": "The assistant gives helpful, detailed, and polite answers to the human's questions."
        }]
    })
}

fn kobold_preset(extra: Value) -> Value {
    let mut preset = json!({
        "id": USER_ID,
        "name": "Local",
        "provider": KOBOLDCPP,
        "protocol": "text_completions"
    });
    preset
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    preset
}

#[test]
fn missing_file_yields_defaults_and_writes_nothing() {
    let dir = scratch("missing");
    let path = dir.join("ashyo.json");
    let config = Config::load(&path).unwrap();
    assert_eq!(config, Config::default());
    assert!(!dir.exists());
}

#[test]
fn load_never_rewrites_the_file() {
    let dir = scratch("no_rewrite");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("ashyo.json");
    let text = r#"{"backend": {"read_timeout": 60}}"#;
    fs::write(&path, text).unwrap();
    let config = Config::load(&path).unwrap();
    assert_eq!(config.backend.read_timeout, 60);
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn defaults_save_as_the_minimal_document_and_load_back_equal() {
    let config = Config::default();
    assert_eq!(config.to_value(), minimal());
    assert_eq!(keys(&config.to_value()), keys(&minimal()));
    assert_eq!(load(minimal()).unwrap(), config);
    assert_eq!(load(json!({})).unwrap(), config);
}

#[test]
fn save_writes_pretty_sparse_json_atomically() {
    let dir = scratch("save");
    let path = dir.join("nested").join("ashyo.json");
    let mut config = Config::default();
    config.backend.connect_timeout = 10;
    config.save(&path).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("{\n  \"version\": 0,\n  \"backend\": {\n    \"id\""));
    assert!(text.ends_with("\n}"));
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    assert_eq!(
        Config::load(&path).unwrap(),
        load(config.to_value()).unwrap()
    );
}

#[test]
fn customized_scalar_round_trips_alone() {
    let mut config = Config::default();
    config.backend.read_timeout = 60;
    let chatml = config
        .instruct_templates
        .iter_mut()
        .find(|t| t.id == CHATML)
        .unwrap();
    chatml.user_prefix = "<|user|>".to_owned();
    let saved = config.to_value();
    assert_eq!(
        saved["backend"],
        json!({"id": "6ae448ba-9e21-4734-9bc6-04ceac8b522e", "read_timeout": 60})
    );
    assert_eq!(
        find(&saved["instruct_templates"], CHATML),
        &json!({"id": CHATML, "name": "ChatML", "user_prefix": "<|user|>"})
    );
    let loaded = load(saved.clone()).unwrap();
    assert_eq!(loaded.backend.read_timeout, 60);
    assert_eq!(loaded.to_value(), saved);
}

#[test]
fn customization_equal_to_default_survives() {
    let file = json!({
        "backend": {"connect_timeout": 30},
        "instruct_templates": [{"id": CHATML, "name": "ChatML", "stop_sequence": "<|im_end|>"}],
        "sampler_presets": {"text_completions": [
            {"id": USER_ID, "name": "tc", "temperature": 1, "top_p": 0.95}
        ]}
    });
    let config = load(file).unwrap();
    assert!(config.backend.meta.customized.contains("connect_timeout"));
    let saved = config.to_value();
    assert_eq!(saved["backend"]["connect_timeout"], 30);
    assert_eq!(
        find(&saved["instruct_templates"], CHATML)["stop_sequence"],
        "<|im_end|>"
    );
    assert_eq!(
        saved["sampler_presets"]["text_completions"][0],
        json!({"id": USER_ID, "name": "tc", "temperature": 1, "top_p": 0.95})
    );
    assert_eq!(round_trip(saved.clone()), saved);
}

#[test]
fn removing_a_customization_resumes_tracking_the_default() {
    let mut config = load(json!({"backend": {"connect_timeout": 30}})).unwrap();
    config.backend.meta.customized.remove("connect_timeout");
    assert_eq!(keys(&config.to_value()["backend"]), ["id"]);
}

#[test]
fn absent_scalars_take_defaults_and_built_ins_are_seeded() {
    let config = load(json!({
        "backend": {"read_timeout": 5},
        "personas": [{"id": USER_ID, "name": "Ada", "description": "Me."}]
    }))
    .unwrap();
    assert_eq!(config.backend.connect_timeout, 30);
    assert_eq!(config.personas.len(), 2);
    assert!(
        config
            .personas
            .iter()
            .any(|p| p.id == builtin::DEFAULT_PERSONA_ID)
    );
    assert_eq!(
        config.instruct_templates.len(),
        builtin::instruct_templates().len()
    );
}

#[test]
fn built_in_in_file_fills_absent_keys_from_its_shipped_values() {
    let config = load(json!({"instruct_templates": [{"id": CHATML}]})).unwrap();
    let chatml = config
        .instruct_templates
        .iter()
        .find(|t| t.id == CHATML)
        .unwrap();
    let shipped = builtin::instruct_templates()
        .into_iter()
        .find(|t| t.id == CHATML)
        .unwrap();
    assert_eq!(chatml, &shipped);
}

#[test]
fn user_items_sparsify_against_schema_defaults_and_built_ins_against_shipped_values() {
    let mut config = Config::default();
    let shipped = config
        .instruct_templates
        .iter()
        .find(|t| t.id == CHATML)
        .unwrap()
        .clone();
    let copy = InstructTemplate {
        id: USER_ID.to_owned(),
        name: "My ChatML".to_owned(),
        meta: Meta::default(),
        ..shipped
    };
    config.instruct_templates.push(copy);
    let saved = config.to_value();
    assert_eq!(
        keys(find(&saved["instruct_templates"], CHATML)),
        ["id", "name"]
    );
    assert_eq!(
        find(&saved["instruct_templates"], USER_ID),
        &json!({
            "id": USER_ID,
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
        })
    );
    let loaded = load(saved).unwrap();
    let copy = loaded
        .instruct_templates
        .iter()
        .find(|t| t.id == USER_ID)
        .unwrap();
    assert_eq!(
        copy.stop_sequence,
        Some(StopSequence::Text("<|im_end|>".to_owned()))
    );
}

#[test]
fn named_vectors_sort_case_insensitively_at_load() {
    let persona = |id: &str, name: &str| json!({"id": id, "name": name, "description": ""});
    let config = load(json!({"personas": [
        persona(USER_ID, "bob"),
        persona(USER_ID_2, "Alice"),
        persona("0b0b3d6e-1c1f-4c55-9a64-3f5f3c3f0a03", "carol"),
    ]}))
    .unwrap();
    let names: Vec<&str> = config.personas.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["Alice", "bob", "carol", "User"]);
    let names: Vec<&str> = config
        .instruct_templates
        .iter()
        .map(|t| t.name.as_str())
        .collect();
    let mut sorted = names.clone();
    sorted.sort_by_key(|name| name.to_lowercase());
    assert_eq!(names, sorted);
}

#[test]
fn non_persistent_nodes_load_from_the_file_and_are_never_written() {
    let config = load(json!({
        "providers": [
            {"id": KOBOLDCPP, "port": 5002},
            {
                "id": USER_ID,
                "key": "koboldcpp",
                "category": "self_hosted",
                "address": "10.0.0.2",
                "endpoints": [{"intent": "text_completions", "path": "generate"}]
            }
        ],
        "sampler_defaults": {"text_completions": {"temperature": 0.5}},
        "connection_presets": [kobold_preset(json!({"id": USER_ID_2, "provider": USER_ID}))]
    }))
    .unwrap();
    let ids: Vec<&str> = config.providers.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, [KOBOLDCPP, USER_ID, OPENROUTER]);
    let kobold = &config.providers[0];
    assert_eq!(kobold.port, Some(5002));
    assert_eq!(kobold.endpoints, builtin::providers()[0].endpoints);
    assert_eq!(config.providers[1].endpoints[0].path, "generate");
    assert_eq!(
        config
            .sampler_defaults
            .text_completions
            .samplers
            .temperature,
        0.5
    );
    assert_eq!(
        config.sampler_defaults.text_completions.samplers.top_p,
        0.95
    );
    let saved = config.to_value();
    assert!(saved.get("providers").is_none());
    assert!(saved.get("sampler_defaults").is_none());
    assert_eq!(saved["connection_presets"][0]["provider"], USER_ID);
    assert_eq!(keys(&Config::default().to_value()), keys(&minimal()));

    let (error, path) = error_path(json!({"providers": [{"id": KOBOLDCPP, "port": 0}]}));
    assert!(matches!(error, Error::InvalidValue { .. }), "{error}");
    assert_eq!(path, "config.providers[0].port");
    let (error, path) = error_path(json!({"providers": [{"id": USER_ID, "key": "koboldcpp"}]}));
    assert!(matches!(error, Error::MissingKey { .. }), "{error}");
    assert_eq!(path, "config.providers[0].category");
    let (error, path) = error_path(json!({
        "sampler_defaults": {"chat_completions": {"id": builtin::DEFAULT_PERSONA_ID}}
    }));
    assert!(matches!(error, Error::DuplicateId { .. }), "{error}");
    assert_eq!(path, "config.sampler_defaults.chat_completions.id");
}

#[test]
fn unknown_keys_round_trip() {
    let file = json!({
        "future": {"a": 1},
        "backend": {"id": "6ae448ba-9e21-4734-9bc6-04ceac8b522e", "retries": 3},
        "sampler_presets": {"text_completions": [], "chat_completions": [], "other": []},
        "context_templates": [{
            "id": builtin::DEFAULT_CONTEXT_TEMPLATE_ID,
            "name": "Default",
            "rows": [{"section": "persona", "color": "red"}],
            "mode": "x"
        }],
        "personas": [{"id": USER_ID_2, "name": "Ada", "description": "", "mood": "happy"}],
        "connection_presets": [kobold_preset(json!({"legacy": true}))]
    });
    let saved = round_trip(file);
    assert_eq!(saved["future"], json!({"a": 1}));
    assert_eq!(saved["backend"]["retries"], 3);
    assert_eq!(saved["sampler_presets"]["other"], json!([]));
    let template = &saved["context_templates"][0];
    assert_eq!(template["mode"], "x");
    assert_eq!(
        template["rows"],
        json!([{"section": "persona", "color": "red"}])
    );
    assert_eq!(find(&saved["personas"], USER_ID_2)["mood"], "happy");
    assert_eq!(saved["connection_presets"][0]["legacy"], true);
    assert_eq!(keys(&saved)[..11], keys(&minimal())[..]);
    assert_eq!(keys(&saved)[11], "future");
    assert_eq!(round_trip(saved.clone()), saved);
}

#[test]
fn connection_presets_persist_only_their_provider_fields() {
    let mut config = load(json!({"connection_presets": [
        kobold_preset(json!({"port": 5001, "api_key": "  "})),
        {
            "id": USER_ID_2,
            "name": "Router",
            "provider": OPENROUTER,
            "protocol": "chat_completions",
            "model": "some/model",
            "allow_fallback_providers": false
        }
    ]}))
    .unwrap();
    let local = &config.connection_presets[0];
    assert_eq!(local.protocol, Protocol::TextCompletions);
    assert_eq!(local.api_key, None);
    assert_eq!(local.model, None);
    config.connection_presets[0].model = Some("ignored".to_owned());
    config.connection_presets[0].context_size = Some(8192);
    let saved = config.to_value();
    assert_eq!(
        saved["connection_presets"][0],
        json!({
            "id": USER_ID,
            "name": "Local",
            "provider": KOBOLDCPP,
            "protocol": "text_completions",
            "port": 5001,
            "api_key": null,
            "context_size": 8192
        })
    );
    assert_eq!(
        keys(&saved["connection_presets"][1]),
        [
            "id",
            "name",
            "provider",
            "protocol",
            "model",
            "allow_fallback_providers"
        ]
    );
}

#[test]
fn numbers_keep_their_types() {
    let config = load(json!({"sampler_presets": {"text_completions": [
        {"id": USER_ID, "name": "tc", "temperature": 1, "dry_multiplier": 2.0}
    ]}}))
    .unwrap();
    let samplers = &config.sampler_presets.text_completions[0].samplers;
    assert_eq!(samplers.temperature, 1.0);
    assert_eq!(samplers.dry_multiplier, 2.0);
    let saved = config.to_value();
    assert_eq!(
        saved["sampler_presets"]["text_completions"][0]["dry_multiplier"],
        json!(2)
    );
    let (_, path) = error_path(json!({"backend": {"read_timeout": 60.0}}));
    assert_eq!(path, "config.backend.read_timeout");
}

#[test]
fn invalid_values_name_their_path() {
    let cases = [
        (
            json!({"backend": {"connect_timeout": 0}}),
            "config.backend.connect_timeout",
        ),
        (json!({"backend": "fast"}), "config.backend"),
        (
            json!({"context": {"id": "not-a-uuid"}}),
            "config.context.id",
        ),
        (
            json!({"connection_presets": [kobold_preset(json!({"port": 70000}))]}),
            "config.connection_presets[0].port",
        ),
        (
            json!({"connection_presets": [kobold_preset(json!({"protocol": "text-completions"}))]}),
            "config.connection_presets[0].protocol",
        ),
        (
            json!({"sampler_presets": {"chat_completions": [
                {"id": USER_ID, "name": "cc", "logit_bias": {"42": 101}}
            ]}}),
            "config.sampler_presets.chat_completions[0].logit_bias",
        ),
        (
            json!({"context_templates": [
                {"id": USER_ID, "name": "t", "rows": [{"section": "persona", "enabled": "yes"}]}
            ]}),
            "config.context_templates[0].rows[0].enabled",
        ),
        (json!({"personas": {}}), "config.personas"),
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
        (
            json!({"personas": [{"id": USER_ID, "name": "Ada"}]}),
            "config.personas[0].description",
        ),
        (
            json!({"system_prompts": [{"name": "Mine"}]}),
            "config.system_prompts[0].id",
        ),
        (
            json!({"context_templates": [{"id": USER_ID, "name": "t", "rows": [{"prefix": ""}]}]}),
            "config.context_templates[0].rows[0].section",
        ),
        (
            json!({"connection_presets": [{"id": USER_ID, "name": "x", "provider": KOBOLDCPP}]}),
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
fn duplicate_ids_are_errors() {
    let persona = |name: &str| json!({"id": USER_ID, "name": name, "description": ""});
    let (error, path) = error_path(json!({
        "personas": [persona("A")],
        "characters": [persona("B")]
    }));
    assert!(matches!(error, Error::DuplicateId { .. }), "{error}");
    assert_eq!(path, "config.characters[0].id");
    let (error, path) = error_path(json!({
        "system_prompts": [{"id": KOBOLDCPP, "name": "Provider id"}]
    }));
    assert!(matches!(error, Error::DuplicateId { .. }), "{error}");
    assert_eq!(path, "config.system_prompts[0].id");
    let (_, path) = error_path(json!({
        "system_prompts": [{"id": builtin::DEFAULT_PERSONA_ID, "name": "Persona id"}]
    }));
    assert_eq!(path, "config.system_prompts[0].id");
}

#[test]
fn duplicate_names_within_a_vector_are_errors() {
    let (error, path) = error_path(json!({"system_prompts": [
        {"id": USER_ID, "name": "Mine"},
        {"id": USER_ID_2, "name": "Mine"}
    ]}));
    assert!(matches!(error, Error::DuplicateName { .. }), "{error}");
    assert_eq!(path, "config.system_prompts[1].name");
    let (error, path) = error_path(json!({"system_prompts": [{"id": USER_ID, "name": "Default"}]}));
    assert!(matches!(error, Error::DuplicateName { .. }), "{error}");
    assert_eq!(path, "config.system_prompts[0].name");
    let ok = json!({
        "system_prompts": [{"id": USER_ID, "name": "Same"}],
        "personas": [{"id": USER_ID_2, "name": "Same", "description": ""}]
    });
    assert!(load(ok).is_ok());
}

#[test]
fn connection_preset_keys_outside_the_provider_field_set_are_errors() {
    let cases = [
        (
            kobold_preset(json!({"model": "x"})),
            "config.connection_presets[0].model",
        ),
        (
            kobold_preset(json!({"allow_fallback_providers": true})),
            "config.connection_presets[0].allow_fallback_providers",
        ),
        (
            json!({
                "id": USER_ID,
                "name": "Router",
                "provider": OPENROUTER,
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
    let unknown_provider = kobold_preset(json!({"provider": USER_ID_2}));
    let (error, path) = error_path(json!({"connection_presets": [unknown_provider]}));
    assert!(matches!(error, Error::UnknownProvider { .. }), "{error}");
    assert_eq!(path, "config.connection_presets[0].provider");
}

#[test]
fn parse_errors_and_non_object_roots_are_reported() {
    assert!(matches!(Config::parse("{"), Err(Error::Parse(_))));
    assert_eq!(error_path(json!([])).1, "config");
}

#[test]
fn programmatic_presets_are_written_with_their_required_keys() {
    let mut config = Config::default();
    let preset = load(json!({"connection_presets": [kobold_preset(json!({}))]}))
        .unwrap()
        .connection_presets
        .remove(0);
    config.connection_presets.push(ConnectionPreset {
        name: "New".to_owned(),
        ..preset
    });
    assert_eq!(
        config.to_value()["connection_presets"][0],
        json!({"id": USER_ID, "name": "New", "provider": KOBOLDCPP, "protocol": "text_completions"})
    );
}
