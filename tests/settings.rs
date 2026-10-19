use std::fs;

use ashyo::chat::{self, Chat, Setting, SettingsPatch, Store, parse_state, state_to_string};
use ashyo::config::{
    self, Config, ContextRow, ContextSection, EndpointIntent, Kind, Protocol, StopSequence, builtin, sampler_active,
};
use ashyo::prompt::Inputs;
use ashyo::provider::{koboldcpp, openai_compatible, openrouter};
use ashyo::runtime::{self, Paths, Runtime, StreamEvent};
use ashyo::settings_patch;
use ashyo::view::{Control, LabeledOption, LibraryItem, Number, appearance_fields};
use serde_json::{Map, Value, json};
use strum::IntoEnumIterator;

use crate::json;
use crate::scratch;
use crate::staging;

use json::map;
use scratch::seeded;
use staging::{api_key, live_chat};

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
        "characters": [{"name": "Aria", "description": "Her."}],
        "lore_books": [{"name": "World"}, {"name": "Kingdoms"}]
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

fn select_every_kind(chat: &mut Chat) {
    let state = &mut chat.state;
    state.connection.preset = name("Local");
    state.samplers.chat_completions.preset = name("Creative");
    state.samplers.text_completions.preset = name("Precise");
    state.prompt.system_prompt.preset = name("Neutral");
    state.prompt.context_template.preset = name("Story");
    state.prompt.instruct_template.preset = name("Plain");
    state.participants.persona.preset = "Ada".to_owned();
    state.participants.character.preset = "Aria".to_owned();
}

#[test]
fn every_kind_reads_its_selection_through_its_overrides() {
    let config = config();
    let mut chat = Chat::new(None);
    select_every_kind(&mut chat);
    let cases = [
        (Kind::Connection, "port", json!(5002), json!(6000)),
        (Kind::ChatCompletions, "temperature", json!(1.5), json!(0.7)),
        (Kind::TextCompletions, "top_k", json!(40), json!(10)),
        (Kind::SystemPrompt, "content", json!("Be brief."), json!("Be terse.")),
        (Kind::Persona, "description", json!("Me."), json!("Tired.")),
        (Kind::Character, "description", json!("Her."), json!("Kind.")),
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
    for (kind, key, base) in
        [(Kind::ContextTemplate, "chat_start", json!("---")), (Kind::InstructTemplate, "user_prefix", json!("U: "))]
    {
        let read = setting(&chat, &config, kind, key);
        assert_eq!((read.value, read.base), (base.clone(), base), "{kind}");
    }
}

#[test]
fn without_a_selection_a_kind_reads_its_default() {
    let config = config();
    let mut chat = Chat::new(None);
    assert_eq!(setting(&chat, &config, Kind::Connection, "allow_fallback_providers").base, json!(true));
    assert_eq!(setting(&chat, &config, Kind::Connection, "provider").base, Value::Null);
    assert_eq!(setting(&chat, &config, Kind::TextCompletions, "temperature").base, json!(1));
    assert_eq!(setting(&chat, &config, Kind::ChatCompletions, "top_p").base, json!(1));
    chat.state.prompt.system_prompt.preset = None;
    chat.state.prompt.context_template.preset = name("Gone");
    assert_eq!(setting(&chat, &config, Kind::SystemPrompt, "content").base, json!(""));
    assert_eq!(setting(&chat, &config, Kind::ContextTemplate, "chat_start").base, json!(""));
}

#[test]
fn a_setting_reads_each_field_as_its_whole_preset_serializes_it() {
    let config = config();
    let mut chat = Chat::new(None);
    for selected in [false, true] {
        if selected {
            select_every_kind(&mut chat);
        }
        for kind in Kind::iter() {
            for (key, value) in config.current_fields(kind, chat.state.selection(kind)).unwrap() {
                let base = setting(&chat, &config, kind, &key).base;
                assert!(base == value || kind == Kind::Connection && value.is_null(), "{kind} {key}");
            }
        }
    }
}

#[test]
fn a_null_connection_field_takes_the_providers_value() {
    let config = config();
    let mut chat = Chat::new(None);
    chat.state.connection.preset = name("Local");
    assert_eq!(setting(&chat, &config, Kind::Connection, "address").base, json!("127.0.0.1"));
    assert_eq!(setting(&chat, &config, Kind::Connection, "account").base, Value::Null);
    chat.state.connection.preset = name("Router");
    assert_eq!(setting(&chat, &config, Kind::Connection, "address").base, json!("openrouter.ai"));
    assert_eq!(setting(&chat, &config, Kind::Connection, "port").base, Value::Null);
    chat.state.connection.preset = None;
    chat.state.connection.overrides = map(json!({"provider": "koboldcpp"}));
    assert_eq!(setting(&chat, &config, Kind::Connection, "port").base, json!(5001));
}

#[test]
fn reading_an_unknown_field_names_its_path() {
    let config = config();
    let chat = Chat::new(None);
    let error = chat.setting(&config, Kind::Persona, "nope").unwrap_err();
    assert_eq!(error_path(error), "state.participants.persona.overrides.nope");
}

#[test]
fn an_override_is_stored_while_it_differs_from_the_base() {
    let config = config();
    let mut chat = Chat::new(None);
    chat.state.samplers.text_completions.preset = name("Precise");
    let kind = Kind::TextCompletions;
    chat.set_setting(&config, kind, "temperature", &json!(0.5)).unwrap();
    assert!(chat.state.samplers.text_completions.overrides.is_empty());
    chat.set_setting(&config, kind, "temperature", &json!(0.9)).unwrap();
    assert_eq!(chat.state.samplers.text_completions.overrides, map(json!({"temperature": 0.9})));
    chat.set_setting(&config, kind, "temperature", &json!(0.5)).unwrap();
    assert!(chat.state.samplers.text_completions.overrides.is_empty());

    chat.state.samplers.text_completions.preset = None;
    let decoded = chat.set_setting(&config, kind, "temperature", &json!(1.0)).unwrap();
    assert_eq!(decoded, json!(1));
    assert!(chat.state.samplers.text_completions.overrides.is_empty());
    chat.set_setting(&config, Kind::Connection, "account", &json!("  ")).unwrap();
    assert!(chat.state.connection.overrides.is_empty());
}

#[test]
fn setting_rejects_invalid_values_unknown_fields_names_and_templates() {
    let config = config();
    let mut chat = Chat::new(None);
    let kind = Kind::TextCompletions;
    let error = chat.set_setting(&config, kind, "mirostat_mode", &json!(3)).unwrap_err();
    assert_eq!(error_path(error), "state.samplers.text_completions.overrides.mirostat_mode");
    let error = chat.set_setting(&config, kind, "nope", &json!(1)).unwrap_err();
    assert_eq!(error_path(error), "state.samplers.text_completions.overrides.nope");
    let error = chat.set_setting(&config, Kind::Persona, "name", &json!("Me")).unwrap_err();
    assert!(matches!(config_error(error), config::Error::NotOverridable { .. }));
    let error = chat.set_setting(&config, Kind::Connection, "provider", &json!("nobody")).unwrap_err();
    assert_eq!(error_path(error), "state.connection.overrides.provider");
    for kind in [Kind::ContextTemplate, Kind::InstructTemplate] {
        let error = chat.set_setting(&config, kind, "chat_start", &json!("x")).unwrap_err();
        assert!(matches!(error, chat::Error::NoOverrides { kind: k } if k == kind));
    }
    assert!(chat.state.samplers.text_completions.overrides.is_empty());
}

#[test]
fn resetting_removes_one_override() {
    let mut config = config();
    let mut chat = Chat::new(None);
    let overrides = json!({"description": "Kind.", "personality": "Shy.", "scenario": "Tea."});
    chat.state.participants.character.overrides = map(overrides);
    let reset = |key: &str| settings_patch!(character_resets: vec![key.to_owned()]);
    update(&mut chat, &mut config, reset("description")).unwrap();
    let kept = &chat.state.participants.character.overrides;
    assert_eq!(kept.keys().collect::<Vec<_>>(), ["personality", "scenario"], "the others in their order");
    let error = update(&mut chat, &mut config, reset("nope")).unwrap_err();
    assert_eq!(error_path(error), "state.participants.character.overrides.nope");
    assert!(matches!(
        config_error(update(&mut chat, &mut config, reset("name")).unwrap_err()),
        config::Error::NotOverridable { .. }
    ));
}

#[test]
fn overrides_round_trip_through_state_json_sparsely() {
    let config = config();
    let mut chat = Chat::new(None);
    chat.state.samplers.text_completions.preset = name("Precise");
    chat.set_setting(&config, Kind::TextCompletions, "top_p", &json!(0.5)).unwrap();
    chat.set_setting(&config, Kind::TextCompletions, "top_k", &json!(40)).unwrap();
    let text = state_to_string(&chat.state);
    let parsed = parse_state(&text).unwrap();
    assert_eq!(parsed, chat.state);
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["samplers"]["text_completions"]["overrides"], json!({"top_p": 0.5}));
}

#[test]
fn selecting_a_connection_preset_clears_its_overrides() {
    let mut config = config();
    let mut chat = Chat::new(None);
    chat.state.connection.overrides = map(json!({"port": 7000}));
    update(&mut chat, &mut config, settings_patch!(connection_preset: Some(name("Local")))).unwrap();
    assert_eq!(chat.state.connection.preset, name("Local"));
    assert!(chat.state.connection.overrides.is_empty());
    assert_eq!(chat.provider(&config), Some(koboldcpp::KEY));
    assert_eq!(chat.protocol(&config), Some(Protocol::TextCompletions));
    assert!(chat.time_modified.is_some());

    let error = update(&mut chat, &mut config, settings_patch!(connection_preset: Some(name("Nope")))).unwrap_err();
    assert!(matches!(config_error(error), config::Error::UnknownItem { kind: Kind::Connection, .. }));
    update(&mut chat, &mut config, settings_patch!(connection_preset: Some(None))).unwrap();
    assert_eq!(chat.state.connection.preset, None);
    assert_eq!(chat.provider(&config), None);
    assert_eq!(chat.protocol(&config), None);
}

