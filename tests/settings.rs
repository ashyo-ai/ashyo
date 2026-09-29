use std::fs;
use std::path::PathBuf;

use ashyo::chat::{self, Chat, Setting, SettingsPatch, parse_state, state_to_string};
use ashyo::config::{
    self, Config, ContextRow, ContextSection, EndpointIntent, Kind, Protocol, StopSequence,
    builtin, sampler_active,
};
use ashyo::prompt::Inputs;
use ashyo::provider::{koboldcpp, openrouter};
use ashyo::runtime::{self, Paths, Runtime};
use ashyo::settings_patch;
use serde_json::{Map, Value, json};

#[path = "support/json.rs"]
mod json;
#[path = "support/scratch.rs"]
mod scratch;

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
            "text_completions": [
                {"name": "Precise", "temperature": 0.5, "top_k": 40},
                {"name": "Loose", "temperature": 1.8}
            ]
        },
        "system_prompts": [{"name": "Neutral", "content": "Be brief."}],
        "context_templates": [{"name": "Story", "chat_start": "---"}],
        "instruct_templates": [{"name": "Plain", "user_prefix": "U: "}],
        "personas": [{"name": "Ada", "description": "Me."}],
        "characters": [{"name": "Aria", "description": "Her."}]
    })
}

fn config() -> Config {
    Config::from_value(&config_value()).unwrap()
}

fn name(text: &str) -> Option<String> {
    Some(text.to_owned())
}

fn setting(chat: &Chat, config: &Config, kind: Kind, key: &str) -> Setting {
    chat.setting(config, kind, key).unwrap()
}

fn config_error(error: chat::Error) -> config::Error {
    match error {
        chat::Error::Config(error) => error,
        other => panic!("not a config error: {other:?}"),
    }
}

fn error_path(error: chat::Error) -> String {
    error.path().expect("an error with a path").to_owned()
}

fn local_chat(config: &mut Config) -> Chat {
    let mut chat = Chat::new(None);
    let patch = settings_patch!(connection_preset: Some(name("Local")));
    chat.update_settings(config, &patch).unwrap();
    chat
}

fn update(chat: &mut Chat, config: &mut Config, patch: SettingsPatch) -> chat::Result<()> {
    chat.update_settings(config, &patch)
}

// Reading through overrides.

#[test]
fn every_kind_resolves_its_selection_by_name_and_reads_through_overrides() {
    let config = config();
    let mut chat = Chat::new(None);
    let state = &mut chat.state;
    state.connection.preset = name("Local");
    state.samplers.chat_completions.preset = name("Creative");
    state.samplers.text_completions.preset = name("Precise");
    state.prompt.system_prompt.preset = name("Neutral");
    state.prompt.context_template.preset = name("Story");
    state.prompt.instruct_template.preset = name("Plain");
    state.participants.persona.preset = "Ada".to_owned();
    state.participants.character.preset = "Aria".to_owned();
    let cases = [
        (Kind::Connection, "port", json!(5002), json!(6000)),
        (Kind::ChatCompletions, "temperature", json!(1.5), json!(0.7)),
        (Kind::TextCompletions, "top_k", json!(40), json!(10)),
        (
            Kind::SystemPrompt,
            "content",
            json!("Be brief."),
            json!("Be terse."),
        ),
        (Kind::Persona, "description", json!("Me."), json!("Tired.")),
        (
            Kind::Character,
            "description",
            json!("Her."),
            json!("Kind."),
        ),
    ];
    for (kind, key, base, value) in cases {
        let read = setting(&chat, &config, kind, key);
        assert_eq!(read.value, base, "{kind}");
        assert_eq!(read.base, base, "{kind}");
        chat.set_setting(&config, kind, key, &value).unwrap();
        let read = setting(&chat, &config, kind, key);
        assert_eq!(read.value, value, "{kind}");
        assert_eq!(read.base, base, "{kind}");
        let mut expected = Map::new();
        expected.insert(key.to_owned(), value);
        assert_eq!(chat.state.overrides(kind), Some(&expected), "{kind}");
    }
    for (kind, key, base) in [
        (Kind::ContextTemplate, "chat_start", json!("---")),
        (Kind::InstructTemplate, "user_prefix", json!("U: ")),
    ] {
        let read = setting(&chat, &config, kind, key);
        assert_eq!((read.value, read.base), (base.clone(), base), "{kind}");
    }
}

#[test]
fn without_a_selection_a_kind_reads_its_default() {
    let config = config();
    let mut chat = Chat::new(None);
    assert_eq!(
        setting(&chat, &config, Kind::Connection, "allow_fallback_providers").base,
        json!(true)
    );
    assert_eq!(
        setting(&chat, &config, Kind::Connection, "provider").base,
        Value::Null
    );
    assert_eq!(
        setting(&chat, &config, Kind::TextCompletions, "temperature").base,
        json!(1)
    );
    assert_eq!(
        setting(&chat, &config, Kind::ChatCompletions, "top_p").base,
        json!(1)
    );
    chat.state.prompt.system_prompt.preset = None;
    chat.state.prompt.context_template.preset = name("Gone");
    assert_eq!(
        setting(&chat, &config, Kind::SystemPrompt, "content").base,
        json!("")
    );
    assert_eq!(
        setting(&chat, &config, Kind::ContextTemplate, "chat_start").base,
        json!("")
    );
}

#[test]
fn a_null_connection_field_takes_the_providers_value() {
    let config = config();
    let mut chat = Chat::new(None);
    chat.state.connection.preset = name("Local");
    assert_eq!(
        setting(&chat, &config, Kind::Connection, "address").base,
        json!("127.0.0.1")
    );
    assert_eq!(
        setting(&chat, &config, Kind::Connection, "account").base,
        Value::Null
    );
    chat.state.connection.preset = name("Router");
    assert_eq!(
        setting(&chat, &config, Kind::Connection, "address").base,
        json!("openrouter.ai")
    );
    assert_eq!(
        setting(&chat, &config, Kind::Connection, "port").base,
        Value::Null
    );
    chat.state.connection.preset = None;
    chat.state.connection.overrides = map(json!({"provider": "koboldcpp"}));
    assert_eq!(
        setting(&chat, &config, Kind::Connection, "port").base,
        json!(5001)
    );
}

#[test]
fn reading_an_unknown_field_names_its_path() {
    let config = config();
    let chat = Chat::new(None);
    let error = chat.setting(&config, Kind::Persona, "nope").unwrap_err();
    assert_eq!(
        error_path(error),
        "state.participants.persona.overrides.nope"
    );
}

// Setting and resetting.

#[test]
fn an_override_is_stored_only_while_it_differs_from_the_base() {
    let config = config();
    let mut chat = Chat::new(None);
    chat.state.samplers.text_completions.preset = name("Precise");
    let kind = Kind::TextCompletions;
    chat.set_setting(&config, kind, "temperature", &json!(0.5))
        .unwrap();
    assert!(chat.state.samplers.text_completions.overrides.is_empty());
    chat.set_setting(&config, kind, "temperature", &json!(0.9))
        .unwrap();
    assert_eq!(
        chat.state.samplers.text_completions.overrides,
        map(json!({"temperature": 0.9}))
    );
    chat.set_setting(&config, kind, "temperature", &json!(0.5))
        .unwrap();
    assert!(chat.state.samplers.text_completions.overrides.is_empty());

    chat.state.samplers.text_completions.preset = None;
    let decoded = chat
        .set_setting(&config, kind, "temperature", &json!(1.0))
        .unwrap();
    assert_eq!(decoded, json!(1));
    assert!(chat.state.samplers.text_completions.overrides.is_empty());
    chat.set_setting(&config, Kind::Connection, "account", &json!("  "))
        .unwrap();
    assert!(chat.state.connection.overrides.is_empty());
}

#[test]
fn setting_rejects_invalid_values_unknown_fields_names_and_templates() {
    let config = config();
    let mut chat = Chat::new(None);
    let kind = Kind::TextCompletions;
    let error = chat
        .set_setting(&config, kind, "temperature", &json!(3))
        .unwrap_err();
    assert_eq!(
        error_path(error),
        "state.samplers.text_completions.overrides.temperature"
    );
    let error = chat
        .set_setting(&config, kind, "nope", &json!(1))
        .unwrap_err();
    assert_eq!(
        error_path(error),
        "state.samplers.text_completions.overrides.nope"
    );
    let error = chat
        .set_setting(&config, Kind::Persona, "name", &json!("Me"))
        .unwrap_err();
    assert!(matches!(
        config_error(error),
        config::Error::NotOverridable { .. }
    ));
    let error = chat
        .set_setting(&config, Kind::Connection, "provider", &json!("nobody"))
        .unwrap_err();
    assert_eq!(error_path(error), "state.connection.overrides.provider");
    for kind in [Kind::ContextTemplate, Kind::InstructTemplate] {
        let error = chat
            .set_setting(&config, kind, "chat_start", &json!("x"))
            .unwrap_err();
        assert!(matches!(error, chat::Error::NoOverrides { kind: k } if k == kind));
    }
    assert!(chat.state.samplers.text_completions.overrides.is_empty());
}

#[test]
fn resetting_removes_one_override() {
    let config = config();
    let mut chat = Chat::new(None);
    chat.state.participants.character.overrides =
        map(json!({"description": "Kind.", "scenario": "Tea."}));
    chat.reset_setting(&config, Kind::Character, "scenario")
        .unwrap();
    assert_eq!(
        chat.state.participants.character.overrides,
        map(json!({"description": "Kind."}))
    );
    let error = chat
        .reset_setting(&config, Kind::Character, "nope")
        .unwrap_err();
    assert_eq!(
        error_path(error),
        "state.participants.character.overrides.nope"
    );
    assert!(matches!(
        config_error(
            chat.reset_setting(&config, Kind::Character, "name")
                .unwrap_err()
        ),
        config::Error::NotOverridable { .. }
    ));
}

#[test]
fn overrides_round_trip_through_state_json_sparsely() {
    let config = config();
    let mut chat = Chat::new(None);
    chat.state.samplers.text_completions.preset = name("Precise");
    chat.set_setting(&config, Kind::TextCompletions, "top_p", &json!(0.5))
        .unwrap();
    chat.set_setting(&config, Kind::TextCompletions, "top_k", &json!(40))
        .unwrap();
    let text = state_to_string(&chat.state);
    let parsed = parse_state(&text).unwrap();
    assert_eq!(parsed, chat.state);
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        value["samplers"]["text_completions"]["overrides"],
        json!({"top_p": 0.5})
    );
}

// Selections.