#[test]
fn choosing_a_provider_overrides_it_and_derives_the_protocol() {
    let mut config = config();
    let mut chat = local_chat(&mut config);
    chat.state.connection.overrides = map(json!({"port": 7000}));
    update(&mut chat, &mut config, settings_patch!(connection_provider: Some(Some(openrouter::KEY)))).unwrap();
    assert_eq!(chat.state.connection.preset, name("Local"));
    assert_eq!(chat.state.connection.overrides, map(json!({"provider": "openrouter", "protocol": "chat_completions"})));
    assert_eq!(chat.protocol(&config), Some(Protocol::ChatCompletions));

    update(&mut chat, &mut config, settings_patch!(connection_provider: Some(None))).unwrap();
    assert_eq!(chat.state.connection.preset, None);
    assert!(chat.state.connection.overrides.is_empty());

    update(&mut chat, &mut config, settings_patch!(connection_provider: Some(Some(koboldcpp::KEY)))).unwrap();
    assert_eq!(chat.state.connection.overrides, map(json!({"provider": "koboldcpp", "protocol": "text_completions"})));
}

#[test]
fn a_protocol_the_provider_does_not_speak_becomes_its_first() {
    let mut config = config();
    let mut chat = local_chat(&mut config);
    update(&mut chat, &mut config, settings_patch!(connection_protocol: Some(Protocol::ChatCompletions))).unwrap();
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
    assert_eq!(chat.state.connection.overrides, map(json!({"port": 7000, "account": "Work"})));
    update(&mut chat, &mut config, settings_patch!(connection_resets: vec!["port".to_owned()])).unwrap();
    assert_eq!(chat.state.connection.overrides, map(json!({"account": "Work"})));
    let error = update(&mut chat, &mut config, settings_patch!(connection_overrides: map(json!({"port": "high"}))))
        .unwrap_err();
    assert_eq!(error_path(error), "state.connection.overrides.port");
}

#[test]
fn sampler_changes_need_a_provider() {
    let mut config = config();
    let mut chat = Chat::new(None);
    let error = update(&mut chat, &mut config, settings_patch!(sampler_preset: Some(name("Precise")))).unwrap_err();
    assert!(matches!(error, chat::Error::NoProvider));
}

#[test]
fn a_sampler_preset_change_discards_overrides_only_when_asked() {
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
    assert!(matches!(config_error(error), config::Error::UnknownItem { kind: Kind::TextCompletions, .. }));
}

#[test]
fn sampler_resets_defaults_and_overrides() {
    let mut config = config();
    let mut chat = local_chat(&mut config);
    chat.state.samplers.text_completions.preset = name("Precise");
    update(&mut chat, &mut config, settings_patch!(use_sampler_defaults: true)).unwrap();
    assert_eq!(chat.state.samplers.text_completions.overrides, map(json!({"temperature": 1, "top_k": 0})));
    update(
        &mut chat,
        &mut config,
        settings_patch!(
            sampler_resets: vec!["top_k".to_owned()],
            sampler_overrides: map(json!({"stop": ["END"]})),
        ),
    )
    .unwrap();
    let samplers = &chat.state.samplers.text_completions;
    assert_eq!(samplers.overrides, map(json!({"temperature": 1, "stop": ["END"]})));
    for patch in [
        settings_patch!(sampler_resets: vec!["name".to_owned()]),
        settings_patch!(sampler_overrides: map(json!({"name": "x"}))),
    ] {
        let error = update(&mut chat, &mut config, patch).unwrap_err();
        assert_eq!(error_path(error), "state.samplers.text_completions.overrides.name");
    }
}

#[test]
fn the_system_prompt_keeps_its_override_across_selections() {
    let mut config = config();
    let mut chat = Chat::new(None);
    let content = |chat: &Chat| chat.state.prompt.system_prompt.overrides.get("content").cloned();
    update(&mut chat, &mut config, settings_patch!(system_prompt: Some(name("Be terse.")))).unwrap();
    update(&mut chat, &mut config, settings_patch!(system_prompt_preset: Some(name("Neutral")))).unwrap();
    assert_eq!(chat.state.prompt.system_prompt.preset, name("Neutral"));
    assert_eq!(content(&chat), Some(json!("Be terse.")));
    update(&mut chat, &mut config, settings_patch!(discard_system_prompt_override: true)).unwrap();
    assert_eq!(content(&chat), None);
    update(&mut chat, &mut config, settings_patch!(system_prompt: Some(name("Be brief.")))).unwrap();
    assert_eq!(content(&chat), None);
    update(&mut chat, &mut config, settings_patch!(system_prompt: Some(name("Be kind.")))).unwrap();
    update(&mut chat, &mut config, settings_patch!(system_prompt: Some(None), system_prompt_preset: Some(None)))
        .unwrap();
    assert_eq!(content(&chat), None);
    assert_eq!(chat.state.prompt.system_prompt.preset, None);
    assert_eq!(setting(&chat, &config, Kind::SystemPrompt, "content").base, json!(""));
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
    update(&mut chat, &mut config, settings_patch!(context_template: Some(None))).unwrap();
    assert_eq!(chat.state.prompt.context_template.preset, None);
    assert_eq!(setting(&chat, &config, Kind::ContextTemplate, "chat_start").base, json!(""));
    let error = update(&mut chat, &mut config, settings_patch!(instruct_template: Some(name("Nope")))).unwrap_err();
    assert!(matches!(config_error(error), config::Error::UnknownItem { kind: Kind::InstructTemplate, .. }));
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
    assert!(matches!(config_error(error), config::Error::UnknownItem { kind: Kind::Persona, .. }));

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
    assert_eq!(chat.state.participants.character.overrides, map(json!({"scenario": "Tea."})));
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

fn add_nyx(config: &mut Config) {
    let values = map(json!({
        "description": "Cat.",
        "greetings": [
            "  You made it after all.  ",
            " \n ",
            {"text": "Gone for good.", "enabled": false},
            "Back again?",
            "{{char}} waits for {{user}} by the gate."
        ]
    }));
    config.create_item(Kind::Character, None, "Nyx", &values).unwrap();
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
    assert_eq!(chat.leaf(), Some(turn.id), "and the leaf");
    assert!(turn.enabled);
    assert_eq!(turn.active_message, Some(0));
    assert_eq!(contents(turn), ["You made it after all.", "Back again?", "Nyx waits for Ada by the gate."]);
    for message in &turn.alternates {
        let chat::Message::Human(message) = message else {
            panic!("a greeting is not a human message: {message:?}");
        };
        assert_eq!(message.role, chat::Role::Assistant);
        assert_eq!(&*message.participant, "Nyx");
    }
    let greeting = chat::HumanMessage::new(&chat, &config, "Hello.".to_owned());
    assert_eq!((greeting.role, &*greeting.participant), (chat::Role::User, "Ada"));
}

#[test]
fn greetings_are_formatted_as_the_context_template_sets() {
    let mut config = config();
    add_nyx(&mut config);
    config
        .update_item(Kind::ContextTemplate, "Story", &map(json!({"normalize_whitespace": true, "trim_spaces": false})))
        .unwrap();
    let values = map(json!({"greetings": ["Hi.\n\n\n\nBye.  ", "  Hm.  "]}));
    config.update_item(Kind::Character, "Nyx", &values).unwrap();
    let mut chat = Chat::new(None);
    let patch = SettingsPatch { context_template: Some(name("Story")), ..select_nyx() };
    update(&mut chat, &mut config, patch).unwrap();
    assert_eq!(contents(chat.tail_turn().unwrap()), ["Hi.\n\nBye.", "Hm."]);

    let mut chat = Chat::new(None);
    update(&mut chat, &mut config, select_nyx()).unwrap();
    assert_eq!(contents(chat.tail_turn().unwrap()), ["Hi.\n\n\n\nBye.", "Hm."]);
}

#[test]
fn greetings_seed_only_an_empty_chat_on_a_character_selection() {
    let mut config = config();
    add_nyx(&mut config);

    let mut chat = Chat::new(None);
    let hello = chat::HumanMessage::new(&chat, &config, "Hello.".to_owned());
    chat.register_turn(chat::Turn::new(chat::Message::Human(hello)));
    update(&mut chat, &mut config, select_nyx()).unwrap();
    assert_eq!(chat.item_count(), 1);
    assert_eq!(contents(chat.tail_turn().unwrap()), ["Hello."]);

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
    let first = chat.tail_turn().unwrap().id;
    update(&mut chat, &mut config, select_nyx()).unwrap();
    assert_eq!(chat.item_count(), 1);
    chat.delete_turns(&[first]).unwrap();
    update(&mut chat, &mut config, select_nyx()).unwrap();
    assert_eq!(chat.item_count(), 1);
    let turn = chat.tail_turn().unwrap();
    assert_ne!(turn.id, first);
    assert_eq!(turn.item_count(), 3);
}

fn add_hoot(config: &mut Config) {
    let values = map(json!({"description": "Owl.", "greetings": ["Hoo."]}));
    config.create_item(Kind::Character, None, "Hoot", &values).unwrap();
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
    let first = chat.turns[0].id;
    update(&mut chat, &mut config, select("Hoot")).unwrap();
    assert_eq!(chat.turns.len(), 1);
    let turn = chat.tail_turn().unwrap().clone();
    assert_ne!(turn.id, first);
    assert_eq!(contents(&turn), ["Hoo."]);
    assert_eq!(chat.leaf(), Some(turn.id));
    update(&mut chat, &mut config, select("Hoot")).unwrap();
    assert_eq!(chat.tail_turn().unwrap().id, turn.id);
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
fn a_character_switch_keeps_the_greeting_once_a_turn_follows() {
    let mut config = config();
    add_nyx(&mut config);
    add_hoot(&mut config);
    let mut chat = Chat::new(None);
    update(&mut chat, &mut config, select_nyx()).unwrap();
    let hello = chat::HumanMessage::new(&chat, &config, "Hello.".to_owned());
    chat.register_turn(chat::Turn::new(chat::Message::Human(hello)));
    let before = chat.turns.clone();
    update(&mut chat, &mut config, select("Hoot")).unwrap();
    assert_eq!(chat.turns, before);
    update(&mut chat, &mut config, select("Aria")).unwrap();
    assert_eq!(chat.turns, before);
    assert_eq!(contents(&chat.turns[0])[0], "You made it after all.");
    chat.switch_leaf(Some(before[0].id)).unwrap();
    update(&mut chat, &mut config, select("Hoot")).unwrap();
    assert_eq!(chat.turns[..2], before[..], "a greeting something hangs from stays");
    assert_eq!((chat.item_count(), contents(chat.tail_turn().unwrap())), (1, vec!["Hoo."]));
}

#[test]
fn another_character_replaces_a_greeting_a_delete_left_alone_and_drops_the_link_that_led_to_it() {
    let mut config = config();
    add_hoot(&mut config);
    let mut chat = Chat::new(None);
    let hello = chat::HumanMessage::new(&chat, &config, "Hello.".to_owned());
    chat.register_turn(chat::Turn::new(chat::Message::Human(hello)));
    let hi = chat::HumanMessage::with_participant(chat::Role::Assistant, "Nyx".to_owned(), "Hi.".to_owned());
    chat.register_turn(chat::Turn::new(chat::Message::Human(hi)));
    let before = chat.turns.clone();
    chat.delete_turns(&[before[0].id]).unwrap();
    update(&mut chat, &mut config, select("Hoot")).unwrap();
    assert_eq!(chat.turns[..2], before[..], "the branch the greeting came from stays");
    assert_eq!((chat.turns.len(), contents(chat.tail_turn().unwrap())), (3, vec!["Hoo."]));
}

fn persona(name: &str) -> SettingsPatch {
    settings_patch!(persona: Some(name.to_owned()))
}

#[test]
fn a_persona_switch_reseeds_an_untouched_greeting_keeping_its_swipe_label_and_switch() {
    let mut config = config();
    add_nyx(&mut config);
    add_hoot(&mut config);
    let mut chat = Chat::new(None);
    update(&mut chat, &mut config, select_nyx()).unwrap();
    let first = chat.turns[0].id;
    chat.cycle_turn_left(first).unwrap();
    chat.label_turn(&chat.spot(first).unwrap(), "Gate").unwrap();
    chat.toggle_turn(first).unwrap();
    update(&mut chat, &mut config, persona("Ada")).unwrap();
    let turn = chat.tail_turn().unwrap().clone();
    assert_eq!((chat.turns.len(), chat.leaf()), (1, Some(turn.id)), "the old greeting dropped");
    assert_ne!(turn.id, first);
    assert_eq!(turn.active().unwrap().content(), "Nyx waits for Ada by the gate.");
    assert_eq!((turn.active_message, turn.label.as_deref(), turn.enabled), (Some(2), Some("Gate"), false));

    chat.delete_message(turn.id, turn.alternates[2].id()).unwrap();
    update(&mut chat, &mut config, persona(builtin::DEFAULT_PERSONA)).unwrap();
    let turn = chat.tail_turn().unwrap();
    assert_eq!((turn.item_count(), turn.active().unwrap().content()), (3, "Back again?"), "a deleted swipe untouched");

    config.update_item(Kind::Character, "Nyx", &map(json!({"greetings": ["Hi, {{user}}."]}))).unwrap();
    update(&mut chat, &mut config, persona("Ada")).unwrap();
    let turn = chat.tail_turn().unwrap();
    assert_eq!((contents(turn), turn.active_message), (vec!["Hi, Ada."], Some(0)), "the first past the end");

    let both = SettingsPatch { persona: Some(builtin::DEFAULT_PERSONA.to_owned()), ..select("Hoot") };
    update(&mut chat, &mut config, both).unwrap();
    let turn = chat.tail_turn().unwrap();
    assert_eq!((contents(turn), turn.label.as_deref(), turn.enabled), (vec!["Hoo."], None, true), "the character wins");
}

type Touch = fn(&mut Chat, &mut Config);

#[test]
fn a_persona_switch_keeps_a_greeting_edited_generated_followed_streaming_or_with_nothing_to_seed() {
    let mut base = config();
    add_nyx(&mut base);
    let touches: [(&str, Touch); 5] = [
        ("edited", |chat, config| {
            let (turn, message) = (chat.turns[0].id, chat.turns[0].alternates[1].id());
            chat.edit_message(config, turn, message, "Back.").unwrap();
        }),
        ("generated", |chat, config| {
            let reply = chat::Message::Model(Box::new(chat::ModelMessage::new(chat, config)));
            let turn = chat.turns[0].id;
            chat.append_message(turn, reply).unwrap();
        }),
        ("followed", |chat, config| {
            let hello = chat::HumanMessage::new(chat, config, "Hello.".to_owned());
            chat.register_turn(chat::Turn::new(chat::Message::Human(hello)));
        }),
        ("streaming", |chat, _| chat.streaming = true),
        ("nothing to seed", |_, config| {
            config.update_item(Kind::Character, "Nyx", &map(json!({"greetings": [" "]}))).unwrap();
        }),
    ];
    for (what, touch) in touches {
        let mut config = base.clone();
        let mut chat = Chat::new(None);
        update(&mut chat, &mut config, select_nyx()).unwrap();
        touch(&mut chat, &mut config);
        let before = chat.turns.clone();
        update(&mut chat, &mut config, persona("Ada")).unwrap();
        assert_eq!(chat.turns, before, "{what}");
    }
}

#[test]
fn a_restart_hangs_the_current_greetings_from_the_root_and_keeps_the_tree() {
    let mut config = config();
    add_nyx(&mut config);
    let mut chat = Chat::new(None);
    update(&mut chat, &mut config, select_nyx()).unwrap();
    let hello = chat::HumanMessage::new(&chat, &config, "Hello.".to_owned());
    chat.register_turn(chat::Turn::new(chat::Message::Human(hello)));
    let before = chat.turns.clone();
    config.update_item(Kind::Character, "Nyx", &map(json!({"greetings": ["Welcome back."]}))).unwrap();
    chat.restart(&config).unwrap();
    assert_eq!(chat.turns[..2], before[..], "the old tree kept");
    let turn = chat.tail_turn().unwrap();
    assert_eq!((turn.parent, chat.item_count()), (None, 1), "a new child of the root, the whole path");
    assert_eq!(contents(turn), ["Welcome back."], "the character's greetings as they are now");

    let values = map(json!({"greetings": [{"text": "Gone for good.", "enabled": false}]}));
    config.update_item(Kind::Character, "Nyx", &values).unwrap();
    chat.restart(&config).unwrap();
    assert!(chat.path().is_empty(), "no enabled greetings, an empty path");
    assert_eq!(chat.turns.len(), 3);

    let greeted = chat.turns[2].id;
    chat.switch_leaf(Some(greeted)).unwrap();
    let nyx = config.characters.iter_mut().find(|character| character.name == "Nyx").unwrap();
    nyx.greetings = vec![config::Greeting { text: "Hi.".to_owned(), enabled: true }; chat::SWIPE_LIMIT + 1];
    assert!(matches!(chat.restart(&config), Err(chat::Error::SwipesFull)), "more greetings than a turn holds");
    assert_eq!((chat.leaf(), chat.turns.len()), (Some(greeted), 3), "the refused restart changes nothing");
}

#[test]
fn providers_expose_their_endpoints_protocols_and_connection_fields() {
    let config = Config::default();
    let kobold = config.provider(koboldcpp::KEY);
    let router = config.provider(openrouter::KEY);
    assert_eq!(kobold.protocols(), [Protocol::TextCompletions]);
    assert_eq!(router.protocols(), [Protocol::ChatCompletions]);
    assert_eq!(kobold.protocol(Some(Protocol::ChatCompletions)), Some(Protocol::TextCompletions));
    assert_eq!(kobold.protocol(None), Some(Protocol::TextCompletions));
    assert_eq!(router.protocol(Some(Protocol::ChatCompletions)), Some(Protocol::ChatCompletions));
    assert_eq!(kobold.endpoint(EndpointIntent::TokenCount).unwrap().path, "api/extra/tokencount");
    assert_eq!(kobold.endpoint(EndpointIntent::MaxContext).unwrap().path, "api/extra/true_max_context_length");
    assert!(kobold.endpoint(EndpointIntent::ModelList).is_none());
    assert_eq!(kobold.connection_fields(), ["address", "port"]);
    assert_eq!(
        router.connection_fields(),
        ["model", "model_providers", "model_quantizations", "allow_fallback_providers"]
    );
}

#[test]
fn sampler_keys_are_the_protocols_schema_fields_in_order() {
    let config = Config::default();
    assert_eq!(
        config.sampler_keys(Protocol::ChatCompletions),
        [
            "max_tokens",
            "seed",
            "min_p",
            "temperature",
            "top_a",
            "top_k",
            "top_p",
            "frequency_penalty",
            "presence_penalty",
            "repetition_penalty",
            "reasoning_effort",
            "verbosity",
            "logit_bias",
            "stop"
        ]
    );
    let text = config.sampler_keys(Protocol::TextCompletions);
    assert_eq!(text.len(), 40);
    assert_eq!(
        text,
        [
            "max_tokens",
            "seed",
            "temperature",
            "min_p",
            "top_p",
            "top_k",
            "top_a",
            "typical_p",
            "tfs",
            "top_n_sigma",
            "xtc_threshold",
            "xtc_probability",
            "dry_multiplier",
            "dry_base",
            "dry_allowed_length",
            "dry_penalty_last_n",
            "dry_sequence_breakers",
            "banned_tokens",
            "logit_bias",
            "stop",
            "mirostat_mode",
            "mirostat_tau",
            "mirostat_eta",
            "repetition_penalty",
            "repetition_penalty_range",
            "repetition_penalty_slope",
            "presence_penalty",
            "smoothing_factor",
            "smoothing_curve",
            "adaptive_target",
            "adaptive_decay",
            "dynamic_temperature_range",
            "dynamic_temperature_exponent",
            "ban_eos_token",
            "ignore_eos_token",
            "grammar_string",
            "grammar_retain_state",
            "sampler_order",
            "render_special",
            "trim_stop"
        ]
    );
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
        ("logit_bias", Value::Null, false),
        ("logit_bias", json!([]), true),
        ("seed", json!(-1), false),
        ("seed", json!(0), true),
        ("temperature", json!(0), true),
    ];
    for (key, value, active) in cases {
        assert_eq!(sampler_active(key, &value), active, "{key} {value}");
    }
}

#[test]
fn the_patch_replaces_the_global_banned_tokens() {
    let mut config = config();
    let mut chat = Chat::new(None);
    update(&mut chat, &mut config, settings_patch!(global_banned_tokens: Some(vec!["ban".to_owned()]))).unwrap();
    assert_eq!(config.sampler_globals.banned_tokens, ["ban"]);
}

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
    assert_eq!(url(&chat, EndpointIntent::Abort).as_deref(), Some("http://10.0.0.2/api/extra/abort"));
    chat.state.connection.preset = name("Router");
    chat.state.connection.overrides = map(json!({"address": "elsewhere", "port": 99}));
    assert_eq!(
        url(&chat, EndpointIntent::ChatCompletions).as_deref(),
        Some("https://openrouter.ai/api/v1/chat/completions")
    );
    chat.state.connection.preset = None;
    chat.state.connection.overrides.clear();
    assert!(matches!(chat.endpoint_url(&config, EndpointIntent::ChatCompletions), Err(chat::Error::NoProvider)));
}