#[test]
fn selecting_a_connection_preset_clears_its_overrides() {
    let mut config = config();
    let mut chat = Chat::new(None);
    chat.state.connection.overrides = map(json!({"port": 7000}));
    update(
        &mut chat,
        &mut config,
        settings_patch!(connection_preset: Some(name("Local"))),
    )
    .unwrap();
    assert_eq!(chat.state.connection.preset, name("Local"));
    assert!(chat.state.connection.overrides.is_empty());
    assert_eq!(chat.provider(&config), Some(koboldcpp::KEY));
    assert_eq!(chat.protocol(&config), Some(Protocol::TextCompletions));
    assert!(chat.time_modified.is_some());

    let error = update(
        &mut chat,
        &mut config,
        settings_patch!(connection_preset: Some(name("Nope"))),
    )
    .unwrap_err();
    assert!(matches!(
        config_error(error),
        config::Error::UnknownItem {
            kind: Kind::Connection,
            ..
        }
    ));
    update(
        &mut chat,
        &mut config,
        settings_patch!(connection_preset: Some(None)),
    )
    .unwrap();
    assert_eq!(chat.state.connection.preset, None);
    assert_eq!(chat.provider(&config), None);
    assert_eq!(chat.protocol(&config), None);
}

#[test]
fn choosing_a_provider_overrides_it_and_derives_the_protocol() {
    let mut config = config();
    let mut chat = local_chat(&mut config);
    chat.state.connection.overrides = map(json!({"port": 7000}));
    update(
        &mut chat,
        &mut config,
        settings_patch!(connection_provider: Some(Some(openrouter::KEY))),
    )
    .unwrap();
    assert_eq!(chat.state.connection.preset, name("Local"));
    assert_eq!(
        chat.state.connection.overrides,
        map(json!({"provider": "openrouter", "protocol": "chat_completions"}))
    );
    assert_eq!(chat.protocol(&config), Some(Protocol::ChatCompletions));

    update(
        &mut chat,
        &mut config,
        settings_patch!(connection_provider: Some(None)),
    )
    .unwrap();
    assert_eq!(chat.state.connection.preset, None);
    assert!(chat.state.connection.overrides.is_empty());

    update(
        &mut chat,
        &mut config,
        settings_patch!(connection_provider: Some(Some(koboldcpp::KEY))),
    )
    .unwrap();
    assert_eq!(
        chat.state.connection.overrides,
        map(json!({"provider": "koboldcpp", "protocol": "text_completions"}))
    );
}

#[test]
fn a_protocol_the_provider_does_not_speak_becomes_its_first() {
    let mut config = config();
    let mut chat = local_chat(&mut config);
    update(
        &mut chat,
        &mut config,
        settings_patch!(connection_protocol: Some(Protocol::ChatCompletions)),
    )
    .unwrap();
    assert!(chat.state.connection.overrides.is_empty());
    assert_eq!(chat.protocol(&config), Some(Protocol::TextCompletions));
}

#[test]
fn connection_resets_and_overrides_apply_to_the_connection() {
    let mut config = config();
    let mut chat = local_chat(&mut config);
    update(
        &mut chat,
        &mut config,
        settings_patch!(connection_overrides: map(json!({"port": 7000, "account": "Work"}))),
    )
    .unwrap();
    assert_eq!(
        chat.state.connection.overrides,
        map(json!({"port": 7000, "account": "Work"}))
    );
    update(
        &mut chat,
        &mut config,
        settings_patch!(connection_resets: vec!["port".to_owned()]),
    )
    .unwrap();
    assert_eq!(
        chat.state.connection.overrides,
        map(json!({"account": "Work"}))
    );
    let error = update(
        &mut chat,
        &mut config,
        settings_patch!(connection_overrides: map(json!({"port": "high"}))),
    )
    .unwrap_err();
    assert_eq!(error_path(error), "state.connection.overrides.port");
}

#[test]
fn sampler_changes_need_a_provider_but_hidden_groups_are_skipped_without_one() {
    let mut config = config();
    let mut chat = Chat::new(None);
    let error = update(
        &mut chat,
        &mut config,
        settings_patch!(sampler_preset: Some(name("Precise"))),
    )
    .unwrap_err();
    assert!(matches!(error, chat::Error::NoProvider));
    let before = chat.state.clone();
    update(
        &mut chat,
        &mut config,
        settings_patch!(sampler_hidden_groups: Some(vec!["penalties".to_owned()])),
    )
    .unwrap();
    assert_eq!(chat.state, before);
}

#[test]
fn selecting_a_sampler_preset_keeps_overrides_unless_discarded_on_a_change() {
    let mut config = config();
    let mut chat = local_chat(&mut config);
    let overrides = map(json!({"top_p": 0.5}));
    chat.state.samplers.text_completions.overrides = overrides.clone();
    let select = |preset: Option<&str>, discard| {
        settings_patch!(
            sampler_preset: preset.map(name),
            discard_sampler_overrides: discard,
        )
    };
    update(&mut chat, &mut config, select(Some("Precise"), false)).unwrap();
    assert_eq!(chat.state.samplers.text_completions.preset, name("Precise"));
    assert_eq!(chat.state.samplers.text_completions.overrides, overrides);
    update(&mut chat, &mut config, select(Some("Precise"), true)).unwrap();
    assert_eq!(chat.state.samplers.text_completions.overrides, overrides);
    update(&mut chat, &mut config, select(Some("Loose"), true)).unwrap();
    assert_eq!(chat.state.samplers.text_completions.preset, name("Loose"));
    assert!(chat.state.samplers.text_completions.overrides.is_empty());
    chat.state.samplers.text_completions.overrides = overrides.clone();
    update(&mut chat, &mut config, select(None, true)).unwrap();
    assert!(chat.state.samplers.text_completions.overrides.is_empty());
    assert!(chat.state.samplers.chat_completions.preset.is_none());
    let error = update(&mut chat, &mut config, select(Some("Creative"), false)).unwrap_err();
    assert!(matches!(
        config_error(error),
        config::Error::UnknownItem {
            kind: Kind::TextCompletions,
            ..
        }
    ));
}

#[test]
fn sampler_resets_defaults_overrides_and_hidden_groups() {
    let mut config = config();
    let mut chat = local_chat(&mut config);
    chat.state.samplers.text_completions.preset = name("Precise");
    update(
        &mut chat,
        &mut config,
        settings_patch!(use_sampler_defaults: true),
    )
    .unwrap();
    assert_eq!(
        chat.state.samplers.text_completions.overrides,
        map(json!({"temperature": 1, "top_k": 0}))
    );
    update(
        &mut chat,
        &mut config,
        settings_patch!(
            sampler_resets: vec!["top_k".to_owned()],
            sampler_overrides: map(json!({"stop": ["END"]})),
            sampler_hidden_groups: Some(vec!["penalties".to_owned()]),
        ),
    )
    .unwrap();
    let samplers = &chat.state.samplers.text_completions;
    assert_eq!(
        samplers.overrides,
        map(json!({"temperature": 1, "stop": ["END"]}))
    );
    assert_eq!(samplers.hidden_groups, ["penalties"]);
    for patch in [
        settings_patch!(sampler_resets: vec!["name".to_owned()]),
        settings_patch!(sampler_overrides: map(json!({"name": "x"}))),
    ] {
        let error = update(&mut chat, &mut config, patch).unwrap_err();
        assert_eq!(
            error_path(error),
            "state.samplers.text_completions.overrides.name"
        );
    }
    let error = update(
        &mut chat,
        &mut config,
        settings_patch!(sampler_hidden_groups: Some(vec!["a".to_owned(), String::new()])),
    )
    .unwrap_err();
    assert_eq!(
        error_path(error),
        "state.samplers.text_completions.hidden_groups[1]"
    );
}

/// The message and path the override fails with.
fn refused_sampler(chat: &mut Chat, config: &mut Config, values: Value) -> (String, String) {
    let patch = settings_patch!(sampler_overrides: map(values));
    let error = update(chat, config, patch).unwrap_err();
    assert!(
        matches!(error, chat::Error::InvalidSetting { .. }),
        "{error:?}"
    );
    let message = error.to_string();
    (message, error_path(error))
}

#[test]
fn a_refused_sampler_override_names_why_by_its_label() {
    let mut config = config();
    let mut chat = local_chat(&mut config);
    for (values, message) in [
        (
            json!({"temperature": 5}),
            "Temperature must be between 0.0 and 2.0.",
        ),
        (
            json!({"temperature": "hot"}),
            "Temperature must be a number.",
        ),
        (json!({"temperature": null}), "Temperature is required."),
        (json!({"max_tokens": 0}), "Max length must be 1 or higher."),
        (json!({"max_tokens": 2.5}), "Max length must be an integer."),
        (
            json!({"mirostat_mode": 3}),
            "Mirostat mode must be between 0 and 2.",
        ),
        (
            json!({"repetition_penalty": 0}),
            "Repetition penalty must be between 1.0 and 3.0.",
        ),
        (
            json!({"dynamic_temperature": "yes"}),
            "Dynamic temperature must be true or false.",
        ),
        (json!({"stop": "END"}), "Invalid value for Stop."),
    ] {
        let key = values.as_object().unwrap().keys().next().unwrap().clone();
        assert_eq!(
            refused_sampler(&mut chat, &mut config, values),
            (
                message.to_owned(),
                format!("state.samplers.text_completions.overrides.{key}")
            )
        );
    }
    let patch = settings_patch!(sampler_overrides: map(json!({"trim_stop": "x"})));
    let error = update(&mut chat, &mut config, patch).unwrap_err();
    assert!(matches!(
        config_error(error),
        config::Error::InvalidValue { path } if path == "state.samplers.text_completions.overrides.trim_stop"
    ));
    let mut chat = Chat::new(None);
    chat.state.connection.preset = name("Router");
    assert_eq!(
        refused_sampler(&mut chat, &mut config, json!({"reasoning_effort": "max"})).0,
        "Reasoning effort must be one of: none, minimal, low, medium, high, xhigh."
    );
}

#[test]
fn the_system_prompt_keeps_its_override_across_selections() {
    let mut config = config();
    let mut chat = Chat::new(None);
    let content = |chat: &Chat| {
        chat.state
            .prompt
            .system_prompt
            .overrides
            .get("content")
            .cloned()
    };
    update(
        &mut chat,
        &mut config,
        settings_patch!(system_prompt: Some(name("Be terse."))),
    )
    .unwrap();
    update(
        &mut chat,
        &mut config,
        settings_patch!(system_prompt_preset: Some(name("Neutral"))),
    )
    .unwrap();
    assert_eq!(chat.state.prompt.system_prompt.preset, name("Neutral"));
    assert_eq!(content(&chat), Some(json!("Be terse.")));
    update(
        &mut chat,
        &mut config,
        settings_patch!(discard_system_prompt_override: true),
    )
    .unwrap();
    assert_eq!(content(&chat), None);
    update(
        &mut chat,
        &mut config,
        settings_patch!(system_prompt: Some(name("Be brief."))),
    )
    .unwrap();
    assert_eq!(content(&chat), None);
    update(
        &mut chat,
        &mut config,
        settings_patch!(system_prompt: Some(name("Be kind."))),
    )
    .unwrap();
    update(
        &mut chat,
        &mut config,
        settings_patch!(system_prompt: Some(None), system_prompt_preset: Some(None)),
    )
    .unwrap();
    assert_eq!(content(&chat), None);
    assert_eq!(chat.state.prompt.system_prompt.preset, None);
    assert_eq!(
        setting(&chat, &config, Kind::SystemPrompt, "content").base,
        json!("")
    );
}