#[test]
fn the_endpoint_label_names_the_host_and_port_the_chat_s_protocol_reaches() {
    let mut config = config();
    let mut chat = local_chat(&mut config);
    assert_eq!(runtime::endpoint_label(&chat, &config).as_deref(), Some("127.0.0.1:5002"));
    chat.state.connection.overrides = map(json!({"address": ""}));
    assert_eq!(runtime::endpoint_label(&chat, &config), None, "no usable URL");
    chat.state.connection.preset = name("Router");
    assert_eq!(runtime::endpoint_label(&chat, &config).as_deref(), Some("openrouter.ai:443"));
    chat.state.connection.preset = None;
    chat.state.connection.overrides.clear();
    assert_eq!(runtime::endpoint_label(&chat, &config), None, "no provider");
}

#[test]
fn loading_derives_the_protocol_and_drops_a_provider_naming_none() {
    let mut value = config_value();
    value["connection_presets"][0]["protocol"] = json!("chat_completions");
    let config = Config::from_value(&value).unwrap();

    let store = Store::new(scratch::dir("derive").join("chat.db"));
    let mut chat = Chat::new(None);
    chat.state.connection.preset = name("Local");
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    Chat::from_bundle(chat.to_bundle()).save(&store).unwrap();
    let mut loaded = Chat::load(&store, &config).unwrap();
    let expected = map(json!({"protocol": "text_completions"}));
    assert_eq!(loaded.state.connection.overrides, expected);
    loaded.save(&store).unwrap();
    let state = store.open().unwrap().state;
    assert_eq!(state.connection.overrides, expected);

    let store = Store::new(scratch::dir("bogus").join("chat.db"));
    chat.state.connection.overrides = map(json!({"provider": "nobody", "port": 7000}));
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    Chat::from_bundle(chat.to_bundle()).save(&store).unwrap();
    let loaded = Chat::load(&store, &config).unwrap();
    assert_eq!(loaded.state.connection.preset, None);
    assert!(loaded.state.connection.overrides.is_empty());
}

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
        ["<|im_end|>", "<|im_start|>user", "<|im_start|>assistant", "<|im_start|>system", "\nUser:"]
    );

    let context = &mut config.context_templates[0];
    context.names_as_stop_strings = false;
    context.separators_as_stop_strings = true;
    context.chat_start = "---".to_owned();
    context.example_separator = "***".to_owned();
    let instruct = config.instruct_templates.iter_mut().find(|template| template.name == "ChatML").unwrap();
    instruct.sequences_as_stop_strings = false;
    instruct.stop_sequence = Some(StopSequence::List(vec!["A".to_owned(), "B".to_owned(), "A".to_owned()]));
    assert_eq!(chat.text_completions_stop_sequences(&config).unwrap(), ["A", "B", "\n---", "\n***"]);
    config.instruct_templates.iter_mut().find(|template| template.name == "ChatML").unwrap().stop_sequence = None;
    config.context_templates[0].separators_as_stop_strings = false;
    assert!(chat.text_completions_stop_sequences(&config).unwrap().is_empty());
}

#[test]
fn config_items_are_created_renamed_updated_and_deleted_by_name() {
    let mut config = config();
    let kind = Kind::TextCompletions;
    let name = config.create_item(kind, None, " Fresh ", &map(json!({"top_k": 5}))).unwrap();
    assert_eq!(name, "Fresh");
    let names: Vec<&str> = config.sampler_presets.text_completions.iter().map(|preset| preset.name.as_str()).collect();
    assert_eq!(names, ["Fresh", "Loose", "Precise"]);
    let fresh = &config.sampler_presets.text_completions[0];
    assert_eq!(fresh.samplers.top_k, 5);
    assert_eq!(fresh.samplers.temperature, 1.0);

    let copy = config.create_item(kind, Some("Precise"), "Copy", &Map::new()).unwrap();
    let copied = config.current_fields(kind, Some(&copy)).unwrap();
    assert_eq!(copied["temperature"], json!(0.5));

    assert_eq!(config.rename_item(kind, "Fresh", "Zed").unwrap(), "Zed");
    assert_eq!(config.sampler_presets.text_completions.last().unwrap().name, "Zed");
    assert_eq!(config.rename_item(kind, "Zed", "Zed ").unwrap(), "Zed");
    config.update_item(kind, "Zed", &map(json!({"top_p": 0.25}))).unwrap();
    assert_eq!(config.current_fields(kind, Some("Zed")).unwrap()["top_p"], json!(0.25));
    config.delete_item(kind, "Zed").unwrap();
    assert!(!config.item_exists(kind, "Zed"));
}

#[test]
fn config_item_changes_validate_names_values_and_defaults() {
    let mut config = config();
    let values = Map::new();
    assert!(matches!(config.create_item(Kind::Persona, None, "  ", &values), Err(config::Error::NameRequired)));
    assert!(matches!(config.create_item(Kind::Persona, None, "Ada", &values), Err(config::Error::NameTaken { .. })));
    assert!(matches!(config.rename_item(Kind::Persona, "Ada", "User"), Err(config::Error::NameTaken { .. })));
    assert!(matches!(config.rename_item(Kind::Persona, "Nobody", "X"), Err(config::Error::UnknownItem { .. })));
    assert!(matches!(
        config.update_item(Kind::Persona, "Ada", &map(json!({"name": "X"}))),
        Err(config::Error::NotOverridable { .. })
    ));
    let error = config.update_item(Kind::Persona, "Ada", &map(json!({"nope": 1}))).unwrap_err();
    assert_eq!(error.path(), Some("config.personas[0].nope"));
    let error = config.create_item(Kind::Connection, None, "Bare", &values).unwrap_err();
    assert_eq!(error.path(), Some("config.connection_presets[2].provider"));
    assert!(matches!(
        config.delete_item(Kind::Persona, builtin::DEFAULT_PERSONA),
        Err(config::Error::DeleteDefault { kind: Kind::Persona })
    ));
    assert!(matches!(config.delete_item(Kind::Connection, "Nobody"), Err(config::Error::UnknownItem { .. })));
    assert_eq!(config, self::config());
}

fn saved_config(paths: &Paths) -> Config {
    Config::load(&paths.config_file).unwrap()
}

fn file_state(runtime: &Runtime, id: &str) -> chat::State {
    Store::new(scratch::listed(runtime, id).unwrap().path).open().unwrap().state
}

fn saved_state(runtime: &Runtime, id: &str) -> chat::State {
    assert_eq!(runtime.flush(), Vec::<String>::new());
    file_state(runtime, id)
}

fn chat_error(error: runtime::Error) -> chat::Error {
    match error {
        runtime::Error::Chat(error) => error,
        other => panic!("not a chat error: {other:?}"),
    }
}

fn write(runtime: &Runtime, chat: &str, via: &str, (kind, item): (Kind, &str), key: &str, value: &Value) -> String {
    let values = Map::from_iter([(key.to_owned(), value.clone())]);
    let patch = match kind {
        Kind::Connection => settings_patch!(connection_overrides: values.clone()),
        _ => settings_patch!(sampler_overrides: values.clone()),
    };
    let result = match via {
        "chat" => runtime.update_chat_settings(chat, &patch).map(drop),
        "defaults" => runtime.update_defaults(&patch),
        _ => runtime.save_library_object(kind, Some(item), item, &values).map(drop),
    };
    result.err().map(|error| error.to_string()).unwrap_or_default()
}

fn cases(label: &str, min: Option<Number>, max: Option<Number>, options: &[LabeledOption]) -> Vec<(Value, String)> {
    let refusal = match (min, max) {
        (Some(min), Some(max)) => format!("{label} must be between {min} and {max}."),
        (Some(min), None) => format!("{label} must be {min} or higher."),
        (None, Some(max)) => format!("{label} must be {max} or lower."),
        (None, None) => String::new(),
    };
    let step = |bound: Number, by: i64| match bound {
        Number::Integer(bound) => [json!(bound + by), json!(bound)],
        Number::Real(bound) => [json!(bound + by as f64 / 100.0), json!(bound)],
    };
    let bounds = [min.map(|min| step(min, -1)), max.map(|max| step(max, 1))].into_iter().flatten();
    let options: Vec<&str> = options.iter().map(|option| option.value.as_str()).collect();
    let one_of = format!("{label} must be one of: {}.", options.join(", "));
    let options = (options.first().into_iter())
        .flat_map(|first| [json!("not-an-option"), json!(5)].map(|outside| ([outside, json!(first)], one_of.clone())));
    (bounds.map(|values| (values, refusal.clone())).chain(options))
        .flat_map(|([outside, bound], refusal)| [(outside, refusal), (bound, String::new())])
        .collect()
}