#[test]
fn templates_select_by_name_or_fall_back_to_the_default() {
    let mut config = config();
    let mut chat = Chat::new(None);
    update(
        &mut chat,
        &mut config,
        settings_patch!(
            context_template: Some(name("Story")),
            instruct_template: Some(name("Plain")),
        ),
    )
    .unwrap();
    assert_eq!(chat.state.prompt.context_template.preset, name("Story"));
    assert_eq!(chat.state.prompt.instruct_template.preset, name("Plain"));
    update(
        &mut chat,
        &mut config,
        settings_patch!(context_template: Some(None)),
    )
    .unwrap();
    assert_eq!(chat.state.prompt.context_template.preset, None);
    assert_eq!(
        setting(&chat, &config, Kind::ContextTemplate, "chat_start").base,
        json!("")
    );
    let error = update(
        &mut chat,
        &mut config,
        settings_patch!(instruct_template: Some(name("Nope"))),
    )
    .unwrap_err();
    assert!(matches!(
        config_error(error),
        config::Error::UnknownItem {
            kind: Kind::InstructTemplate,
            ..
        }
    ));
}

#[test]
fn selecting_another_participant_clears_its_overrides() {
    let mut config = config();
    let mut chat = Chat::new(None);
    let tired = map(json!({"description": "Tired."}));
    chat.state.participants.persona.overrides = tired.clone();
    let select = |persona: &str| settings_patch!(persona: Some(persona.to_owned()));
    update(&mut chat, &mut config, select(builtin::DEFAULT_PERSONA)).unwrap();
    assert_eq!(chat.state.participants.persona.overrides, tired);
    update(&mut chat, &mut config, select("Ada")).unwrap();
    assert_eq!(chat.state.participants.persona.preset, "Ada");
    assert!(chat.state.participants.persona.overrides.is_empty());
    let error = update(&mut chat, &mut config, select("Nobody")).unwrap_err();
    assert!(matches!(
        config_error(error),
        config::Error::UnknownItem {
            kind: Kind::Persona,
            ..
        }
    ));

    update(
        &mut chat,
        &mut config,
        settings_patch!(
            character: Some("Aria".to_owned()),
            character_overrides: map(json!({"scenario": "Tea.", "description": "Her."})),
            persona_overrides: map(json!({"description": "Tired."})),
        ),
    )
    .unwrap();
    assert_eq!(chat.state.participants.character.preset, "Aria");
    assert_eq!(
        chat.state.participants.character.overrides,
        map(json!({"scenario": "Tea."}))
    );
    assert_eq!(chat.state.participants.persona.overrides, tired);
    update(
        &mut chat,
        &mut config,
        settings_patch!(
            persona_resets: vec!["description".to_owned()],
            character_resets: vec!["scenario".to_owned()],
        ),
    )
    .unwrap();
    assert!(chat.state.participants.persona.overrides.is_empty());
    assert!(chat.state.participants.character.overrides.is_empty());
}

// Greetings.

/// Nyx's greetings include a blank one and the persona and character tokens.
fn add_nyx(config: &mut Config) {
    let values = map(json!({
        "description": "Cat.",
        "greetings": [
            "  You made it after all.  ",
            " \n ",
            "Back again?",
            "{{char}} waits for {{user}} by the gate."
        ]
    }));
    config
        .create_item(Kind::Character, None, "Nyx", &values)
        .unwrap();
}

fn select_nyx() -> SettingsPatch {
    settings_patch!(character: Some("Nyx".to_owned()))
}

fn contents(turn: &chat::Turn) -> Vec<&str> {
    turn.alternates.iter().map(chat::Message::content).collect()
}

#[test]
fn selecting_a_character_seeds_an_empty_chat_with_its_greetings() {
    let mut config = config();
    add_nyx(&mut config);
    let mut chat = Chat::new(None);
    let patch = SettingsPatch {
        persona: Some("Ada".to_owned()),
        character_overrides: map(json!({"greetings": ["Overridden."]})),
        ..select_nyx()
    };
    update(&mut chat, &mut config, patch).unwrap();
    assert_eq!(chat.item_count(), 1);
    let turn = chat.tail_turn().unwrap();
    assert_eq!(turn.parent, None, "the first turn");
    assert_eq!(chat.leaf(), Some(turn.id.as_str()), "and the leaf");
    assert!(turn.enabled);
    assert_eq!(turn.active_message, Some(0));
    assert_eq!(
        contents(turn),
        [
            "You made it after all.",
            "Back again?",
            "Nyx waits for by the gate."
        ]
    );
    for message in &turn.alternates {
        let chat::Message::Human(message) = message else {
            panic!("a greeting is not a human message: {message:?}");
        };
        assert_eq!(message.role, chat::Role::Assistant);
        assert_eq!(message.participant, "Nyx");
    }
    let greeting = chat::HumanMessage::new(&chat, "Hello.".to_owned());
    assert_eq!(
        (greeting.role, greeting.participant.as_str()),
        (chat::Role::User, "Ada")
    );
}

#[test]
fn greetings_are_formatted_as_the_context_template_sets() {
    let mut config = config();
    add_nyx(&mut config);
    config
        .update_item(
            Kind::ContextTemplate,
            "Story",
            &map(json!({"normalize_whitespace": true, "trim_spaces": false})),
        )
        .unwrap();
    let values = map(json!({"greetings": ["Hi.\n\n\n\nBye.  ", "  Hm.  "]}));
    config.update_item(Kind::Character, "Nyx", &values).unwrap();
    let mut chat = Chat::new(None);
    let patch = SettingsPatch {
        context_template: Some(name("Story")),
        ..select_nyx()
    };
    update(&mut chat, &mut config, patch).unwrap();
    assert_eq!(contents(chat.tail_turn().unwrap()), ["Hi.\n\nBye.", "Hm."]);

    let mut chat = Chat::new(None);
    update(&mut chat, &mut config, select_nyx()).unwrap();
    assert_eq!(
        contents(chat.tail_turn().unwrap()),
        ["Hi.\n\n\n\nBye.", "Hm."]
    );
}

#[test]
fn greetings_seed_only_an_empty_chat_on_a_character_selection() {
    let mut config = config();
    add_nyx(&mut config);

    let mut chat = Chat::new(None);
    let hello = chat::HumanMessage::new(&chat, "Hello.".to_owned());
    chat.register_turn(chat::Turn::new(chat::Message::Human(hello)));
    update(&mut chat, &mut config, select_nyx()).unwrap();
    assert_eq!(chat.item_count(), 1);
    assert_eq!(contents(chat.tail_turn().unwrap()), ["Hello."]);
    chat.switch_leaf(None).unwrap();
    update(&mut chat, &mut config, select_nyx()).unwrap();
    assert_eq!(chat.turns.len(), 1, "a chat on its root still holds turns");

    let mut chat = Chat::new(None);
    let patch = settings_patch!(character: Some("Aria".to_owned()));
    update(&mut chat, &mut config, patch).unwrap();
    assert_eq!(chat.item_count(), 0);

    let mut chat = Chat::new(None);
    chat.state.participants.character.preset = "Nyx".to_owned();
    let patch = settings_patch!(
        persona: Some("Ada".to_owned()),
        character_overrides: map(json!({"scenario": "Roof."})),
    );
    update(&mut chat, &mut config, patch).unwrap();
    assert_eq!(chat.item_count(), 0);

    let values = map(json!({"greetings": ["", "  \t "]}));
    config.update_item(Kind::Character, "Nyx", &values).unwrap();
    update(&mut chat, &mut config, select_nyx()).unwrap();
    assert_eq!(chat.item_count(), 0);
}

#[test]
fn reselecting_the_character_seeds_a_chat_emptied_again() {
    let mut config = config();
    add_nyx(&mut config);
    let mut chat = Chat::new(None);
    update(&mut chat, &mut config, select_nyx()).unwrap();
    let first = chat.tail_turn().unwrap().id.clone();
    update(&mut chat, &mut config, select_nyx()).unwrap();
    assert_eq!(chat.item_count(), 1);
    chat.unregister_turn(&first).unwrap();
    update(&mut chat, &mut config, select_nyx()).unwrap();
    assert_eq!(chat.item_count(), 1);
    let turn = chat.tail_turn().unwrap();
    assert_ne!(turn.id, first);
    assert_eq!(turn.item_count(), 3);
}

fn add_hoot(config: &mut Config) {
    let values = map(json!({"description": "Owl.", "greetings": ["Hoo."]}));
    config
        .create_item(Kind::Character, None, "Hoot", &values)
        .unwrap();
}

fn select(character: &str) -> SettingsPatch {
    settings_patch!(character: Some(character.to_owned()))
}

#[test]
fn another_character_replaces_a_greeting_only_chat_s_greetings() {
    let mut config = config();
    add_nyx(&mut config);
    add_hoot(&mut config);
    let mut chat = Chat::new(None);
    update(&mut chat, &mut config, select_nyx()).unwrap();
    let first = chat.turns[0].id.clone();
    update(&mut chat, &mut config, select("Hoot")).unwrap();
    assert_eq!(chat.turns.len(), 1);
    let turn = chat.tail_turn().unwrap().clone();
    assert_ne!(turn.id, first);
    assert_eq!(contents(&turn), ["Hoo."]);
    assert_eq!(chat.leaf(), Some(turn.id.as_str()));
    update(&mut chat, &mut config, select("Hoot")).unwrap();
    assert_eq!(chat.tail_turn().unwrap().id, turn.id);

    chat.switch_leaf(None).unwrap();
    update(&mut chat, &mut config, select_nyx()).unwrap();
    assert_eq!(chat.turns.len(), 1);
    assert_eq!(chat.tail_turn().unwrap().item_count(), 3);
}

#[test]
fn a_character_without_greetings_leaves_a_greeting_only_chat_empty() {
    let mut config = config();
    add_nyx(&mut config);
    let mut chat = Chat::new(None);
    update(&mut chat, &mut config, select_nyx()).unwrap();
    update(&mut chat, &mut config, select("Aria")).unwrap();
    assert!(chat.turns.is_empty());
    assert_eq!(chat.leaf(), None);
}

#[test]
fn a_chat_with_a_turn_after_the_greeting_keeps_it_on_a_character_switch() {
    let mut config = config();
    add_nyx(&mut config);
    add_hoot(&mut config);
    let mut chat = Chat::new(None);
    update(&mut chat, &mut config, select_nyx()).unwrap();
    let hello = chat::HumanMessage::new(&chat, "Hello.".to_owned());
    chat.register_turn(chat::Turn::new(chat::Message::Human(hello)));
    let before = chat.turns.clone();
    update(&mut chat, &mut config, select("Hoot")).unwrap();
    assert_eq!(chat.turns, before);
    update(&mut chat, &mut config, select("Aria")).unwrap();
    assert_eq!(chat.turns, before);
    assert_eq!(contents(&chat.turns[0])[0], "You made it after all.");
}

// Config helpers.

#[test]
fn providers_expose_their_endpoints_protocols_and_connection_fields() {
    let config = Config::default();
    let kobold = config.provider(koboldcpp::KEY);
    let router = config.provider(openrouter::KEY);
    assert_eq!(kobold.protocols(), [Protocol::TextCompletions]);
    assert_eq!(router.protocols(), [Protocol::ChatCompletions]);
    assert_eq!(
        kobold.protocol(Some(Protocol::ChatCompletions)),
        Some(Protocol::TextCompletions)
    );
    assert_eq!(kobold.protocol(None), Some(Protocol::TextCompletions));
    assert_eq!(
        router.protocol(Some(Protocol::ChatCompletions)),
        Some(Protocol::ChatCompletions)
    );
    assert_eq!(
        kobold.endpoint(EndpointIntent::TokenCount).unwrap().path,
        "api/extra/tokencount"
    );
    assert!(kobold.endpoint(EndpointIntent::ModelList).is_none());
    assert_eq!(kobold.connection_fields(), ["address", "port"]);
    assert_eq!(
        router.connection_fields(),
        [
            "model",
            "model_providers",
            "model_quantizations",
            "allow_fallback_providers"
        ]
    );
}

#[test]
fn sampler_keys_are_the_protocols_schema_fields_in_order() {
    let config = Config::default();
    assert_eq!(
        config.sampler_keys(Protocol::ChatCompletions),
        [
            "frequency_penalty",
            "logit_bias",
            "max_tokens",
            "min_p",
            "presence_penalty",
            "reasoning_effort",
            "repetition_penalty",
            "seed",
            "stop",
            "temperature",
            "top_a",
            "top_k",
            "top_p",
            "verbosity"
        ]
    );
    let text = config.sampler_keys(Protocol::TextCompletions);
    assert_eq!(text.first().map(String::as_str), Some("adaptive_decay"));
    assert_eq!(text.last().map(String::as_str), Some("xtc_threshold"));
    assert_eq!(text.len(), 54);
}

#[test]
fn inactive_samplers_are_the_empty_and_negative_ones() {
    let cases = [
        ("banned_tokens", json!([]), false),
        ("banned_tokens", json!(["x"]), true),
        ("stop", json!([]), false),
        ("stop", json!(["\n"]), true),
        ("grammar_string", json!(""), false),
        ("grammar_string", json!(" "), true),
        ("logit_bias", json!({}), false),
        ("logit_bias", json!({"1": 5}), true),
        ("logit_bias", Value::Null, true),
        ("logit_bias", json!([]), true),
        ("seed", json!(-1), false),
        ("seed", json!(0), true),
        ("temperature", json!(0), true),
        ("verbosity", Value::Null, true),
    ];
    for (key, value, active) in cases {
        assert_eq!(sampler_active(key, &value), active, "{key} {value}");
    }
}

#[test]
fn the_patch_replaces_the_global_banned_tokens() {
    let mut config = config();
    let mut chat = Chat::new(None);
    update(
        &mut chat,
        &mut config,
        settings_patch!(global_banned_tokens: Some(vec!["ban".to_owned()])),
    )
    .unwrap();
    assert_eq!(config.sampler_globals.banned_tokens, ["ban"]);
}

// Connection URLs and derivation at load.

#[test]
fn endpoint_urls_use_the_connections_fields_the_provider_shares() {
    let mut config = config();
    let mut chat = local_chat(&mut config);
    let url = |chat: &Chat, intent| chat.endpoint_url(&config, intent).unwrap();
    assert_eq!(
        url(&chat, EndpointIntent::TextCompletions).as_deref(),
        Some("http://127.0.0.1:5002/api/extra/generate/stream")
    );
    assert_eq!(url(&chat, EndpointIntent::ModelList), None);
    chat.state.connection.overrides = map(json!({"address": "10.0.0.2", "port": null}));
    assert_eq!(
        url(&chat, EndpointIntent::Abort).as_deref(),
        Some("http://10.0.0.2/api/extra/abort")
    );
    chat.state.connection.preset = name("Router");
    chat.state.connection.overrides = map(json!({"address": "elsewhere", "port": 99}));
    assert_eq!(
        url(&chat, EndpointIntent::ChatCompletions).as_deref(),
        Some("https://openrouter.ai/api/v1/chat/completions")
    );
    chat.state.connection.preset = None;
    chat.state.connection.overrides.clear();
    assert!(matches!(
        chat.endpoint_url(&config, EndpointIntent::ChatCompletions),
        Err(chat::Error::NoProvider)
    ));
}

#[test]
fn loading_derives_the_protocol_and_drops_a_provider_naming_none() {
    let mut value = config_value();
    value["connection_presets"][0]["protocol"] = json!("chat_completions");
    let config = Config::from_value(&value).unwrap();

    let dir = scratch::dir("derive");
    let mut chat = Chat::new(None);
    chat.state.connection.preset = name("Local");
    chat.to_bundle().write(&dir).unwrap();
    let loaded = Chat::load(&dir, &config).unwrap();
    let expected = map(json!({"protocol": "text_completions"}));
    assert_eq!(loaded.state.connection.overrides, expected);
    let state = parse_state(&fs::read_to_string(dir.join("state.json")).unwrap()).unwrap();
    assert_eq!(state.connection.overrides, expected);

    let dir = scratch::dir("bogus");
    chat.state.connection.overrides = map(json!({"provider": "nobody", "port": 7000}));
    chat.to_bundle().write(&dir).unwrap();
    let loaded = Chat::load(&dir, &config).unwrap();
    assert_eq!(loaded.state.connection.preset, None);
    assert!(loaded.state.connection.overrides.is_empty());
}

// Stop sequences.

#[test]
fn stop_sequences_gather_the_sampler_instruct_and_context_stops() {
    let mut config = Config::default();
    let mut chat = Chat::new(None);
    chat.state.samplers.text_completions.overrides = map(json!({"stop": ["END", "END", " "]}));
    assert_eq!(
        chat.text_completions_stop_sequences(&config).unwrap(),
        ["END", "User:", "Assistant:", "System:", "\nUser:"]
    );

    chat.state.samplers.text_completions.overrides.clear();
    chat.state.prompt.instruct_template.preset = name("ChatML");
    assert_eq!(
        chat.text_completions_stop_sequences(&config).unwrap(),
        [
            "<|im_end|>",
            "<|im_start|>user",
            "<|im_start|>assistant",
            "<|im_start|>system",
            "\nUser:"
        ]
    );

    let context = &mut config.context_templates[0];
    context.names_as_stop_strings = false;
    context.separators_as_stop_strings = true;
    context.chat_start = "---".to_owned();
    context.example_separator = "***".to_owned();
    let instruct = config
        .instruct_templates
        .iter_mut()
        .find(|template| template.name == "ChatML")
        .unwrap();
    instruct.sequences_as_stop_strings = false;
    instruct.stop_sequence = Some(StopSequence::List(vec![
        "A".to_owned(),
        "B".to_owned(),
        "A".to_owned(),
    ]));
    assert_eq!(
        chat.text_completions_stop_sequences(&config).unwrap(),
        ["A", "B", "\n---", "\n***"]
    );
    config
        .instruct_templates
        .iter_mut()
        .find(|template| template.name == "ChatML")
        .unwrap()
        .stop_sequence = None;
    config.context_templates[0].separators_as_stop_strings = false;
    assert!(
        chat.text_completions_stop_sequences(&config)
            .unwrap()
            .is_empty()
    );
}

// Config items.

#[test]
fn config_items_are_created_renamed_updated_and_deleted_by_name() {
    let mut config = config();
    let kind = Kind::TextCompletions;
    let name = config
        .create_item(kind, None, " Fresh ", &map(json!({"top_k": 5})))
        .unwrap();
    assert_eq!(name, "Fresh");
    let names: Vec<&str> = config
        .sampler_presets
        .text_completions
        .iter()
        .map(|preset| preset.name.as_str())
        .collect();
    assert_eq!(names, ["Fresh", "Loose", "Precise"]);
    let fresh = &config.sampler_presets.text_completions[0];
    assert_eq!(fresh.samplers.top_k, 5);
    assert_eq!(fresh.samplers.temperature, 1.0);

    let copy = config
        .create_item(kind, Some("Precise"), "Copy", &Map::new())
        .unwrap();
    let copied = config.current_fields(kind, Some(&copy)).unwrap();
    assert_eq!(copied["temperature"], json!(0.5));

    assert_eq!(config.rename_item(kind, "Fresh", "Zed").unwrap(), "Zed");
    assert_eq!(
        config.sampler_presets.text_completions.last().unwrap().name,
        "Zed"
    );
    assert_eq!(config.rename_item(kind, "Zed", "Zed ").unwrap(), "Zed");
    config
        .update_item(kind, "Zed", &map(json!({"top_p": 0.25})))
        .unwrap();
    assert_eq!(
        config.current_fields(kind, Some("Zed")).unwrap()["top_p"],
        json!(0.25)
    );
    config.delete_item(kind, "Zed").unwrap();
    assert!(!config.item_exists(kind, "Zed"));
}

#[test]
fn config_item_changes_validate_names_values_and_defaults() {
    let mut config = config();
    let values = Map::new();
    assert!(matches!(
        config.create_item(Kind::Persona, None, "  ", &values),
        Err(config::Error::NameRequired)
    ));
    assert!(matches!(
        config.create_item(Kind::Persona, None, "Ada", &values),
        Err(config::Error::NameTaken { .. })
    ));
    assert!(matches!(
        config.rename_item(Kind::Persona, "Ada", "User"),
        Err(config::Error::NameTaken { .. })
    ));
    assert!(matches!(
        config.rename_item(Kind::Persona, "Nobody", "X"),
        Err(config::Error::UnknownItem { .. })
    ));
    assert!(matches!(
        config.update_item(Kind::Persona, "Ada", &map(json!({"name": "X"}))),
        Err(config::Error::NotOverridable { .. })
    ));
    let error = config
       .update_item(Kind::Persona, "Ada", &map(json!({"nope": 1})))
        .unwrap_err();
    assert_eq!(error.path(), Some("config.personas[0].nope"));
    let error = config
        .create_item(Kind::Connection, None, "Bare", &values)
        .unwrap_err();
    assert_eq!(error.path(), Some("config.connection_presets[2].provider"));
    assert!(matches!(
        config.delete_item(Kind::Persona, builtin::DEFAULT_PERSONA),
        Err(config::Error::DeleteDefault {
            kind: Kind::Persona
        })
    ));
    assert!(matches!(
        config.delete_item(Kind::Connection, "Nobody"),
        Err(config::Error::UnknownItem { .. })
    ));
    assert_eq!(config, self::config());
}

// The runtime.

fn runtime(name: &str) -> (Paths, Runtime) {
    scratch::seeded(name, &config_value().to_string())
}

fn saved_config(paths: &Paths) -> Config {
    Config::load(&paths.config_file).unwrap()
}

fn saved_state(paths: &Paths, id: &str) -> chat::State {
    parse_state(&fs::read_to_string(paths.chats_dir.join(id).join("state.json")).unwrap()).unwrap()
}

fn open(runtime: &Runtime, id: &str) -> Chat {
    runtime.with_chat(id, |chat| chat.clone()).unwrap()
}

fn chat_error(error: runtime::Error) -> chat::Error {
    match error {
        runtime::Error::Chat(error) => error,
        other => panic!("not a chat error: {other:?}"),
    }
}