#[test]
fn every_refusal_uses_its_field_label_through_every_path() {
    let (_paths, runtime) = seeded("refusal-wording", &config_value());
    let item = |kind, name| runtime.library_item(kind, Some(name), None, None).unwrap();
    let mut checked = 0;
    for (preset, samplers, presets) in
        [("Local", Kind::TextCompletions, "Precise"), ("Router", Kind::ChatCompletions, "Creative")]
    {
        let chat = runtime.create_chat(None);
        let select = settings_patch!(connection_preset: Some(name(preset)));
        runtime.update_chat_settings(&chat, &select).unwrap();
        runtime.update_defaults(&select).unwrap();
        let (LibraryItem::Connection(connection), LibraryItem::Samplers(sampler)) =
            (item(Kind::Connection, preset), item(samplers, presets))
        else {
            panic!("a connection and a sampler preset")
        };
        let connection = (connection.fields.connection_fields.iter())
            .map(|field| ((Kind::Connection, preset), field.key, cases(&field.label, field.min, field.max, &[])));
        let samplers = (sampler.fields.sampler_fields.iter())
            .map(|field| ((samplers, presets), field.key, cases(&field.label, field.min, field.max, &field.options)));
        for (item, key, cases) in connection.chain(samplers) {
            for via in ["chat", "defaults", "library"] {
                for (value, refusal) in &cases {
                    assert_eq!(&write(&runtime, &chat, via, item, key, value), refusal, "{key} = {value} via {via}");
                    checked += 1;
                }
            }
        }
    }
    let chat = runtime.create_chat(None);
    runtime.update_chat_settings(&chat, &settings_patch!(connection_preset: Some(name("Local")))).unwrap();
    for (key, value, refusal) in [
        ("temperature", json!("hot"), "Temperature must be a number."),
        ("temperature", json!(null), "Temperature is required."),
        ("max_tokens", json!(2.5), "Max length must be an integer."),
        ("ban_eos_token", json!("yes"), "Ban EOS token must be true or false."),
        ("stop", json!("END"), "Invalid value for Stop."),
        ("top_k", json!(-1), ""),
        ("dry_penalty_last_n", json!(-1), ""),
        ("adaptive_target", json!(-1.0), ""),
        ("dynamic_temperature_exponent", json!(0), ""),
        ("dynamic_temperature_range", json!(-1), "Dynamic temperature range must be 0.0 or higher."),
        ("logit_bias", json!([]), "Invalid value for Logit bias."),
        ("logit_bias", json!({"1": 5}), ""),
        ("logit_bias", json!(null), ""),
        ("temperature", json!(5), ""),
        (
            "trim_stop",
            json!("x"),
            "invalid value for config field at state.samplers.text_completions.overrides.trim_stop",
        ),
    ] {
        assert_eq!(write(&runtime, &chat, "chat", (Kind::TextCompletions, ""), key, &value), refusal, "{key}");
    }
    for (key, refusal) in [
        ("provider", "Invalid value for Provider."),
        ("protocol", "Protocol must be one of: chat_completions, text_completions."),
    ] {
        for via in ["chat", "defaults", "library"] {
            let written = write(&runtime, &chat, via, (Kind::Connection, "Local"), key, &json!("nope"));
            assert_eq!(written, refusal, "{key} via {via}");
            checked += 1;
        }
    }
    let compatible = map(json!({"provider": openai_compatible::KEY, "protocol": "chat_completions"}));
    runtime.save_library_object(Kind::Connection, None, "Compatible", &compatible).unwrap();
    let select = settings_patch!(connection_preset: Some(name("Compatible")));
    runtime.update_chat_settings(&chat, &select).unwrap();
    runtime.update_defaults(&select).unwrap();
    let object = "Extra request fields must be a JSON object.";
    for (key, value, refusal) in [
        ("base_url", json!("localhost:1234/v1"), "Not a valid URL."),
        ("base_url", json!("ftp://example.com/v1"), "Not a valid URL."),
        ("base_url", json!(" https://api.example.com/v1 "), ""),
        ("extra_request_fields", json!([1]), object),
        ("extra_request_fields", json!("{}"), object),
        ("extra_request_fields", json!({"thinking": false}), ""),
    ] {
        for via in ["chat", "defaults", "library"] {
            let written = write(&runtime, &chat, via, (Kind::Connection, "Compatible"), key, &value);
            assert_eq!(written, refusal, "{key} = {value} via {via}");
            checked += 1;
        }
    }
    for kind in [Kind::ContextTemplate, Kind::InstructTemplate] {
        let name = kind.default_name().unwrap();
        let LibraryItem::Fields(fields) = item(kind, name) else { panic!("a library item") };
        for field in &fields.fields {
            for (value, refusal) in cases(&field.label, None, None, &field.options) {
                assert_eq!(write(&runtime, "", "library", (kind, name), field.key, &value), refusal, "{}", field.key);
                checked += 1;
            }
        }
    }
    for field in runtime.chat_settings(&chat).unwrap().lore_fields {
        let mut cases = cases(&field.label, field.min, field.max, &field.options);
        if field.control == Control::Boolean {
            cases.push((json!("yes"), format!("{} must be true or false.", field.label)));
        }
        for via in ["chat", "defaults"] {
            for (value, refusal) in &cases {
                let patch = settings_patch!(lore_settings: Map::from_iter([(field.key.to_owned(), value.clone())]));
                let result = match via {
                    "chat" => runtime.update_chat_settings(&chat, &patch).map(drop),
                    _ => runtime.update_defaults(&patch),
                };
                let error = result.err().map(|error| error.to_string()).unwrap_or_default();
                assert_eq!(&error, refusal, "{} = {value} via {via}", field.key);
                checked += 1;
            }
        }
    }
    for field in appearance_fields() {
        let mut cases = cases(&field.label, None, None, &field.options);
        if field.options.is_empty() {
            cases.push((json!("yes"), format!("{} must be true or false.", field.label)));
        }
        for (value, refusal) in cases {
            let result = runtime.update_ui(&Map::from_iter([(field.key.to_owned(), value.clone())]));
            let error = result.err();
            assert_eq!(error.as_ref().map(ToString::to_string).unwrap_or_default(), refusal, "{} = {value}", field.key);
            assert!(error.is_none_or(|error| error.is_refusal()), "{} = {value} is a refusal", field.key);
            checked += 1;
        }
    }
    assert!(checked > 250, "every bounded field of every kind is written: {checked}");
}