#[test]
fn a_settings_patch_saves_the_chat_and_the_config_it_changed() {
    let (paths, runtime) = runtime("patch");
    let id = runtime.create_chat(None);
    let patch = settings_patch!(
        global_banned_tokens: Some(vec!["ban".to_owned()]),
        persona: Some("Ada".to_owned()),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    assert_eq!(saved_config(&paths).sampler_globals.banned_tokens, ["ban"]);
    assert_eq!(runtime.config(), saved_config(&paths));
    assert_eq!(saved_state(&paths, &id).participants.persona.preset, "Ada");
    assert_eq!(runtime.catalog()[&id].meta.persona, "Ada");
}

#[test]
fn a_failing_settings_patch_changes_nothing() {
    let (paths, runtime) = runtime("patch-fails");
    let id = runtime.create_chat(None);
    let before = open(&runtime, &id);
    let patch = settings_patch!(
        global_banned_tokens: Some(vec!["ban".to_owned()]),
        persona: Some("Ada".to_owned()),
        character: Some("Nobody".to_owned()),
    );
    assert!(runtime.update_chat_settings(&id, &patch).is_err());
    assert_eq!(open(&runtime, &id), before);
    assert_eq!(runtime.config(), config());
    assert_eq!(saved_config(&paths), config());
    assert!(!paths.chats_dir.join(&id).exists());
}

#[test]
fn a_character_selection_saves_its_greetings_to_the_transcript() {
    let (paths, runtime) = runtime("greetings");
    runtime
        .save_library_object(
            Kind::Character,
            None,
            "Nyx",
            &map(json!({"description": "Cat.", "greetings": ["Hi, {{user}}.", "Back?"]})),
        )
        .unwrap();
    let id = runtime.create_chat(None);
    runtime.update_chat_settings(&id, &select_nyx()).unwrap();
    let text = fs::read_to_string(paths.chats_dir.join(&id).join("messages.jsonl")).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1);
    let turn: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(turn["active_message"], json!(0));
    let alternates = turn["alternates"].as_array().unwrap();
    assert_eq!(alternates.len(), 2);
    for (message, content) in alternates.iter().zip(["Hi, User.", "Back?"]) {
        assert_eq!(message["role"], json!("assistant"));
        assert_eq!(message["participant"], json!("Nyx"));
        assert_eq!(message["generated"], json!(false));
        assert_eq!(message["content"], json!(content));
    }
    let bundle = chat::Bundle::read(&paths.chats_dir.join(&id)).unwrap();
    assert_eq!(bundle.turns, open(&runtime, &id).turns);
    assert_eq!(bundle.meta.characters, ["Nyx"]);
    assert!(bundle.meta.personas.is_empty());
}

#[test]
fn saving_a_preset_writes_the_overrides_into_it() {
    let (paths, runtime) = runtime("save-preset");
    let id = runtime.create_chat(None);
    let patch = settings_patch!(
        system_prompt_preset: Some(name("Neutral")),
        system_prompt: Some(name("Be terse.")),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    runtime.save_preset(&id, Kind::SystemPrompt).unwrap();
    let saved = saved_config(&paths);
    let neutral = saved
        .system_prompts
        .iter()
        .find(|prompt| prompt.name == "Neutral")
        .unwrap();
    assert_eq!(neutral.content, "Be terse.");
    assert_eq!(runtime.config(), saved);
    assert!(
        open(&runtime, &id)
            .state
            .prompt
            .system_prompt
            .overrides
            .is_empty()
    );
    assert!(
        saved_state(&paths, &id)
            .prompt
            .system_prompt
            .overrides
            .is_empty()
    );

    let error = runtime.save_preset(&id, Kind::Connection).unwrap_err();
    assert!(matches!(chat_error(error), chat::Error::NoProvider));
    let patch = settings_patch!(connection_preset: Some(name("Local")));
    runtime.update_chat_settings(&id, &patch).unwrap();
    let error = runtime.save_preset(&id, Kind::TextCompletions).unwrap_err();
    assert!(matches!(
        chat_error(error),
        chat::Error::NoSelection {
            kind: Kind::TextCompletions
        }
    ));
    let error = runtime.save_preset(&id, Kind::ContextTemplate).unwrap_err();
    assert!(matches!(
        chat_error(error),
        chat::Error::NoOverrides {
            kind: Kind::ContextTemplate
        }
    ));
}

#[test]
fn saving_a_preset_as_a_new_item_selects_it() {
    let (paths, runtime) = runtime("save-as");
    let id = runtime.create_chat(None);
    let patch = settings_patch!(
        connection_provider: Some(Some(koboldcpp::KEY)),
        connection_overrides: map(json!({"port": 6000})),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    let name = runtime
        .save_preset_as(&id, Kind::Connection, "  Mine  ")
        .unwrap();
    assert_eq!(name, "Mine");
    let saved = saved_config(&paths);
    let mine = saved
        .connection_presets
        .iter()
        .find(|preset| preset.name == "Mine")
        .unwrap();
    assert_eq!(mine.provider, koboldcpp::KEY);
    assert_eq!(mine.protocol, Protocol::TextCompletions);
    assert_eq!(mine.port, Some(6000));
    let chat = open(&runtime, &id);
    assert_eq!(chat.state.connection.preset, self::name("Mine"));
    assert!(chat.state.connection.overrides.is_empty());

    for (name, expected) in [
        ("Local", "Name already exists."),
        (" ", "Name is required."),
    ] {
        let error = runtime
            .save_preset_as(&id, Kind::Connection, name)
            .unwrap_err();
        assert_eq!(error.to_string(), expected);
    }
}

#[test]
fn a_temporary_chat_changes_settings_and_follows_presets_without_saving() {
    let (paths, runtime) = runtime("temporary");
    let id = runtime.create_temporary_chat(None);
    let patch = settings_patch!(
        global_banned_tokens: Some(vec!["ban".to_owned()]),
        persona: Some("Ada".to_owned()),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    assert_eq!(saved_config(&paths).sampler_globals.banned_tokens, ["ban"]);
    assert_eq!(
        open(&runtime, &id).state.participants.persona.preset,
        "Ada"
    );
    runtime
       .rename_preset(Kind::Persona, "Ada", "Augusta")
        .unwrap();
    assert_eq!(
        open(&runtime, &id).state.participants.persona.preset,
        "Augusta"
    );
    runtime.delete_preset(Kind::Persona, "Augusta").unwrap();
    assert_eq!(
        open(&runtime, &id).state.participants.persona.preset,
        builtin::DEFAULT_PERSONA
    );
    assert!(!paths.chats_dir.join(&id).exists());
    assert!(!runtime.catalog().contains_key(&id));
}

#[test]
fn library_objects_are_created_or_renamed_and_updated() {
    let (paths, runtime) = runtime("library");
    let name = runtime
        .save_library_object(
            Kind::Character,
            None,
            "Nyx",
            &map(json!({"description": "Cat.", "scenario": "Roof."})),
        )
        .unwrap();
    assert_eq!(name, "Nyx");
    let name = runtime
        .save_library_object(
            Kind::Character,
            Some("Nyx"),
            "Nyx 2",
            &map(json!({"personality": "Sly."})),
        )
        .unwrap();
    assert_eq!(name, "Nyx 2");
    let saved = saved_config(&paths);
    let nyx = saved
        .characters
        .iter()
        .find(|character| character.name == "Nyx 2")
        .unwrap();
    assert_eq!(
        (
            nyx.description.as_str(),
            nyx.scenario.as_str(),
            nyx.personality.as_str()
        ),
        ("Cat.", "Roof.", "Sly.")
    );

    runtime
        .save_library_object(
            Kind::ContextTemplate,
            Some("Story"),
            "Story",
            &map(json!({"rows": [{"section": "persona"}]})),
        )
        .unwrap();
    let story = saved_config(&paths)
        .context_templates
        .into_iter()
        .find(|template| template.name == "Story")
        .unwrap();
    assert_eq!(
        story.rows,
        [ContextRow {
            section: ContextSection::Persona,
            prefix: String::new(),
            enabled: true,
        }]
    );

    runtime
        .save_library_object(
            Kind::Connection,
            None,
            "Routing",
            &map(json!({
                "provider": "openrouter",
                "protocol": "chat_completions",
                "model_providers": ["chutes"],
                "allow_fallback_providers": false
            })),
        )
        .unwrap();
    let routing = saved_config(&paths)
        .connection_presets
        .into_iter()
        .find(|preset| preset.name == "Routing")
        .unwrap();
    assert_eq!(routing.model_providers, ["chutes"]);
    assert!(!routing.allow_fallback_providers);

    let before = saved_config(&paths);
    let error = runtime
        .save_library_object(Kind::Character, None, "Bad", &map(json!({"nope": 1})))
        .unwrap_err();
    assert!(matches!(
        error,
        runtime::Error::Config(config::Error::UnknownKey { .. })
    ));
    assert_eq!(saved_config(&paths), before);
    assert_eq!(runtime.config(), before);
}

#[test]
fn a_built_in_item_keeps_its_name_but_not_its_other_fields() {
    let mut config = config();
    let before = config.clone();
    for (kind, name) in [
        (Kind::Persona, builtin::DEFAULT_PERSONA),
        (Kind::Character, builtin::DEFAULT_CHARACTER),
        (Kind::SystemPrompt, builtin::DEFAULT_SYSTEM_PROMPT),
        (Kind::ContextTemplate, builtin::DEFAULT_CONTEXT_TEMPLATE),
        (Kind::InstructTemplate, "ChatML"),
    ] {
        assert!(
            matches!(
                config.rename_item(kind, name, "Renamed"),
                Err(config::Error::RenameBuiltin { kind: k, .. }) if k == kind
            ),
            "{kind}"
        );
        assert_eq!(
            config
                .rename_item(kind, name, &format!(" {name} "))
                .unwrap(),
            name
        );
    }
    assert_eq!(config, before);
    config
        .update_item(Kind::Persona, "User", &map(json!({"description": "Me."})))
        .unwrap();
    assert_eq!(
        config.current_fields(Kind::Persona, Some("User")).unwrap()["description"],
        json!("Me.")
    );
    config
        .create_item(Kind::Persona, Some("User"), "Copy", &Map::new())
        .unwrap();
    assert!(config.item_exists(Kind::Persona, "Copy"));
}

#[test]
fn renaming_a_built_in_through_the_runtime_fails_and_changes_nothing() {
    let (paths, runtime) = runtime("rename-built-in");
    let before = saved_config(&paths);
    let error = runtime
        .rename_preset(Kind::Persona, builtin::DEFAULT_PERSONA, "Me")
        .unwrap_err();
    assert!(matches!(
        error,
        runtime::Error::Config(config::Error::RenameBuiltin {
            kind: Kind::Persona,
            ..
        })
    ));
    let error = runtime
        .save_library_object(
            Kind::InstructTemplate,
            Some("ChatML"),
            "Mine",
            &map(json!({"user_prefix": "U: "})),
        )
        .unwrap_err();
    assert!(matches!(
        error,
        runtime::Error::Config(config::Error::RenameBuiltin { .. })
    ));
    assert_eq!(runtime.config(), before);
    assert_eq!(saved_config(&paths), before);
    drop(runtime);
    let reloaded = Runtime::prepare(paths.clone()).unwrap().config();
    assert_eq!(reloaded, before);
    assert!(!reloaded.item_exists(Kind::Persona, "Me"));
    assert!(!reloaded.item_exists(Kind::InstructTemplate, "Mine"));

    let runtime = Runtime::prepare(paths.clone()).unwrap();
    runtime
        .save_library_object(
            Kind::InstructTemplate,
            Some("ChatML"),
            "ChatML",
            &map(json!({"user_prefix": "U: "})),
        )
        .unwrap();
    let chatml = saved_config(&paths)
        .instruct_templates
        .into_iter()
        .find(|template| template.name == "ChatML")
        .unwrap();
    assert_eq!(chatml.user_prefix, "U: ");
}

// The chat defaults.

#[test]
fn a_new_chat_and_a_new_temporary_chat_start_with_the_defaults() {
    let (paths, runtime) = runtime("defaults-new");
    let before = runtime.create_chat(None);
    let patch = settings_patch!(
        connection_preset: Some(name("Local")),
        sampler_preset: Some(name("Precise")),
        sampler_overrides: map(json!({"top_k": 10})),
        system_prompt_preset: Some(name("Neutral")),
        persona: Some("Ada".to_owned()),
        character: Some("Aria".to_owned()),
    );
    runtime.update_defaults(&patch).unwrap();
    let defaults = runtime.config().defaults;
    assert_eq!(defaults.connection.preset.as_deref(), Some("Local"));
    assert_eq!(defaults.samplers.text_completions.overrides["top_k"], 10);
    assert_eq!(defaults.participants.character.preset, "Aria");
    let id = runtime.create_chat(None);
    let chat = open(&runtime, &id);
    assert_eq!(chat.state, defaults);
    assert!(chat.turns.is_empty());
    let temporary = runtime.create_temporary_chat(None);
    assert_eq!(open(&runtime, &temporary).state, defaults);
    assert_eq!(open(&runtime, &before).state, Chat::new(None).state);
    runtime.close_chat(&id).unwrap();
    assert_eq!(saved_state(&paths, &id), defaults);
}

#[test]
fn a_new_chat_and_a_new_temporary_chat_start_with_the_defaults_character_s_greeting() {
    let (paths, runtime) = runtime("defaults-greeting");
    runtime
        .save_library_object(
            Kind::Character,
            None,
            "Nyx",
            &map(json!({"description": "Cat.", "greetings": ["Hi, {{user}}.", "Back?"]})),
        )
        .unwrap();
    let patch = SettingsPatch {
        persona: Some("Ada".to_owned()),
        ..select_nyx()
    };
    runtime.update_defaults(&patch).unwrap();
    let id = runtime.create_chat(None);
    let temporary = runtime.create_temporary_chat(None);
    for id in [&id, &temporary] {
        let chat = open(&runtime, id);
        assert_eq!(chat.turns.len(), 1);
        let turn = &chat.turns[0];
        assert_eq!(contents(turn), ["Hi, Ada.", "Back?"]);
        assert_eq!(turn.active_message, Some(0));
        assert_eq!(chat.leaf(), Some(turn.id.as_str()));
        let chat::Message::Human(message) = &turn.alternates[0] else {
            panic!("a greeting is a human message");
        };
        assert_eq!(message.role, chat::Role::Assistant);
        assert_eq!(message.participant, "Nyx");
    }
    let change = runtime.update_chat_settings(&id, &select("Aria")).unwrap();
    assert!(change.removed.is_some());
    assert_eq!(change.seeded, None);
    assert!(open(&runtime, &id).turns.is_empty());
    assert!(saved_state(&paths, &id).leaf.is_none());
}

#[test]
fn a_changed_default_reaches_no_existing_chat() {
    let (paths, runtime) = runtime("defaults-existing");
    let open_id = runtime.create_chat(None);
    let closed_id = runtime.create_chat(None);
    runtime.close_chat(&closed_id).unwrap();
    let temporary = runtime.create_temporary_chat(None);
    let patch = settings_patch!(
        persona: Some("Ada".to_owned()),
        context_template: Some(name("Story")),
    );
    runtime.update_defaults(&patch).unwrap();
    let fresh = Chat::new(None).state;
    assert_eq!(open(&runtime, &open_id).state, fresh);
    assert_eq!(open(&runtime, &temporary).state, fresh);
    assert_eq!(saved_state(&paths, &closed_id), fresh);
    assert_eq!(runtime.open_chat(&closed_id).unwrap().state, fresh);
    assert_eq!(
        runtime.config().defaults.participants.persona.preset,
        "Ada"
    );
}

#[test]
fn a_patch_on_the_defaults_is_saved_and_kept() {
    let (paths, runtime) = runtime("defaults-patch");
    let patch = settings_patch!(
        global_banned_tokens: Some(vec!["ban".to_owned()]),
        connection_provider: Some(Some(openrouter::KEY)),
        connection_overrides: map(json!({"model": "m/two"})),
        sampler_overrides: map(json!({"temperature": 0.25})),
        sampler_hidden_groups: Some(vec!["penalties".to_owned()]),
        system_prompt: Some(name("Be terse.")),
        character: Some("Aria".to_owned()),
        character_overrides: map(json!({"scenario": "Tea."})),
    );
    runtime.update_defaults(&patch).unwrap();
    let saved = saved_config(&paths);
    assert_eq!(runtime.config(), saved);
    assert_eq!(saved.sampler_globals.banned_tokens, ["ban"]);
    let defaults = &saved.defaults;
    assert_eq!(defaults.connection.preset, None);
    assert_eq!(
        defaults.connection.overrides,
        map(json!({
            "provider": "openrouter",
            "protocol": "chat_completions",
            "model": "m/two"
        }))
    );
    let samplers = &defaults.samplers.chat_completions;
    assert_eq!(samplers.overrides, map(json!({"temperature": 0.25})));
    assert_eq!(samplers.hidden_groups, ["penalties"]);
    assert_eq!(
        defaults.prompt.system_prompt.overrides,
        map(json!({"content": "Be terse."}))
    );
    assert_eq!(defaults.participants.character.preset, "Aria");
    assert_eq!(
        defaults.participants.character.overrides,
        map(json!({"scenario": "Tea."}))
    );
    assert_eq!(defaults.leaf, None);
}

#[test]
fn a_patch_on_the_defaults_that_fails_keeps_nothing() {
    let (paths, runtime) = runtime("defaults-patch-fails");
    let patch = settings_patch!(
        global_banned_tokens: Some(vec!["ban".to_owned()]),
        persona: Some("Ada".to_owned()),
        character: Some("Nobody".to_owned()),
    );
    assert!(runtime.update_defaults(&patch).is_err());
    assert_eq!(runtime.config(), config());
    assert_eq!(saved_config(&paths), config());

    let patch = settings_patch!(sampler_overrides: map(json!({"temperature": 0.25})));
    let error = runtime.update_defaults(&patch).unwrap_err();
    assert!(matches!(chat_error(error), chat::Error::NoProvider));
    assert_eq!(runtime.config(), config());

    fs::create_dir_all(paths.config_file.with_extension("tmp")).unwrap();
    let patch = settings_patch!(persona: Some("Ada".to_owned()));
    let error = runtime.update_defaults(&patch).unwrap_err();
    assert!(matches!(error, runtime::Error::Config(_)), "{error}");
    assert_eq!(runtime.config(), config());
    assert_eq!(saved_config(&paths), config());
}

#[test]
fn saving_a_preset_from_the_defaults_writes_their_overrides_into_it() {
    let (paths, runtime) = runtime("defaults-save-preset");
    let error = runtime.save_default_preset(Kind::Connection).unwrap_err();
    assert!(matches!(chat_error(error), chat::Error::NoProvider));
    let patch = settings_patch!(
        system_prompt_preset: Some(name("Neutral")),
        system_prompt: Some(name("Be terse.")),
    );
    runtime.update_defaults(&patch).unwrap();
    runtime.save_default_preset(Kind::SystemPrompt).unwrap();
    let saved = saved_config(&paths);
    assert_eq!(runtime.config(), saved);
    let neutral = (saved.system_prompts.iter())
        .find(|prompt| prompt.name == "Neutral")
        .unwrap();
    assert_eq!(neutral.content, "Be terse.");
    assert!(saved.defaults.prompt.system_prompt.overrides.is_empty());

    let patch = settings_patch!(
        connection_preset: Some(name("Local")),
        sampler_overrides: map(json!({"temperature": 0.3})),
    );
    runtime.update_defaults(&patch).unwrap();
    let error = runtime
        .save_default_preset(Kind::TextCompletions)
        .unwrap_err();
    assert!(matches!(
        chat_error(error),
        chat::Error::NoSelection {
            kind: Kind::TextCompletions
        }
    ));
    let saved_as = runtime
        .save_default_preset_as(Kind::TextCompletions, " Cold ")
        .unwrap();
    assert_eq!(saved_as, "Cold");
    let saved = saved_config(&paths);
    assert_eq!(runtime.config(), saved);
    let cold = (saved.sampler_presets.text_completions.iter())
        .find(|preset| preset.name == "Cold")
        .unwrap();
    assert_eq!(cold.samplers.temperature, 0.3);
    let samplers = &saved.defaults.samplers.text_completions;
    assert_eq!(samplers.preset.as_deref(), Some("Cold"));
    assert!(samplers.overrides.is_empty());
    let error = runtime
        .save_default_preset_as(Kind::TextCompletions, "Cold")
        .unwrap_err();
    assert!(matches!(
        config_error(chat_error(error)),
        config::Error::NameTaken { .. }
    ));
}

#[test]
fn switching_a_selection_on_the_defaults_keeps_or_discards_its_changes() {
    let (paths, runtime) = runtime("defaults-switch");
    let patch = settings_patch!(
        connection_preset: Some(name("Local")),
        sampler_preset: Some(name("Precise")),
        sampler_overrides: map(json!({"top_k": 10})),
        persona: Some("Ada".to_owned()),
        persona_overrides: map(json!({"description": "Tired."})),
    );
    runtime.update_defaults(&patch).unwrap();
    let switch = |discard| {
        settings_patch!(
            sampler_preset: Some(name("Loose")),
            discard_sampler_overrides: discard,
        )
    };
    runtime.update_defaults(&switch(false)).unwrap();
    let samplers = runtime.config().defaults.samplers.text_completions;
    assert_eq!(samplers.preset.as_deref(), Some("Loose"));
    assert_eq!(samplers.overrides, map(json!({"top_k": 10})));
    let patch = SettingsPatch {
        sampler_preset: Some(name("Precise")),
        ..switch(true)
    };
    runtime.update_defaults(&patch).unwrap();
    let samplers = runtime.config().defaults.samplers.text_completions;
    assert_eq!(samplers.preset.as_deref(), Some("Precise"));
    assert!(samplers.overrides.is_empty());

    runtime
        .update_defaults(&settings_patch!(sampler_overrides: map(json!({"top_k": 20}))))
        .unwrap();
    runtime.save_default_preset(Kind::TextCompletions).unwrap();
    runtime.update_defaults(&switch(false)).unwrap();
    let saved = saved_config(&paths);
    let precise = (saved.sampler_presets.text_completions.iter())
        .find(|preset| preset.name == "Precise")
        .unwrap();
    assert_eq!(precise.samplers.top_k, 20);
    let samplers = &saved.defaults.samplers.text_completions;
    assert_eq!(samplers.preset.as_deref(), Some("Loose"));
    assert!(samplers.overrides.is_empty());

    runtime
        .update_defaults(&settings_patch!(persona: Some(builtin::DEFAULT_PERSONA.to_owned())))
        .unwrap();
    let persona = saved_config(&paths).defaults.participants.persona;
    assert_eq!(persona.preset, builtin::DEFAULT_PERSONA);
    assert!(persona.overrides.is_empty());
}

#[test]
fn the_settings_view_over_the_defaults_is_the_one_a_new_chat_shows() {
    let (_paths, runtime) = runtime("defaults-view");
    let id = runtime.create_chat(None);
    assert_eq!(
        runtime.default_settings().unwrap(),
        runtime.chat_settings(&id).unwrap()
    );
    let patch = settings_patch!(
        connection_preset: Some(name("Local")),
        sampler_preset: Some(name("Precise")),
        sampler_overrides: map(json!({"top_k": 10})),
        persona: Some("Ada".to_owned()),
    );
    runtime.update_defaults(&patch).unwrap();
    let view = runtime.default_settings().unwrap();
    assert_ne!(view, runtime.chat_settings(&id).unwrap());
    assert_eq!(view.connection_preset.as_deref(), Some("Local"));
    assert_eq!(view.connection_protocol, Some(Protocol::TextCompletions));
    assert_eq!(view.sampler_preset.as_deref(), Some("Precise"));
    assert_eq!(view.persona, "Ada");
    assert!(!view.samplers.sampler_fields.is_empty());
    let id = runtime.create_chat(None);
    assert_eq!(view, runtime.chat_settings(&id).unwrap());
}

// Renames and deletes follow every reference.

/// Each kind's preset in the config, the one every site of a propagation test names.
const PRESETS: [(Kind, &str); 8] = [
    (Kind::Connection, "Local"),
    (Kind::ChatCompletions, "Creative"),
    (Kind::TextCompletions, "Precise"),
    (Kind::SystemPrompt, "Neutral"),
    (Kind::ContextTemplate, "Story"),
    (Kind::InstructTemplate, "Plain"),
    (Kind::Persona, "Ada"),
    (Kind::Character, "Aria"),
];

/// Every site a preset's name lives in, each selecting every kind's preset with overrides.
struct Sites {
    paths: Paths,
    runtime: Runtime,
    temporary: String,
    saved: String,
    unsaved: String,
    closed: String,
}

fn sites(test: &str) -> Sites {
    let mut value = config_value();
    value["defaults"] = json!({
        "connection": {"preset": "Local", "overrides": {"port": 6000}},
        "samplers": {
            "chat_completions": {"preset": "Creative", "overrides": {"temperature": 0.7}},
            "text_completions": {"preset": "Precise", "overrides": {"top_k": 10}}
        },
        "prompt": {
            "system_prompt": {"preset": "Neutral", "overrides": {"content": "Be terse."}},
            "context_template": {"preset": "Story"},
            "instruct_template": {"preset": "Plain"}
        },
        "participants": {
            "persona": {"preset": "Ada", "overrides": {"description": "Tired."}},
            "character": {"preset": "Aria", "overrides": {"scenario": "Tea."}}
        }
    });
    let (paths, runtime) = scratch::seeded(test, &value.to_string());
    let closed = runtime.create_chat(None);
    runtime.rename_chat(&closed, "Closed").unwrap();
    runtime.close_chat(&closed).unwrap();
    let saved = runtime.create_chat(None);
    runtime.rename_chat(&saved, "Saved").unwrap();
    let unsaved = runtime.create_chat(None);
    let temporary = runtime.create_temporary_chat(None);
    Sites {
        paths,
        runtime,
        temporary,
        saved,
        unsaved,
        closed,
    }
}

impl Sites {
    /// The defaults in memory and saved, the temporary chat, the open saved chat in memory and
    /// saved, the open unsaved chat in memory and written once it was, and the closed chat saved.
    fn states(&self) -> Vec<(&'static str, chat::State)> {
        let (paths, runtime) = (&self.paths, &self.runtime);
        let mut states = vec![
            ("defaults", runtime.config().defaults),
            ("saved defaults", saved_config(paths).defaults),
            ("temporary chat", open(runtime, &self.temporary).state),
            ("open saved chat", open(runtime, &self.saved).state),
            ("saved chat's file", saved_state(paths, &self.saved)),
            ("open unsaved chat", open(runtime, &self.unsaved).state),
            ("closed chat's file", saved_state(paths, &self.closed)),
        ];
        if self.unsaved_file().exists() {
            states.push(("unsaved chat's file", saved_state(paths, &self.unsaved)));
        }
        states
    }

    fn unsaved_file(&self) -> PathBuf {
        self.paths.chats_dir.join(&self.unsaved).join("state.json")
    }

    fn assert_every_site(&self, kind: Kind, expected: &chat::State) {
        for (site, state) in self.states() {
            assert_eq!(&state, expected, "{kind:?} at the {site}");
        }
        assert!(
            self.unsaved_file().exists(),
            "{kind:?} left the unsaved chat unwritten"
        );
        let unsaved = self.paths.chats_dir.join(&self.unsaved);
        assert!(
            !unsaved.join("meta.json").exists(),
            "{kind:?} saved the unsaved chat"
        );
        assert!(!self.runtime.catalog().contains_key(&self.unsaved));
    }
}

fn reselect(state: &mut chat::State, kind: Kind, name: Option<&str>) {
    let name = name.map(str::to_owned);
    let (participants, prompt) = (&mut state.participants, &mut state.prompt);
    match kind {
        Kind::Connection => state.connection.preset = name,
        Kind::ChatCompletions => state.samplers.chat_completions.preset = name,
        Kind::TextCompletions => state.samplers.text_completions.preset = name,
        Kind::SystemPrompt => prompt.system_prompt.preset = name,
        Kind::ContextTemplate => prompt.context_template.preset = name,
        Kind::InstructTemplate => prompt.instruct_template.preset = name,
        Kind::Persona => participants.persona.preset = name.unwrap(),
        Kind::Character => participants.character.preset = name.unwrap(),
    }
}

fn clear_overrides(state: &mut chat::State, kind: Kind) {
    match kind {
        Kind::Connection => state.connection.overrides.clear(),
        Kind::ChatCompletions => state.samplers.chat_completions.overrides.clear(),
        Kind::TextCompletions => state.samplers.text_completions.overrides.clear(),
        Kind::SystemPrompt => state.prompt.system_prompt.overrides.clear(),
        Kind::ContextTemplate | Kind::InstructTemplate => {}
        Kind::Persona => state.participants.persona.overrides.clear(),
        Kind::Character => state.participants.character.overrides.clear(),
    }
}

/// The open saved chat's prompt inputs, which name its instruct template.
fn inputs(sites: &Sites) -> Inputs {
    let config = sites.runtime.config();
    Inputs::freeze(&open(&sites.runtime, &sites.saved), &config).unwrap()
}

#[test]
fn a_rename_follows_every_reference_to_the_preset() {
    for (kind, name) in PRESETS {
        let sites = sites(&format!("propagate-rename-{kind:?}"));
        let runtime = &sites.runtime;
        let mut expected = runtime.config().defaults;
        assert_eq!(expected.selection(kind), Some(name));
        let before = inputs(&sites);
        runtime.parity(|parity| parity.record(&before, 12));
        let saved = runtime
            .rename_preset(kind, name, &format!(" {name} 2 "))
            .unwrap();
        let new_name = format!("{name} 2");
        assert_eq!(saved, new_name);
        for config in [runtime.config(), saved_config(&sites.paths)] {
            assert!(config.item_exists(kind, &new_name), "{kind:?}");
            assert!(!config.item_exists(kind, name), "{kind:?}");
        }
        reselect(&mut expected, kind, Some(&new_name));
        sites.assert_every_site(kind, &expected);
        let after = inputs(&sites);
        let deltas = runtime.parity(|parity| (parity.delta(&before), parity.delta(&after)));
        if kind == Kind::InstructTemplate {
            assert_eq!(after.instruct_template.as_deref(), Some("Plain 2"));
            assert_eq!(deltas, (None, Some(12)));
        } else {
            assert_eq!(deltas.0, Some(12), "{kind:?}");
        }
    }
}

#[test]
fn a_delete_resolves_every_reference_as_a_load_does() {
    for (kind, name) in PRESETS {
        let sites = sites(&format!("propagate-delete-{kind:?}"));
        let runtime = &sites.runtime;
        let closed_dir = sites.paths.chats_dir.join(&sites.closed);
        let lazy = chat::Bundle::read(&closed_dir).unwrap();
        let mut expected = runtime.config().defaults;
        runtime.delete_preset(kind, name).unwrap();
        for config in [runtime.config(), saved_config(&sites.paths)] {
            assert!(!config.item_exists(kind, name), "{kind:?}");
        }
        reselect(&mut expected, kind, kind.default_name());
        if kind != Kind::Connection {
            clear_overrides(&mut expected, kind);
        }
        let loaded = sites.paths.chats_dir.with_file_name("lazy");
        lazy.write(&loaded).unwrap();
        let normalized = Chat::load(&loaded, &runtime.config()).unwrap().state;
        assert_eq!(normalized, expected, "{kind:?} as a load normalizes it");
        sites.assert_every_site(kind, &expected);
    }
    let sites = sites("propagate-delete-default");
    let error = sites
        .runtime
        .delete_preset(Kind::Persona, builtin::DEFAULT_PERSONA)
        .unwrap_err();
    assert!(matches!(
        error,
        runtime::Error::Config(config::Error::DeleteDefault { .. })
    ));
}

#[test]
fn a_connection_delete_keeps_and_refreshes_the_connection_overrides() {
    let sites = sites("propagate-delete-connection");
    let runtime = &sites.runtime;
    let patch = settings_patch!(connection_overrides: map(json!({"provider": "openrouter"})));
    runtime.update_chat_settings(&sites.saved, &patch).unwrap();
    runtime.delete_preset(Kind::Connection, "Local").unwrap();
    let connection = open(runtime, &sites.saved).state.connection;
    assert_eq!(connection.preset, None);
    assert_eq!(
        connection.overrides,
        map(json!({"port": 6000, "provider": "openrouter", "protocol": "chat_completions"}))
    );
    assert_eq!(
        saved_state(&sites.paths, &sites.saved).connection,
        connection
    );
}

#[test]
fn a_bundle_left_naming_the_old_preset_is_reported_after_every_other_site_changed() {
    let sites = sites("propagate-incomplete");
    let runtime = &sites.runtime;
    let other = runtime.create_chat(None);
    runtime.rename_chat(&other, "Other").unwrap();
    runtime.close_chat(&other).unwrap();
    let closed_dir = sites.paths.chats_dir.join(&sites.closed);
    fs::create_dir(closed_dir.join("state.tmp")).unwrap();
    let mut expected = runtime.config().defaults;
    let error = runtime.delete_preset(Kind::Persona, "Ada").unwrap_err();
    assert_eq!(
        error.to_string(),
        "Done, but 1 chat(s) still name the old persona: Closed."
    );
    assert!(matches!(
        error,
        runtime::Error::PropagationIncomplete { chats, .. } if chats == ["Closed"]
    ));
    let persona = &saved_state(&sites.paths, &sites.closed)
        .participants
        .persona;
    assert_eq!(persona.preset, "Ada");
    reselect(&mut expected, Kind::Persona, Some(builtin::DEFAULT_PERSONA));
    clear_overrides(&mut expected, Kind::Persona);
    assert_eq!(saved_state(&sites.paths, &other), expected);
    for (site, state) in sites.states() {
        if site != "closed chat's file" {
            assert_eq!(state, expected, "the {site}");
        }
    }
    assert!(!runtime.config().item_exists(Kind::Persona, "Ada"));
}

#[test]
fn an_open_chat_is_written_from_memory() {
    let sites = sites("propagate-memory");
    let runtime = &sites.runtime;
    let hide = |chat: &mut Chat| {
        chat.state.samplers.chat_completions.hidden_groups = vec!["penalties".to_owned()];
    };
    for id in [&sites.saved, &sites.unsaved] {
        runtime.with_chat(id, hide).unwrap();
    }
    runtime
       .rename_preset(Kind::Persona, "Ada", "Augusta")
        .unwrap();
    for id in [&sites.saved, &sites.unsaved] {
        let state = open(runtime, id).state;
        assert_eq!(state.participants.persona.preset, "Augusta");
        assert_eq!(saved_state(&sites.paths, id), state);
    }
    runtime.delete_preset(Kind::Character, "Aria").unwrap();
    for id in [&sites.saved, &sites.unsaved] {
        let state = open(runtime, id).state;
        assert_eq!(
            state.participants.character.preset,
            builtin::DEFAULT_CHARACTER
        );
        assert_eq!(state.samplers.chat_completions.hidden_groups, ["penalties"]);
        assert_eq!(saved_state(&sites.paths, id), state);
    }
    assert!(!sites.paths.chats_dir.join(&sites.temporary).exists());
}

#[test]
fn a_rename_to_the_same_name_touches_nothing() {
    let sites = sites("propagate-same-name");
    let runtime = &sites.runtime;
    let closed_dir = sites.paths.chats_dir.join(&sites.closed);
    fs::create_dir(closed_dir.join("state.tmp")).unwrap();
    let before = sites.states();
    let files = [&sites.saved, &sites.closed].map(|id| {
        let path = sites.paths.chats_dir.join(id).join("state.json");
        fs::metadata(path).unwrap().modified().unwrap()
    });
    let inputs = inputs(&sites);
    runtime.parity(|parity| parity.record(&inputs, 12));
    for (kind, name) in PRESETS {
        let saved = runtime
            .rename_preset(kind, name, &format!(" {name} "))
            .unwrap();
        assert_eq!(saved, name);
    }
    assert_eq!(sites.states(), before);
    assert!(!sites.unsaved_file().exists());
    let after = [&sites.saved, &sites.closed].map(|id| {
        let path = sites.paths.chats_dir.join(id).join("state.json");
        fs::metadata(path).unwrap().modified().unwrap()
    });
    assert_eq!(after, files);
    assert_eq!(runtime.parity(|parity| parity.delta(&inputs)), Some(12));
}

// Account renames and deletes follow every reference.

fn api_key(key: &str) -> Value {
    json!({"type": "api_key", "api_key": key})
}

/// OpenRouter's accounts Personal and Work, KoboldCPP's Personal; two OpenRouter presets and the
/// local one on Personal; the defaults, and every chat copying them, on Router overriding Work;
/// and a chat on Local overriding a Work KoboldCPP does not have, which no OpenRouter change
/// touches.
fn account_sites(test: &str) -> (Sites, String) {
    let mut value = config_value();
    value["connection_presets"] = json!([
        {"name": "Local", "provider": "koboldcpp", "protocol": "text_completions",
         "account": "Personal"},
        {"name": "Router", "provider": "openrouter", "protocol": "chat_completions",
         "account": "Personal"},
        {"name": "Router B", "provider": "openrouter", "protocol": "chat_completions",
         "account": "Personal"}
    ]);
    value["defaults"] = json!({
        "connection": {"preset": "Router", "overrides": {"account": "Work"}}
    });
    let (paths, runtime) = scratch::seeded(test, &value.to_string());
    runtime
        .set_credential(openrouter::KEY, "Personal", api_key("personal"))
        .unwrap();
    runtime
        .set_credential(openrouter::KEY, "Work", api_key("work"))
        .unwrap();
    runtime
        .set_credential(koboldcpp::KEY, "Personal", api_key("local"))
        .unwrap();
    let local = runtime.create_chat(None);
    let patch = settings_patch!(connection_preset: Some(name("Local")));
    runtime.update_chat_settings(&local, &patch).unwrap();
    let patch = settings_patch!(connection_overrides: map(json!({"account": "Work"})));
    runtime.update_chat_settings(&local, &patch).unwrap();
    let closed = runtime.create_chat(None);
    runtime.rename_chat(&closed, "Closed").unwrap();
    runtime.close_chat(&closed).unwrap();
    let saved = runtime.create_chat(None);
    runtime.rename_chat(&saved, "Saved").unwrap();
    let unsaved = runtime.create_chat(None);
    let temporary = runtime.create_temporary_chat(None);
    let sites = Sites {
        paths,
        runtime,
        temporary,
        saved,
        unsaved,
        closed,
    };
    (sites, local)
}

fn preset_accounts(config: &Config) -> Vec<(String, Option<String>)> {
    (config.connection_presets.iter())
        .map(|preset| (preset.name.clone(), preset.account.clone()))
        .collect()
}

fn named_accounts(names: [(&str, Option<&str>); 3]) -> Vec<(String, Option<String>)> {
    (names.into_iter())
        .map(|(preset, account)| (preset.to_owned(), account.map(str::to_owned)))
        .collect()
}

/// The chat on Local still overrides the account Work.
fn assert_local_untouched(sites: &Sites, local: &str) {
    let expected = map(json!({"account": "Work"}));
    let connection = open(&sites.runtime, local).state.connection;
    assert_eq!(connection.overrides, expected);
    assert_eq!(
        saved_state(&sites.paths, local).connection.overrides,
        expected
    );
}

#[test]
fn an_account_rename_follows_every_reference_to_it() {
    let (sites, local) = account_sites("propagate-account-rename");
    let runtime = &sites.runtime;
    let mut expected = runtime.config().defaults;
    let renamed = runtime
        .rename_account(openrouter::KEY, "Work", " Office  Two ")
        .unwrap();
    assert_eq!(renamed, "Office Two");
    (expected.connection.overrides).insert("account".to_owned(), json!("Office Two"));
    sites.assert_every_site(Kind::Connection, &expected);
    assert_local_untouched(&sites, &local);

    runtime
        .rename_account(openrouter::KEY, "Personal", "Home")
        .unwrap();
    let presets = named_accounts([
        ("Local", Some("Personal")),
        ("Router", Some("Home")),
        ("Router B", Some("Home")),
    ]);
    for config in [runtime.config(), saved_config(&sites.paths)] {
        assert_eq!(preset_accounts(&config), presets);
    }
    sites.assert_every_site(Kind::Connection, &expected);
    assert_eq!(
        runtime.accounts(openrouter::KEY).unwrap(),
        ["Home", "Office Two"]
    );
    assert_eq!(runtime.accounts(koboldcpp::KEY).unwrap(), ["Personal"]);
    let key = |account: &str| runtime.api_key(openrouter::KEY, account).unwrap();
    assert_eq!(key("Home").as_deref(), Some("personal"));
    assert_eq!(key("Office Two").as_deref(), Some("work"));
}

#[test]
fn an_account_delete_leaves_every_reference_to_it_naming_none() {
    let (sites, local) = account_sites("propagate-account-delete");
    let runtime = &sites.runtime;
    let mut expected = runtime.config().defaults;
    runtime.remove_account(openrouter::KEY, "Work").unwrap();
    (expected.connection.overrides).insert("account".to_owned(), Value::Null);
    sites.assert_every_site(Kind::Connection, &expected);
    assert_local_untouched(&sites, &local);
    let chat = open(runtime, &sites.saved);
    let setting = chat.setting(&runtime.config(), Kind::Connection, "account");
    assert_eq!(setting.unwrap().value, Value::Null, "the chat names none");

    runtime.remove_account(openrouter::KEY, "Personal").unwrap();
    let presets = named_accounts([
        ("Local", Some("Personal")),
        ("Router", None),
        ("Router B", None),
    ]);
    for config in [runtime.config(), saved_config(&sites.paths)] {
        assert_eq!(preset_accounts(&config), presets);
    }
    sites.assert_every_site(Kind::Connection, &expected);
    assert_eq!(
        runtime.accounts(openrouter::KEY).unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(runtime.accounts(koboldcpp::KEY).unwrap(), ["Personal"]);
    let entries: Value =
        serde_json::from_str(&fs::read_to_string(&sites.paths.credentials_file).unwrap()).unwrap();
    assert_eq!(
        entries["accounts"],
        json!({"koboldcpp": {"Personal": api_key("local")}})
    );
    let error = runtime
        .remove_account(openrouter::KEY, "Personal")
        .unwrap_err();
    assert!(matches!(error, runtime::Error::UnknownAccount { .. }));
    sites.assert_every_site(Kind::Connection, &expected);
}

#[test]
fn a_preset_whose_provider_changes_names_no_account() {
    let (sites, _) = account_sites("account-provider-change");
    let runtime = &sites.runtime;
    let values = map(json!({"provider": "koboldcpp", "protocol": "text_completions"}));
    runtime
        .save_library_object(Kind::Connection, Some("Router B"), "Router B", &values)
        .unwrap();
    let values = map(json!({"model": "m/two"}));
    runtime
        .save_library_object(Kind::Connection, Some("Router"), "Router", &values)
        .unwrap();
    assert_eq!(
        preset_accounts(&runtime.config()),
        named_accounts([
            ("Local", Some("Personal")),
            ("Router", Some("Personal")),
            ("Router B", None),
        ])
    );
    let chat = runtime.create_chat(None);
    let patch = settings_patch!(connection_overrides: map(json!({"account": "Work"})));
    runtime.update_chat_settings(&chat, &patch).unwrap();
    let patch = settings_patch!(connection_overrides: map(json!({"provider": "koboldcpp"})));
    runtime.update_chat_settings(&chat, &patch).unwrap();
    let overrides = open(runtime, &chat).state.connection.overrides;
    assert!(!overrides.contains_key("account"), "{overrides:?}");
}