#[test]
fn a_settings_patch_saves_the_chat_and_config_it_changed() {
    let (paths, runtime) = seeded("patch", &config_value());
    let id = runtime.create_chat(None);
    let patch = settings_patch!(
        global_banned_tokens: Some(vec!["ban".to_owned()]),
        persona: Some("Ada".to_owned()),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    assert_eq!(saved_config(&paths).sampler_globals.banned_tokens, ["ban"]);
    assert_eq!(runtime.config(), saved_config(&paths));
    assert_eq!(saved_state(&runtime, &id).participants.persona.preset, "Ada");
    assert_eq!(scratch::listed(&runtime, &id).unwrap().meta.persona, "Ada");
}

#[test]
fn a_chats_participants_are_its_settings_persona_and_character() {
    let (_paths, runtime) = seeded("participants", &config_value());
    let id = runtime.create_chat(None);
    runtime.update_chat_settings(&id, &settings_patch!(persona: Some("Ada".to_owned()))).unwrap();
    let settings = runtime.chat_settings(&id).unwrap();
    assert_eq!(runtime.participants(&id).unwrap(), format!("{} / {}", settings.persona, settings.character));
}

#[test]
fn a_failing_settings_patch_changes_nothing() {
    let (paths, runtime) = seeded("patch-fails", &config_value());
    let id = runtime.create_chat(None);
    let before = live_chat(&runtime, &id);
    let patch = settings_patch!(
        global_banned_tokens: Some(vec!["ban".to_owned()]),
        persona: Some("Ada".to_owned()),
        character: Some("Nobody".to_owned()),
    );
    assert!(runtime.update_chat_settings(&id, &patch).is_err());
    assert_eq!(live_chat(&runtime, &id), before);
    assert_eq!(runtime.config(), config());
    assert_eq!(saved_config(&paths), config());
    assert_eq!(runtime.flush(), Vec::<String>::new());
    assert!(scratch::listed(&runtime, &id).is_none());
}

#[test]
fn a_character_selection_saves_its_greetings_to_the_transcript() {
    let (_, runtime) = seeded("greetings", &config_value());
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
    assert_eq!(runtime.flush(), Vec::<String>::new());
    let bundle = Store::new(scratch::listed(&runtime, &id).unwrap().path).open().unwrap();
    assert_eq!(bundle.turns.len(), 1, "the greetings' turn");
    assert_eq!(bundle.turns, *live_chat(&runtime, &id).turns);
    assert_eq!(contents(&bundle.turns[0]), ["Hi, User.", "Back?"]);
    assert_eq!(bundle.meta.characters, ["Nyx"]);
    assert!(bundle.meta.personas.is_empty());
}

#[test]
fn saving_a_preset_writes_the_overrides_into_it() {
    let (paths, runtime) = seeded("save-preset", &config_value());
    let id = runtime.create_chat(None);
    let patch = settings_patch!(
        system_prompt_preset: Some(name("Neutral")),
        system_prompt: Some(name("Be terse.")),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    runtime.save_preset(&id, Kind::SystemPrompt).unwrap();
    let saved = saved_config(&paths);
    let neutral = saved.system_prompts.iter().find(|prompt| prompt.name == "Neutral").unwrap();
    assert_eq!(neutral.content, "Be terse.");
    assert_eq!(runtime.config(), saved);
    assert!(live_chat(&runtime, &id).state.prompt.system_prompt.overrides.is_empty());
    assert!(saved_state(&runtime, &id).prompt.system_prompt.overrides.is_empty());

    let error = runtime.save_preset(&id, Kind::Connection).unwrap_err();
    assert!(matches!(chat_error(error), chat::Error::NoProvider));
    let patch = settings_patch!(connection_preset: Some(name("Local")));
    runtime.update_chat_settings(&id, &patch).unwrap();
    let error = runtime.save_preset(&id, Kind::TextCompletions).unwrap_err();
    assert!(matches!(chat_error(error), chat::Error::NoSelection { kind: Kind::TextCompletions }));
    let error = runtime.save_preset(&id, Kind::ContextTemplate).unwrap_err();
    assert!(matches!(chat_error(error), chat::Error::NoOverrides { kind: Kind::ContextTemplate }));
}

#[test]
fn saving_a_preset_as_a_new_item_selects_it() {
    let (paths, runtime) = seeded("save-as", &config_value());
    let id = runtime.create_chat(None);
    let patch = settings_patch!(
        connection_provider: Some(Some(koboldcpp::KEY)),
        connection_overrides: map(json!({"port": 6000})),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    let name = runtime.save_preset_as(&id, Kind::Connection, "  Mine  ").unwrap();
    assert_eq!(name, "Mine");
    let saved = saved_config(&paths);
    let mine = saved.connection_presets.iter().find(|preset| preset.name == "Mine").unwrap();
    assert_eq!(mine.provider, koboldcpp::KEY);
    assert_eq!(mine.protocol, Protocol::TextCompletions);
    assert_eq!(mine.port, Some(6000));
    let chat = live_chat(&runtime, &id);
    assert_eq!(chat.state.connection.preset, self::name("Mine"));
    assert!(chat.state.connection.overrides.is_empty());

    for (name, expected) in [("Local", "Name already exists."), (" ", "Name is required.")] {
        let error = runtime.save_preset_as(&id, Kind::Connection, name).unwrap_err();
        assert_eq!(error.to_string(), expected);
    }
}

#[test]
fn a_temporary_chat_changes_settings_and_follows_presets_without_saving() {
    let (paths, runtime) = seeded("temporary", &config_value());
    let id = runtime.create_temporary_chat(None);
    let patch = settings_patch!(
        global_banned_tokens: Some(vec!["ban".to_owned()]),
        persona: Some("Ada".to_owned()),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    assert_eq!(saved_config(&paths).sampler_globals.banned_tokens, ["ban"]);
    assert_eq!(live_chat(&runtime, &id).state.participants.persona.preset, "Ada");
    runtime.rename_preset(Kind::Persona, "Ada", "Augusta").unwrap();
    assert_eq!(live_chat(&runtime, &id).state.participants.persona.preset, "Augusta");
    runtime.delete_preset(Kind::Persona, "Augusta").unwrap();
    assert_eq!(live_chat(&runtime, &id).state.participants.persona.preset, builtin::DEFAULT_PERSONA);
    assert_eq!(runtime.flush(), Vec::<String>::new());
    assert!(scratch::listed(&runtime, &id).is_none());
}

#[test]
fn library_objects_are_created_or_renamed_and_updated() {
    let (paths, runtime) = seeded("library", &config_value());
    let name = runtime
        .save_library_object(Kind::Character, None, "Nyx", &map(json!({"description": "Cat.", "scenario": "Roof."})))
        .unwrap();
    assert_eq!(name, "Nyx");
    let name = runtime
        .save_library_object(Kind::Character, Some("Nyx"), "Nyx 2", &map(json!({"personality": "Sly."})))
        .unwrap();
    assert_eq!(name, "Nyx 2");
    let saved = saved_config(&paths);
    let nyx = saved.characters.iter().find(|character| character.name == "Nyx 2").unwrap();
    assert_eq!((nyx.description.as_str(), nyx.scenario.as_str(), nyx.personality.as_str()), ("Cat.", "Roof.", "Sly."));

    runtime
        .save_library_object(
            Kind::ContextTemplate,
            Some("Story"),
            "Story",
            &map(json!({"rows": [{"section": "persona"}]})),
        )
        .unwrap();
    let story = saved_config(&paths).context_templates.into_iter().find(|template| template.name == "Story").unwrap();
    assert_eq!(story.rows, [ContextRow { section: ContextSection::Persona, prefix: String::new(), enabled: true }]);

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
    let routing = saved_config(&paths).connection_presets.into_iter().find(|preset| preset.name == "Routing").unwrap();
    assert_eq!(routing.model_providers, ["chutes"]);
    assert!(!routing.allow_fallback_providers);

    let before = saved_config(&paths);
    let error = runtime.save_library_object(Kind::Character, None, "Bad", &map(json!({"nope": 1}))).unwrap_err();
    assert!(matches!(error, runtime::Error::Config(config::Error::UnknownKey { .. })));
    assert_eq!(saved_config(&paths), before);
    assert_eq!(runtime.config(), before);
}

#[test]
fn a_built_in_item_can_be_edited_but_not_renamed() {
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
        assert_eq!(config.rename_item(kind, name, &format!(" {name} ")).unwrap(), name);
    }
    assert_eq!(config, before);
    config.update_item(Kind::Persona, "User", &map(json!({"description": "Me."}))).unwrap();
    assert_eq!(config.current_fields(Kind::Persona, Some("User")).unwrap()["description"], json!("Me."));
    config.create_item(Kind::Persona, Some("User"), "Copy", &Map::new()).unwrap();
    assert!(config.item_exists(Kind::Persona, "Copy"));
}

#[test]
fn every_new_chat_starts_with_the_default_settings() {
    let (_, runtime) = seeded("defaults-new", &config_value());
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
    let chat = live_chat(&runtime, &id);
    assert_eq!(chat.state, defaults);
    assert!(chat.turns.is_empty());
    let temporary = runtime.create_temporary_chat(None);
    assert_eq!(live_chat(&runtime, &temporary).state, defaults);
    assert_eq!(live_chat(&runtime, &before).state, Chat::new(None).state);
    runtime.close_chat(&id).unwrap();
    assert_eq!(saved_state(&runtime, &id), defaults);
}

#[test]
fn every_new_chat_opens_with_the_default_character_s_greeting() {
    let (_, runtime) = seeded("defaults-greeting", &config_value());
    runtime
        .save_library_object(
            Kind::Character,
            None,
            "Nyx",
            &map(json!({"description": "Cat.", "greetings": ["Hi, {{user}}.", "Back?"]})),
        )
        .unwrap();
    let patch = SettingsPatch { persona: Some("Ada".to_owned()), ..select_nyx() };
    runtime.update_defaults(&patch).unwrap();
    let id = runtime.create_chat(None);
    let temporary = runtime.create_temporary_chat(None);
    for id in [&id, &temporary] {
        let chat = live_chat(&runtime, id);
        assert_eq!(chat.turns.len(), 1);
        let turn = &chat.turns[0];
        assert_eq!(contents(turn), ["Hi, Ada.", "Back?"]);
        assert_eq!(turn.active_message, Some(0));
        assert_eq!(chat.leaf(), Some(turn.id));
        let chat::Message::Human(message) = &turn.alternates[0] else {
            panic!("a greeting is a human message");
        };
        assert_eq!(message.role, chat::Role::Assistant);
        assert_eq!(&*message.participant, "Nyx");
    }
    let change = runtime.update_chat_settings(&id, &select("Aria")).unwrap();
    assert!(change.removed.is_some());
    assert_eq!(change.seeded, None);
    assert!(live_chat(&runtime, &id).turns.is_empty());
    assert!(saved_state(&runtime, &id).leaf.is_none());
}

#[test]
fn a_changed_default_reaches_no_existing_chat() {
    let (_, runtime) = seeded("defaults-existing", &config_value());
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
    assert_eq!(live_chat(&runtime, &open_id).state, fresh);
    assert_eq!(live_chat(&runtime, &temporary).state, fresh);
    assert_eq!(saved_state(&runtime, &closed_id), fresh);
    assert_eq!(runtime.open_chat(&closed_id).unwrap().state, fresh);
    assert_eq!(runtime.config().defaults.participants.persona.preset, "Ada");
}

#[test]
fn a_patch_on_the_defaults_is_saved_and_kept() {
    let (paths, runtime) = seeded("defaults-patch", &config_value());
    let patch = settings_patch!(
        global_banned_tokens: Some(vec!["ban".to_owned()]),
        connection_provider: Some(Some(openrouter::KEY)),
        connection_overrides: map(json!({"model": "m/two"})),
        sampler_overrides: map(json!({"temperature": 0.25})),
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
    assert_eq!(defaults.prompt.system_prompt.overrides, map(json!({"content": "Be terse."})));
    assert_eq!(defaults.participants.character.preset, "Aria");
    assert_eq!(defaults.participants.character.overrides, map(json!({"scenario": "Tea."})));
    assert_eq!(defaults.leaf, None);
}

#[test]
fn a_patch_on_the_defaults_that_fails_keeps_nothing() {
    let (paths, runtime) = seeded("defaults-patch-fails", &config_value());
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
fn a_preset_saved_from_the_defaults_takes_their_overrides() {
    let (paths, runtime) = seeded("defaults-save-preset", &config_value());
    let patch = settings_patch!(
        system_prompt_preset: Some(name("Neutral")),
        system_prompt: Some(name("Be terse.")),
    );
    runtime.update_defaults(&patch).unwrap();
    runtime.save_default_preset(Kind::SystemPrompt).unwrap();
    let saved = saved_config(&paths);
    assert_eq!(runtime.config(), saved);
    let neutral = (saved.system_prompts.iter()).find(|prompt| prompt.name == "Neutral").unwrap();
    assert_eq!(neutral.content, "Be terse.");
    assert!(saved.defaults.prompt.system_prompt.overrides.is_empty());

    let patch = settings_patch!(
        connection_preset: Some(name("Local")),
        sampler_overrides: map(json!({"temperature": 0.3})),
    );
    runtime.update_defaults(&patch).unwrap();
    let saved_as = runtime.save_default_preset_as(Kind::TextCompletions, " Cold ").unwrap();
    assert_eq!(saved_as, "Cold");
    let saved = saved_config(&paths);
    assert_eq!(runtime.config(), saved);
    let cold = (saved.sampler_presets.text_completions.iter()).find(|preset| preset.name == "Cold").unwrap();
    assert_eq!(cold.samplers.temperature, 0.3);
    let samplers = &saved.defaults.samplers.text_completions;
    assert_eq!(samplers.preset.as_deref(), Some("Cold"));
    assert!(samplers.overrides.is_empty());

    let template = |config: &config::Config, name: &str| {
        let found = (config.context_templates.iter()).find(|template| template.name == name).cloned();
        found.map(|template| config::ContextTemplate { name: String::new(), ..template })
    };
    let selected = saved.defaults.prompt.context_template.preset.clone().unwrap();
    let saved_as = runtime.save_default_preset_as(Kind::ContextTemplate, "Copy").unwrap();
    assert_eq!(saved_as, "Copy");
    let saved = saved_config(&paths);
    assert_eq!(runtime.config(), saved);
    assert_eq!(template(&saved, "Copy"), template(&saved, &selected), "a template is copied as it is");
    assert_eq!(saved.defaults.prompt.context_template.preset.as_deref(), Some("Copy"));
}

#[test]
fn a_new_chat_shows_the_default_settings_view() {
    let (_paths, runtime) = seeded("defaults-view", &config_value());
    let id = runtime.create_chat(None);
    assert_eq!(runtime.default_settings().unwrap(), runtime.chat_settings(&id).unwrap());
    let patch = settings_patch!(
        connection_preset: Some(name("Local")),
        sampler_preset: Some(name("Precise")),
        sampler_overrides: map(json!({"top_k": 10})),
        persona: Some("Ada".to_owned()),
        lore_books: Some(vec!["World".to_owned()]),
        lore_settings: map(json!({"lore_scan_depth": 6})),
    );
    runtime.update_defaults(&patch).unwrap();
    let view = runtime.default_settings().unwrap();
    assert_ne!(view, runtime.chat_settings(&id).unwrap());
    assert_eq!(view.lore_books.value, json!(["World"]), "a new chat copies the defaults' books");
    let depth = view.lore_fields.iter().find(|field| field.key == "lore_scan_depth").unwrap();
    assert_eq!(depth.value.display, "6", "and their lore settings");
    assert_eq!(view.connection_preset.as_deref(), Some("Local"));
    assert_eq!(view.connection_protocol, Some(Protocol::TextCompletions));
    assert_eq!(view.sampler_preset.as_deref(), Some("Precise"));
    assert_eq!(view.persona, "Ada");
    assert!(!view.samplers.sampler_fields.is_empty());
    let id = runtime.create_chat(None);
    assert_eq!(view, runtime.chat_settings(&id).unwrap());
}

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
        },
        "lore": {"books": ["World", "Kingdoms"]}
    });
    let (paths, runtime) = seeded(test, &value);
    let closed = runtime.create_chat(None);
    runtime.rename_chat(&closed, "Closed").unwrap();
    runtime.close_chat(&closed).unwrap();
    let saved = runtime.create_chat(None);
    runtime.rename_chat(&saved, "Saved").unwrap();
    let unsaved = runtime.create_chat(None);
    let temporary = runtime.create_temporary_chat(None);
    assert_eq!(runtime.flush(), Vec::<String>::new());
    Sites { paths, runtime, temporary, saved, unsaved, closed }
}

impl Sites {
    fn states(&self) -> Vec<(&'static str, chat::State)> {
        let (paths, runtime) = (&self.paths, &self.runtime);
        runtime.flush();
        vec![
            ("defaults", runtime.config().defaults),
            ("saved defaults", saved_config(paths).defaults),
            ("temporary chat", live_chat(runtime, &self.temporary).state),
            ("open saved chat", live_chat(runtime, &self.saved).state),
            ("saved chat's file", file_state(runtime, &self.saved)),
            ("open unsaved chat", live_chat(runtime, &self.unsaved).state),
            ("closed chat's file", file_state(runtime, &self.closed)),
        ]
    }

    fn assert_every_site(&self, kind: Kind, expected: &chat::State) {
        for (site, state) in self.states() {
            assert_eq!(&state, expected, "{kind:?} at the {site}");
        }
        assert!(scratch::listed(&self.runtime, &self.unsaved).is_none(), "{kind:?} saved the unsaved chat");
        let participants = &expected.participants;
        for id in [&self.saved, &self.closed] {
            let listed = scratch::listed(&self.runtime, id).unwrap();
            for meta in [Store::new(&listed.path).open().unwrap().meta, listed.meta] {
                let summary = (meta.persona, meta.character);
                assert_eq!(summary, (participants.persona.preset.clone(), participants.character.preset.clone()));
            }
        }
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
        Kind::LoreBook | Kind::RegexScript => {}
    }
}

fn clear_overrides(state: &mut chat::State, kind: Kind) {
    match kind {
        Kind::Connection => state.connection.overrides.clear(),
        Kind::ChatCompletions => state.samplers.chat_completions.overrides.clear(),
        Kind::TextCompletions => state.samplers.text_completions.overrides.clear(),
        Kind::SystemPrompt => state.prompt.system_prompt.overrides.clear(),
        Kind::ContextTemplate | Kind::InstructTemplate | Kind::LoreBook | Kind::RegexScript => {}
        Kind::Persona => state.participants.persona.overrides.clear(),
        Kind::Character => state.participants.character.overrides.clear(),
    }
}

fn inputs(sites: &Sites) -> Inputs {
    let config = sites.runtime.config();
    Inputs::freeze(&live_chat(&sites.runtime, &sites.saved), &config).unwrap()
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
        let saved = runtime.rename_preset(kind, name, &format!(" {name} 2 ")).unwrap();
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
        let lazy = Store::new(scratch::listed(runtime, &sites.closed).unwrap().path).open().unwrap();
        let mut expected = runtime.config().defaults;
        runtime.delete_preset(kind, name).unwrap();
        for config in [runtime.config(), saved_config(&sites.paths)] {
            assert!(!config.item_exists(kind, name), "{kind:?}");
        }
        reselect(&mut expected, kind, kind.default_name());
        if kind != Kind::Connection {
            clear_overrides(&mut expected, kind);
        }
        let loaded = Store::new(sites.paths.chats_dir.with_file_name("lazy.db"));
        Chat::from_bundle(lazy).save(&loaded).unwrap();
        let normalized = Chat::load(&loaded, &runtime.config()).unwrap().state;
        assert_eq!(normalized, expected, "{kind:?} as a load normalizes it");
        sites.assert_every_site(kind, &expected);
    }
    let sites = sites("propagate-delete-default");
    let error = sites.runtime.delete_preset(Kind::Persona, builtin::DEFAULT_PERSONA).unwrap_err();
    assert!(matches!(error, runtime::Error::Config(config::Error::DeleteDefault { .. })));
}

#[test]
fn a_book_rename_and_delete_reach_every_chat_list_naming_it() {
    let sites = sites("propagate-lore-book");
    let runtime = &sites.runtime;
    let mut expected = runtime.config().defaults;
    assert_eq!(expected.lore.books, ["World", "Kingdoms"]);
    runtime.rename_preset(Kind::LoreBook, "World", "Realm").unwrap();
    expected.lore.books = vec!["Realm".to_owned(), "Kingdoms".to_owned()];
    sites.assert_every_site(Kind::LoreBook, &expected);
    let lazy = Store::new(scratch::listed(runtime, &sites.closed).unwrap().path).open().unwrap();
    runtime.delete_preset(Kind::LoreBook, "Kingdoms").unwrap();
    expected.lore.books = vec!["Realm".to_owned()];
    sites.assert_every_site(Kind::LoreBook, &expected);
    let loaded = Store::new(sites.paths.chats_dir.with_file_name("lazy.db"));
    Chat::from_bundle(lazy).save(&loaded).unwrap();
    let normalized = Chat::load(&loaded, &runtime.config()).unwrap().state;
    assert_eq!(normalized.lore.books, ["Realm"], "a load drops a book no longer in the library");
}

#[test]
fn setting_minimum_activations_or_maximum_recursion_steps_above_0_turns_the_other_off() {
    let mut config = config();
    let mut chat = Chat::new(None);
    let mut set = |key: &str, value: i64| {
        let patch = settings_patch!(lore_settings: Map::from_iter([(key.to_owned(), json!(value))]));
        chat.update_settings(&mut config, &patch).unwrap();
        (chat.state.lore.lore_min_activations, chat.state.lore.lore_max_recursion_steps)
    };
    assert_eq!(set("lore_max_recursion_steps", 3), (0, 3));
    assert_eq!(set("lore_min_activations", 2), (2, 0));
    assert_eq!(set("lore_max_recursion_steps", 1), (0, 1));
    assert_eq!(set("lore_min_activations", 0), (0, 1), "0 leaves the other as it is");
    let books = settings_patch!(lore_settings: map(json!({"books": ["World"]})));
    let error = chat.update_settings(&mut config, &books).unwrap_err();
    assert!(matches!(error, chat::Error::UnknownKey { ref path } if path == "state.lore.books"), "{error}");
}

#[test]
fn a_chat_s_lore_books_name_books_of_the_library() {
    let mut config = config();
    let mut chat = Chat::new(None);
    let books =
        |names: &[&str]| settings_patch!(lore_books: Some(names.iter().map(|name| (*name).to_owned()).collect()));
    chat.update_settings(&mut config, &books(&["Kingdoms", "World"])).unwrap();
    assert_eq!(chat.state.lore.books, ["Kingdoms", "World"]);
    let error = chat.update_settings(&mut config, &books(&["Elsewhere"])).unwrap_err();
    assert_eq!(error.to_string(), "No lore book is named \"Elsewhere\".");
    assert_eq!(chat.state.lore.books, ["Kingdoms", "World"], "a refused list changes nothing");
}

#[test]
fn a_connection_delete_keeps_and_refreshes_the_connection_overrides() {
    let sites = sites("propagate-delete-connection");
    let runtime = &sites.runtime;
    let patch = settings_patch!(connection_overrides: map(json!({"provider": "openrouter"})));
    runtime.update_chat_settings(&sites.saved, &patch).unwrap();
    runtime.delete_preset(Kind::Connection, "Local").unwrap();
    let connection = live_chat(runtime, &sites.saved).state.connection;
    assert_eq!(connection.preset, None);
    assert_eq!(
        connection.overrides,
        map(json!({"port": 6000, "provider": "openrouter", "protocol": "chat_completions"}))
    );
    assert_eq!(saved_state(&sites.runtime, &sites.saved).connection, connection);
}

#[test]
fn a_chat_left_naming_the_old_preset_shows_a_notice_and_retries() {
    let sites = sites("propagate-incomplete");
    let runtime = &sites.runtime;
    let other = runtime.create_chat(None);
    runtime.rename_chat(&other, "Other").unwrap();
    runtime.close_chat(&other).unwrap();
    assert_eq!(runtime.flush(), Vec::<String>::new());
    let closed_path = scratch::listed(runtime, &sites.closed).unwrap().path;
    scratch::writable(&closed_path, false);
    let events = runtime.stream_events();
    let mut expected = runtime.config().defaults;
    runtime.delete_preset(Kind::Persona, "Ada").unwrap();
    let failures = runtime.flush();
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert!(failures[0].starts_with("Closed still names the old persona \"Ada\": "), "{failures:?}");
    let failed =
        |event: &StreamEvent| matches!(event, StreamEvent::WriteFailed { chat_id, .. } if *chat_id == sites.closed);
    assert!(events.try_iter().any(|event| failed(&event)));
    assert_eq!(runtime.flush(), failures, "retried on the next write");
    assert!(!events.try_iter().any(|event| failed(&event)), "and reported once until a write succeeds");
    assert_eq!(runtime.saving(), std::slice::from_ref(&sites.closed), "saving while it retries");
    assert_eq!(file_state(runtime, &sites.closed).participants.persona.preset, "Ada");
    reselect(&mut expected, Kind::Persona, Some(builtin::DEFAULT_PERSONA));
    clear_overrides(&mut expected, Kind::Persona);
    assert_eq!(file_state(runtime, &other), expected);
    for (site, state) in sites.states() {
        if site != "closed chat's file" {
            assert_eq!(state, expected, "the {site}");
        }
    }
    assert!(!runtime.config().item_exists(Kind::Persona, "Ada"));
    scratch::writable(&closed_path, true);
    assert_eq!(saved_state(runtime, &sites.closed), expected, "retried on the next write");
    assert!(runtime.saving().is_empty());
}

#[test]
fn an_open_chat_is_written_from_memory() {
    let sites = sites("propagate-memory");
    let runtime = &sites.runtime;
    let tune = |chat: &mut Chat| {
        chat.state.samplers.chat_completions.overrides = map(json!({"temperature": 0.5}));
    };
    for id in [&sites.saved, &sites.unsaved] {
        runtime.with_chat(id, tune).unwrap();
    }
    runtime.rename_preset(Kind::Persona, "Ada", "Augusta").unwrap();
    let state = live_chat(runtime, &sites.saved).state;
    assert_eq!(state.participants.persona.preset, "Augusta");
    assert_eq!(saved_state(runtime, &sites.saved), state);
    runtime.delete_preset(Kind::Character, "Aria").unwrap();
    let state = live_chat(runtime, &sites.saved).state;
    assert_eq!(state.participants.character.preset, builtin::DEFAULT_CHARACTER);
    assert_eq!(state.samplers.chat_completions.overrides, map(json!({"temperature": 0.5})));
    assert_eq!(saved_state(runtime, &sites.saved), state);
    let unsaved = live_chat(runtime, &sites.unsaved).state;
    assert_eq!(unsaved.participants.character.preset, builtin::DEFAULT_CHARACTER);
    for id in [&sites.unsaved, &sites.temporary] {
        assert!(scratch::listed(runtime, id).is_none(), "never written, it is changed in memory alone");
    }
}

#[test]
fn a_rename_to_the_same_name_touches_nothing() {
    let sites = sites("propagate-same-name");
    let runtime = &sites.runtime;
    let before = sites.states();
    let read = || [&sites.saved, &sites.closed].map(|id| fs::read(scratch::listed(runtime, id).unwrap().path).unwrap());
    let files = read();
    let inputs = inputs(&sites);
    runtime.parity(|parity| parity.record(&inputs, 12));
    for (kind, name) in PRESETS {
        let saved = runtime.rename_preset(kind, name, &format!(" {name} ")).unwrap();
        assert_eq!(saved, name);
    }
    assert!(runtime.saving().is_empty());
    assert_eq!(sites.states(), before);
    assert!(scratch::listed(runtime, &sites.unsaved).is_none());
    assert!(read() == files, "no file is written");
    assert_eq!(runtime.parity(|parity| parity.delta(&inputs)), Some(12));
}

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
    let (paths, runtime) = seeded(test, &value);
    runtime.set_credential(openrouter::KEY, "Personal", api_key("personal")).unwrap();
    runtime.set_credential(openrouter::KEY, "Work", api_key("work")).unwrap();
    runtime.set_credential(koboldcpp::KEY, "Personal", api_key("local")).unwrap();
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
    assert_eq!(runtime.flush(), Vec::<String>::new());
    let sites = Sites { paths, runtime, temporary, saved, unsaved, closed };
    (sites, local)
}

fn preset_accounts(config: &Config) -> Vec<(String, Option<String>)> {
    (config.connection_presets.iter()).map(|preset| (preset.name.clone(), preset.account.clone())).collect()
}

fn named_accounts(names: [(&str, Option<&str>); 3]) -> Vec<(String, Option<String>)> {
    (names.into_iter()).map(|(preset, account)| (preset.to_owned(), account.map(str::to_owned))).collect()
}

fn assert_local_untouched(sites: &Sites, local: &str) {
    let expected = map(json!({"account": "Work"}));
    let connection = live_chat(&sites.runtime, local).state.connection;
    assert_eq!(connection.overrides, expected);
    assert_eq!(saved_state(&sites.runtime, local).connection.overrides, expected);
}

#[test]
fn an_account_rename_follows_every_reference_to_it() {
    let (sites, local) = account_sites("propagate-account-rename");
    let runtime = &sites.runtime;
    let mut expected = runtime.config().defaults;
    let renamed = runtime.rename_account(openrouter::KEY, "Work", " Office  Two ").unwrap();
    assert_eq!(renamed, "Office Two");
    (expected.connection.overrides).insert("account".to_owned(), json!("Office Two"));
    sites.assert_every_site(Kind::Connection, &expected);
    assert_local_untouched(&sites, &local);

    runtime.rename_account(openrouter::KEY, "Personal", "Home").unwrap();
    let presets = named_accounts([("Local", Some("Personal")), ("Router", Some("Home")), ("Router B", Some("Home"))]);
    for config in [runtime.config(), saved_config(&sites.paths)] {
        assert_eq!(preset_accounts(&config), presets);
    }
    sites.assert_every_site(Kind::Connection, &expected);
    assert_eq!(runtime.accounts(openrouter::KEY).unwrap(), ["Home", "Office Two"]);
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
    let chat = live_chat(runtime, &sites.saved);
    let setting = chat.setting(&runtime.config(), Kind::Connection, "account");
    assert_eq!(setting.unwrap().value, Value::Null, "the chat names none");

    runtime.remove_account(openrouter::KEY, "Personal").unwrap();
    let presets = named_accounts([("Local", Some("Personal")), ("Router", None), ("Router B", None)]);
    for config in [runtime.config(), saved_config(&sites.paths)] {
        assert_eq!(preset_accounts(&config), presets);
    }
    sites.assert_every_site(Kind::Connection, &expected);
    assert_eq!(runtime.accounts(openrouter::KEY).unwrap(), Vec::<String>::new());
    assert_eq!(runtime.accounts(koboldcpp::KEY).unwrap(), ["Personal"]);
    let entries: Value = serde_json::from_str(&fs::read_to_string(&sites.paths.credentials_file).unwrap()).unwrap();
    assert_eq!(entries["accounts"], json!({"koboldcpp": {"Personal": api_key("local")}}));
    let error = runtime.remove_account(openrouter::KEY, "Personal").unwrap_err();
    assert!(matches!(error, runtime::Error::UnknownAccount { .. }));
    sites.assert_every_site(Kind::Connection, &expected);
}

#[test]
fn a_preset_whose_provider_changes_names_no_account() {
    let (sites, _) = account_sites("account-provider-change");
    let runtime = &sites.runtime;
    let values = map(json!({"provider": "koboldcpp", "protocol": "text_completions"}));
    runtime.save_library_object(Kind::Connection, Some("Router B"), "Router B", &values).unwrap();
    let values = map(json!({"model": "m/two"}));
    runtime.save_library_object(Kind::Connection, Some("Router"), "Router", &values).unwrap();
    assert_eq!(
        preset_accounts(&runtime.config()),
        named_accounts([("Local", Some("Personal")), ("Router", Some("Personal")), ("Router B", None),])
    );
    let chat = runtime.create_chat(None);
    let patch = settings_patch!(connection_overrides: map(json!({"account": "Work"})));
    runtime.update_chat_settings(&chat, &patch).unwrap();
    let patch = settings_patch!(connection_overrides: map(json!({"provider": "koboldcpp"})));
    runtime.update_chat_settings(&chat, &patch).unwrap();
    let overrides = live_chat(runtime, &chat).state.connection.overrides;
    assert_eq!(overrides.get("account"), Some(&Value::Null), "the preset's Personal is OpenRouter's");
    assert_eq!(overrides.keys().collect::<Vec<_>>(), ["account", "provider", "protocol"], "in its place");
    assert_eq!(runtime.chat_settings(&chat).unwrap().connection_account(), None);
    let patch = settings_patch!(connection_overrides: map(json!({"provider": "openrouter"})));
    runtime.update_chat_settings(&chat, &patch).unwrap();
    let overrides = live_chat(runtime, &chat).state.connection.overrides;
    assert!(!overrides.contains_key("account"), "{overrides:?}");
    assert_eq!(runtime.chat_settings(&chat).unwrap().connection_account(), Some("Personal"));
}

#[test]
fn a_rename_queued_for_a_closed_chat_holds_nothing_back_and_reaches_it_when_it_opens_first() {
    let sites = sites("propagate-queued");
    let runtime = &sites.runtime;
    let other = runtime.create_chat(None);
    runtime.rename_chat(&other, "Other").unwrap();
    runtime.close_chat(&other).unwrap();
    assert_eq!(runtime.flush(), Vec::<String>::new());
    runtime.save_library_object(Kind::Persona, None, "Zoe", &map(json!({"description": "Her."}))).unwrap();
    runtime.rename_preset(Kind::Persona, "Zoe", "Bea").unwrap();
    runtime.rename_preset(Kind::Persona, "Ada", "Zoe").unwrap();
    assert!(runtime.saving().is_empty(), "a queued rewrite is no saving");
    runtime.delete_chat(&other).unwrap();
    let opened = runtime.open_chat(&sites.closed).unwrap();
    assert_eq!(opened.state.participants.persona.preset, "Zoe", "each applied once, in order, as it opens");
    assert_eq!(saved_state(runtime, &sites.closed), opened.state, "and written from the open chat");
}

#[test]
fn a_chat_removed_outside_drops_out_though_a_rewrite_reaching_it_failed() {
    let sites = sites("propagate-removed");
    let runtime = &sites.runtime;
    let path = scratch::listed(runtime, &sites.closed).unwrap().path;
    scratch::writable(&path, false);
    runtime.delete_preset(Kind::Persona, "Ada").unwrap();
    assert_eq!(runtime.flush().len(), 1, "the rewrite fails");
    assert_eq!(runtime.saving(), std::slice::from_ref(&sites.closed));
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(format!("{}{suffix}", path.display()));
    }
    let events = runtime.stream_events();
    runtime.start_rescan();
    while !matches!(events.recv_timeout(std::time::Duration::from_secs(10)).unwrap(), StreamEvent::Rescanned) {}
    assert!(scratch::listed(runtime, &sites.closed).is_none(), "gone from the listing");
    assert!(runtime.saving().is_empty());
    assert_eq!(runtime.flush(), Vec::<String>::new(), "and nothing left to retry");
}
