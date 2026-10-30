use ashyo::chat::{self, Chat, Direction, Patch, Setting, SettingsPatch};
use ashyo::config::{self, Config, EndpointIntent, Kind, Protocol, StopSequence, builtin, sampler_active};
use ashyo::provider::{koboldcpp, openai_compatible, openrouter};
use ashyo::runtime::{self, Runtime};
use ashyo::settings_patch;
use ashyo::storage::{Name, Storage};
use ashyo::view::{Control, LabeledOption, LibraryItem, Number, ui_fields, ungrouped};
use serde_json::{Map, Value, json};
use strum::IntoEnumIterator;
use uuid::Uuid;

use crate::bundle;
use crate::json;
use crate::memory::Memory;
use crate::scratch;
use crate::staging;

use json::map;
use scratch::seeded;
use staging::{api_key, live_chat};

fn config_value() -> Value {
    json!({
        "connection_presets": [
            {"name": "Local", "provider": "koboldcpp", "protocol": "text_completions"},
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
        "characters": [{"name": "Aria", "description": "Her."}], "lore_books": [{"name": "World"}, {"name": "Kingdoms"}]
    })
}

fn config() -> Config {
    Config::from_value(&config_value()).unwrap()
}

fn set(text: &str) -> Patch<String> {
    Patch::Set(text.to_owned())
}

fn setting(chat: &Chat, config: &Config, kind: Kind, key: &str) -> Setting {
    chat.state.setting(config, kind, key).unwrap()
}

fn config_error(error: chat::Error) -> config::Error {
    match error {
        chat::Error::Config(error) => error,
        other => panic!("not a config error: {other:?}"),
    }
}

fn error_path(error: &chat::Error) -> String {
    error.path().expect("an error with a path").to_owned()
}

fn local_chat(config: &mut Config) -> Chat {
    let mut chat = Chat::new(None);
    let patch = settings_patch!(connection_preset: set("Local"));
    chat.update_settings(config, &patch).unwrap();
    chat
}

fn update(chat: &mut Chat, config: &mut Config, patch: &SettingsPatch) -> chat::Result<()> {
    chat.update_settings(config, patch)
}

#[test]
fn a_selected_preset_s_field_reads_through_its_override() {
    let mut config = config();
    config.connection_presets[0].port = Some(5002);
    let mut chat = Chat::new(None);
    chat.state.select(Kind::Connection, Some("Local".to_owned()));
    let read = setting(&chat, &config, Kind::Connection, "port");
    assert_eq!((read.value, read.base), (json!(5002), json!(5002)));
    chat.set_setting(&config, Kind::Connection, "port", &json!(6000)).unwrap();
    let read = setting(&chat, &config, Kind::Connection, "port");
    assert_eq!((read.value, read.base), (json!(6000), json!(5002)));
    assert_eq!(*chat.state.overrides(Kind::Connection).unwrap(), map(json!({"port": 6000})));
}

#[test]
fn a_setting_reads_each_field_as_its_whole_preset_serializes_it() {
    let config = config();
    let mut chat = Chat::new(None);
    for selected in [false, true] {
        if selected {
            for (kind, name) in PRESETS {
                chat.state.select(kind, Some(name.to_owned()));
            }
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
    chat.state.select(Kind::Connection, Some("Local".to_owned()));
    assert_eq!(setting(&chat, &config, Kind::Connection, "address").base, json!("127.0.0.1"));
    assert_eq!(setting(&chat, &config, Kind::Connection, "account").base, Value::Null);
    chat.state.select(Kind::Connection, Some("Router".to_owned()));
    assert_eq!(setting(&chat, &config, Kind::Connection, "address").base, json!("openrouter.ai"));
    assert_eq!(setting(&chat, &config, Kind::Connection, "port").base, Value::Null);
    chat.state.select(Kind::Connection, None);
    *chat.state.overrides_mut(Kind::Connection).unwrap() = map(json!({"provider": "koboldcpp"}));
    assert_eq!(setting(&chat, &config, Kind::Connection, "port").base, json!(5001));
}

#[test]
fn reading_an_unknown_field_names_its_path() {
    let config = config();
    let chat = Chat::new(None);
    let error = chat.state.setting(&config, Kind::Persona, "nope").unwrap_err();
    assert_eq!(error_path(&error), "state.persona.overrides.nope");
}

#[test]
fn an_override_is_stored_while_it_differs_from_the_presets_value() {
    let config = config();
    let mut chat = Chat::new(None);
    chat.state.select(Kind::TextCompletions, Some("Precise".to_owned()));
    let kind = Kind::TextCompletions;
    chat.set_setting(&config, kind, "temperature", &json!(0.5)).unwrap();
    assert!(chat.state.overrides(Kind::TextCompletions).unwrap().is_empty());
    chat.set_setting(&config, kind, "temperature", &json!(0.9)).unwrap();
    assert_eq!(*chat.state.overrides(Kind::TextCompletions).unwrap(), map(json!({"temperature": 0.9})));
    chat.set_setting(&config, kind, "temperature", &json!(0.5)).unwrap();
    assert!(chat.state.overrides(Kind::TextCompletions).unwrap().is_empty());
}

#[test]
fn a_value_equal_to_the_built_in_default_or_a_blank_account_is_no_override() {
    let config = config();
    let mut chat = Chat::new(None);
    let decoded = chat.set_setting(&config, Kind::TextCompletions, "temperature", &json!(1.0)).unwrap();
    assert_eq!(decoded, json!(1));
    assert!(chat.state.overrides(Kind::TextCompletions).unwrap().is_empty());
    chat.set_setting(&config, Kind::Connection, "account", &json!("  ")).unwrap();
    assert!(chat.state.overrides(Kind::Connection).unwrap().is_empty());
}

#[test]
fn setting_rejects_invalid_values_unknown_fields_names_and_templates() {
    let config = config();
    let mut chat = Chat::new(None);
    for (kind, key, value, path) in [
        (Kind::TextCompletions, "mirostat_mode", json!(3), "state.text_completions.overrides.mirostat_mode"),
        (Kind::TextCompletions, "nope", json!(1), "state.text_completions.overrides.nope"),
        (Kind::Connection, "provider", json!("nobody"), "state.connection.overrides.provider"),
    ] {
        assert_eq!(error_path(&chat.set_setting(&config, kind, key, &value).unwrap_err()), path);
    }
    let error = chat.set_setting(&config, Kind::Persona, "name", &json!("Me")).unwrap_err();
    assert!(matches!(config_error(error), config::Error::NotOverridable { .. }));
    for kind in [Kind::ContextTemplate, Kind::InstructTemplate] {
        let error = chat.set_setting(&config, kind, "chat_start", &json!("x")).unwrap_err();
        assert!(matches!(error, chat::Error::NoOverrides { kind: k } if k == kind));
    }
    assert!(chat.state.overrides(Kind::TextCompletions).unwrap().is_empty());
}

#[test]
fn resetting_removes_one_override() {
    let mut config = config();
    let mut chat = Chat::new(None);
    let overrides = json!({"description": "Kind.", "display_name": "Ivy", "example_messages": ["Tea."]});
    *chat.state.overrides_mut(Kind::Character).unwrap() = map(overrides);
    let reset = |key: &str| settings_patch!(character_resets: vec![key.to_owned()]);
    update(&mut chat, &mut config, &reset("description")).unwrap();
    let kept = chat.state.overrides(Kind::Character).unwrap();
    assert_eq!(kept.keys().collect::<Vec<_>>(), ["display_name", "example_messages"], "the others in their order");
    let error = update(&mut chat, &mut config, &reset("nope")).unwrap_err();
    assert_eq!(error_path(&error), "state.character.overrides.nope");
    assert!(matches!(
        config_error(update(&mut chat, &mut config, &reset("name")).unwrap_err()),
        config::Error::NotOverridable { .. }
    ));
}

fn on_local(config: &mut Config) -> Chat {
    let mut chat = Chat::new(None);
    *chat.state.overrides_mut(Kind::Connection).unwrap() = map(json!({"port": 7000}));
    update(&mut chat, config, &settings_patch!(connection_preset: set("Local"))).unwrap();
    chat
}

#[test]
fn selecting_a_connection_preset_clears_its_overrides() {
    let mut config = config();
    let chat = on_local(&mut config);
    assert_eq!(chat.state.selection(Kind::Connection), Some("Local"));
    assert!(chat.state.overrides(Kind::Connection).unwrap().is_empty());
    assert!(chat.time_modified.is_some());
}

#[test]
fn a_connection_preset_gives_the_chat_its_provider_and_protocol() {
    let mut config = config();
    let chat = on_local(&mut config);
    assert_eq!(
        (chat.state.provider(&config), chat.state.protocol(&config)),
        (Some(koboldcpp::KEY), Some(Protocol::TextCompletions))
    );
}

#[test]
fn an_unknown_connection_preset_is_refused_and_a_cleared_one_leaves_no_provider() {
    let mut config = config();
    let mut chat = on_local(&mut config);
    let error = update(&mut chat, &mut config, &settings_patch!(connection_preset: set("Nope"))).unwrap_err();
    assert!(matches!(config_error(error), config::Error::UnknownItem { kind: Kind::Connection, .. }));
    update(&mut chat, &mut config, &settings_patch!(connection_preset: Patch::Clear)).unwrap();
    assert_eq!(chat.state.selection(Kind::Connection), None);
    assert_eq!((chat.state.provider(&config), chat.state.protocol(&config)), (None, None));
}

#[test]
fn choosing_a_provider_overrides_it_and_derives_the_protocol() {
    let mut config = config();
    let mut chat = local_chat(&mut config);
    *chat.state.overrides_mut(Kind::Connection).unwrap() = map(json!({"port": 7000}));
    update(&mut chat, &mut config, &settings_patch!(connection_provider: Patch::Set(openrouter::KEY))).unwrap();
    assert_eq!(chat.state.selection(Kind::Connection), Some("Local"));
    assert_eq!(
        *chat.state.overrides(Kind::Connection).unwrap(),
        map(json!({"provider": "openrouter", "protocol": "chat_completions"}))
    );
    assert_eq!(chat.state.protocol(&config), Some(Protocol::ChatCompletions));
}

#[test]
fn clearing_the_provider_clears_the_preset_and_choosing_one_again_derives_its_protocol() {
    let mut config = config();
    let mut chat = local_chat(&mut config);
    update(&mut chat, &mut config, &settings_patch!(connection_provider: Patch::Clear)).unwrap();
    assert_eq!(chat.state.selection(Kind::Connection), None);
    assert!(chat.state.overrides(Kind::Connection).unwrap().is_empty());
    update(&mut chat, &mut config, &settings_patch!(connection_provider: Patch::Set(koboldcpp::KEY))).unwrap();
    assert_eq!(
        *chat.state.overrides(Kind::Connection).unwrap(),
        map(json!({"provider": "koboldcpp", "protocol": "text_completions"}))
    );
}

#[test]
fn a_protocol_the_provider_does_not_speak_becomes_its_first() {
    let mut config = config();
    let mut chat = local_chat(&mut config);
    update(&mut chat, &mut config, &settings_patch!(connection_protocol: Some(Protocol::ChatCompletions))).unwrap();
    assert!(chat.state.overrides(Kind::Connection).unwrap().is_empty());
    assert_eq!(chat.state.protocol(&config), Some(Protocol::TextCompletions));
}

#[test]
fn connection_resets_and_overrides_apply_to_the_connection() {
    let mut config = config();
    let mut chat = local_chat(&mut config);
    update(
        &mut chat,
        &mut config,
        &settings_patch!(connection_overrides: map(json!({"port": 7000, "account": "Work"}))),
    )
    .unwrap();
    assert_eq!(*chat.state.overrides(Kind::Connection).unwrap(), map(json!({"port": 7000, "account": "Work"})));
    update(&mut chat, &mut config, &settings_patch!(connection_resets: vec!["port".to_owned()])).unwrap();
    assert_eq!(*chat.state.overrides(Kind::Connection).unwrap(), map(json!({"account": "Work"})));
    let error = update(&mut chat, &mut config, &settings_patch!(connection_overrides: map(json!({"port": "high"}))))
        .unwrap_err();
    assert_eq!(error_path(&error), "state.connection.overrides.port");
}

#[test]
fn sampler_changes_need_a_provider() {
    let mut config = config();
    let mut chat = Chat::new(None);
    let error = update(&mut chat, &mut config, &settings_patch!(sampler_preset: set("Precise"))).unwrap_err();
    assert!(matches!(error, chat::Error::NoProvider));
}

fn tuned_local(config: &mut Config) -> (Chat, Map<String, Value>) {
    let mut chat = local_chat(config);
    let overrides = map(json!({"top_p": 0.5}));
    chat.state.overrides_mut(Kind::TextCompletions).unwrap().clone_from(&overrides);
    (chat, overrides)
}

fn sampler_preset(preset: Option<&str>, discard: bool) -> SettingsPatch {
    settings_patch!(sampler_preset: preset.map_or(Patch::Keep, set), discard_sampler_overrides: discard)
}

#[test]
fn a_sampler_preset_change_keeps_the_overrides_unless_asked_and_the_same_preset_keeps_them_always() {
    let mut config = config();
    let (mut chat, overrides) = tuned_local(&mut config);
    update(&mut chat, &mut config, &sampler_preset(Some("Precise"), false)).unwrap();
    assert_eq!(chat.state.selection(Kind::TextCompletions), Some("Precise"));
    assert_eq!(*chat.state.overrides(Kind::TextCompletions).unwrap(), overrides);
    update(&mut chat, &mut config, &sampler_preset(Some("Precise"), true)).unwrap();
    assert_eq!(*chat.state.overrides(Kind::TextCompletions).unwrap(), overrides, "the same preset");
}

#[test]
fn a_sampler_preset_change_asked_to_discard_the_overrides_drops_them() {
    let mut config = config();
    let (mut chat, _) = tuned_local(&mut config);
    update(&mut chat, &mut config, &sampler_preset(Some("Loose"), true)).unwrap();
    assert_eq!(chat.state.selection(Kind::TextCompletions), Some("Loose"));
    assert!(chat.state.overrides(Kind::TextCompletions).unwrap().is_empty());
}

#[test]
fn discarding_the_sampler_overrides_alone_drops_them_from_the_protocols_samplers_only() {
    let mut config = config();
    let (mut chat, _) = tuned_local(&mut config);
    update(&mut chat, &mut config, &sampler_preset(None, true)).unwrap();
    assert!(chat.state.overrides(Kind::TextCompletions).unwrap().is_empty());
    assert!(chat.state.selection(Kind::ChatCompletions).is_none());
}

#[test]
fn a_sampler_preset_of_the_other_protocol_is_unknown() {
    let mut config = config();
    let (mut chat, _) = tuned_local(&mut config);
    let error = update(&mut chat, &mut config, &sampler_preset(Some("Creative"), false)).unwrap_err();
    assert!(matches!(config_error(error), config::Error::UnknownItem { kind: Kind::TextCompletions, .. }));
}

#[test]
fn sampler_resets_defaults_and_overrides() {
    let mut config = config();
    let mut chat = local_chat(&mut config);
    chat.state.select(Kind::TextCompletions, Some("Precise".to_owned()));
    update(&mut chat, &mut config, &settings_patch!(use_sampler_defaults: true)).unwrap();
    assert_eq!(*chat.state.overrides(Kind::TextCompletions).unwrap(), map(json!({"temperature": 1, "top_k": 0})));
    update(
        &mut chat,
        &mut config,
        &settings_patch!(sampler_resets: vec!["top_k".to_owned()], sampler_overrides: map(json!({"stop": ["END"]}))),
    )
    .unwrap();
    assert_eq!(*chat.state.overrides(Kind::TextCompletions).unwrap(), map(json!({"temperature": 1, "stop": ["END"]})));
    for patch in [
        settings_patch!(sampler_resets: vec!["name".to_owned()]),
        settings_patch!(sampler_overrides: map(json!({"name": "x"}))),
    ] {
        let error = update(&mut chat, &mut config, &patch).unwrap_err();
        assert_eq!(error_path(&error), "state.text_completions.overrides.name");
    }
}

fn tersely(config: &mut Config) -> Chat {
    let mut chat = Chat::new(None);
    update(&mut chat, config, &settings_patch!(system_prompt: set("Be terse."))).unwrap();
    update(&mut chat, config, &settings_patch!(system_prompt_preset: set("Neutral"))).unwrap();
    chat
}

fn prompt_override(chat: &Chat) -> Option<Value> {
    chat.state.overrides(Kind::SystemPrompt).unwrap().get("content").cloned()
}

#[test]
fn the_system_prompt_keeps_its_override_across_selections() {
    let mut config = config();
    let chat = tersely(&mut config);
    assert_eq!(chat.state.selection(Kind::SystemPrompt), Some("Neutral"));
    assert_eq!(prompt_override(&chat), Some(json!("Be terse.")));
}

#[test]
fn a_system_prompt_equal_to_its_presets_is_no_override() {
    let mut config = config();
    let mut chat = tersely(&mut config);
    update(&mut chat, &mut config, &settings_patch!(discard_system_prompt_override: true)).unwrap();
    assert_eq!(prompt_override(&chat), None);
    update(&mut chat, &mut config, &settings_patch!(system_prompt: set("Be brief."))).unwrap();
    assert_eq!(prompt_override(&chat), None);
}

#[test]
fn clearing_the_system_prompt_and_its_preset_leaves_an_empty_base() {
    let mut config = config();
    let mut chat = tersely(&mut config);
    update(&mut chat, &mut config, &settings_patch!(system_prompt: Patch::Clear, system_prompt_preset: Patch::Clear))
        .unwrap();
    assert_eq!(prompt_override(&chat), None);
    assert_eq!(chat.state.selection(Kind::SystemPrompt), None);
    assert_eq!(setting(&chat, &config, Kind::SystemPrompt, "content").base, json!(""));
}

#[test]
fn templates_select_by_name_or_fall_back_to_the_default() {
    let mut config = config();
    let mut chat = Chat::new(None);
    update(&mut chat, &mut config, &settings_patch!(context_template: set("Story"), instruct_template: set("Plain")))
        .unwrap();
    assert_eq!(chat.state.selection(Kind::ContextTemplate), Some("Story"));
    assert_eq!(chat.state.selection(Kind::InstructTemplate), Some("Plain"));
    update(&mut chat, &mut config, &settings_patch!(context_template: Patch::Clear)).unwrap();
    assert_eq!(chat.state.selection(Kind::ContextTemplate), None);
    assert_eq!(setting(&chat, &config, Kind::ContextTemplate, "chat_start").base, json!(""));
    let error = update(&mut chat, &mut config, &settings_patch!(instruct_template: set("Nope"))).unwrap_err();
    assert!(matches!(config_error(error), config::Error::UnknownItem { kind: Kind::InstructTemplate, .. }));
}

fn tired(config: &mut Config) -> Chat {
    let mut chat = Chat::new(None);
    *chat.state.overrides_mut(Kind::Persona).unwrap() = map(json!({"description": "Tired."}));
    update(&mut chat, config, &persona(builtin::DEFAULT_PERSONA)).unwrap();
    chat
}

#[test]
fn selecting_the_same_participant_keeps_its_overrides_and_another_clears_them() {
    let mut config = config();
    let mut chat = tired(&mut config);
    assert_eq!(*chat.state.overrides(Kind::Persona).unwrap(), map(json!({"description": "Tired."})));
    update(&mut chat, &mut config, &persona("Ada")).unwrap();
    assert_eq!(chat.state.selection(Kind::Persona), Some("Ada"));
    assert!(chat.state.overrides(Kind::Persona).unwrap().is_empty());
}

#[test]
fn selecting_an_unknown_participant_is_refused() {
    let mut config = config();
    let mut chat = tired(&mut config);
    let error = update(&mut chat, &mut config, &persona("Nobody")).unwrap_err();
    assert!(matches!(config_error(error), config::Error::UnknownItem { kind: Kind::Persona, .. }));
}

#[test]
fn a_character_selected_with_overrides_keeps_those_that_differ_and_the_personas_untouched() {
    let mut config = config();
    let mut chat = tired(&mut config);
    let patch = settings_patch!(
        character: Some("Aria".to_owned()),
        character_overrides: map(json!({"display_name": "Ari", "description": "Her."})),
        persona_overrides: map(json!({"description": "Tired."})),
    );
    update(&mut chat, &mut config, &patch).unwrap();
    assert_eq!(chat.state.selection(Kind::Character), Some("Aria"));
    assert_eq!(*chat.state.overrides(Kind::Character).unwrap(), map(json!({"display_name": "Ari"})));
    assert_eq!(*chat.state.overrides(Kind::Persona).unwrap(), map(json!({"description": "Tired."})));
}

fn nyx_config() -> Config {
    let mut config = config();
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
    config
}

fn select(character: &str) -> SettingsPatch {
    settings_patch!(character: Some(character.to_owned()))
}

fn persona(name: &str) -> SettingsPatch {
    settings_patch!(persona: Some(name.to_owned()))
}

fn nyx_chat(config: &mut Config) -> Chat {
    let mut chat = Chat::new(None);
    update(&mut chat, config, &select("Nyx")).unwrap();
    chat
}

fn say_hello(chat: &mut Chat, config: &Config) {
    let hello = chat::Message::human(chat, config, "Hello.".to_owned());
    chat.register_turn(chat::Turn::new(hello));
}

fn contents(turn: &chat::Turn) -> Vec<&str> {
    turn.alternates.iter().map(|message| message.content.as_str()).collect()
}

fn greeted() -> (Config, Chat) {
    let mut config = nyx_config();
    let mut chat = Chat::new(None);
    let patch = SettingsPatch {
        persona: Some("Ada".to_owned()),
        character_overrides: map(json!({"greetings": ["Overridden."]})),
        ..select("Nyx")
    };
    update(&mut chat, &mut config, &patch).unwrap();
    (config, chat)
}

#[test]
fn selecting_a_character_seeds_an_empty_chat_with_one_visible_turn_of_its_greetings() {
    let (_, chat) = greeted();
    let turn = chat.tail_turn().unwrap();
    assert_eq!((chat.item_count(), turn.parent, chat.leaf()), (1, None, Some(turn.id)), "the first turn and the leaf");
    assert_eq!((turn.hidden, turn.active_message), (false, Some(0)));
    assert_eq!(contents(turn), ["You made it after all.", "Back again?", "Nyx waits for Ada by the gate."]);
}

#[test]
fn a_seeded_greeting_is_the_characters_and_what_follows_is_the_personas() {
    let (config, chat) = greeted();
    for message in &chat.tail_turn().unwrap().alternates {
        assert!(message.reply.is_none() && message.greeting, "a greeting, not a reply: {message:?}");
        assert_eq!((message.role, &*message.participant), (chat::Role::Assistant, "Nyx"));
    }
    let greeting = chat::Message::human(&chat, &config, "Hello.".to_owned());
    assert_eq!((greeting.role, &*greeting.participant), (chat::Role::User, "Ada"));
}

#[test]
fn greetings_are_formatted_as_the_context_template_sets() {
    let mut config = nyx_config();
    config
        .update_item(Kind::ContextTemplate, "Story", &map(json!({"normalize_whitespace": true, "trim_spaces": false})))
        .unwrap();
    let values = map(json!({"greetings": ["Hi.\n\n\n\nBye.  ", "  Hm.  "]}));
    config.update_item(Kind::Character, "Nyx", &values).unwrap();
    let mut chat = Chat::new(None);
    let patch = SettingsPatch { context_template: set("Story"), ..select("Nyx") };
    update(&mut chat, &mut config, &patch).unwrap();
    assert_eq!(contents(chat.tail_turn().unwrap()), ["Hi.\n\nBye.", "Hm."]);

    let chat = nyx_chat(&mut config);
    assert_eq!(contents(chat.tail_turn().unwrap()), ["Hi.\n\n\n\nBye.", "Hm."]);
}

#[test]
fn greetings_seed_only_an_empty_chat_on_a_character_selection() {
    let mut config = nyx_config();

    let mut chat = Chat::new(None);
    say_hello(&mut chat, &config);
    update(&mut chat, &mut config, &select("Nyx")).unwrap();
    assert_eq!(chat.item_count(), 1);
    assert_eq!(contents(chat.tail_turn().unwrap()), ["Hello."]);

    let mut chat = Chat::new(None);
    update(&mut chat, &mut config, &select("Aria")).unwrap();
    assert_eq!(chat.item_count(), 0);

    let mut chat = Chat::new(None);
    chat.state.select(Kind::Character, Some("Nyx".to_owned()));
    let patch = settings_patch!(
        persona: Some("Ada".to_owned()), character_overrides: map(json!({"description": "Roof."})),
    );
    update(&mut chat, &mut config, &patch).unwrap();
    assert_eq!(chat.item_count(), 0);

    let values = map(json!({"greetings": ["", "  \t "]}));
    config.update_item(Kind::Character, "Nyx", &values).unwrap();
    update(&mut chat, &mut config, &select("Nyx")).unwrap();
    assert_eq!(chat.item_count(), 0);
}

#[test]
fn reselecting_the_character_seeds_a_chat_emptied_again() {
    let mut config = nyx_config();
    let mut chat = nyx_chat(&mut config);
    let first = chat.tail_turn().unwrap().id;
    update(&mut chat, &mut config, &select("Nyx")).unwrap();
    assert_eq!(chat.item_count(), 1);
    chat.delete_turns(&[first]).unwrap();
    update(&mut chat, &mut config, &select("Nyx")).unwrap();
    assert_eq!(chat.item_count(), 1);
    let turn = chat.tail_turn().unwrap();
    assert_ne!(turn.id, first);
    assert_eq!(turn.item_count(), 3);
}

fn add_hoot(config: &mut Config) {
    let values = map(json!({"description": "Owl.", "greetings": ["Hoo."]}));
    config.create_item(Kind::Character, None, "Hoot", &values).unwrap();
}

#[test]
fn another_character_replaces_a_greeting_only_chat_s_greetings() {
    let mut config = nyx_config();
    add_hoot(&mut config);
    let mut chat = nyx_chat(&mut config);
    let first = chat.turns[0].id;
    update(&mut chat, &mut config, &select("Hoot")).unwrap();
    assert_eq!(chat.turns.len(), 1);
    let turn = chat.tail_turn().unwrap().clone();
    assert_ne!(turn.id, first);
    assert_eq!(contents(&turn), ["Hoo."]);
    assert_eq!(chat.leaf(), Some(turn.id));
    update(&mut chat, &mut config, &select("Hoot")).unwrap();
    assert_eq!(chat.tail_turn().unwrap().id, turn.id);
}

#[test]
fn a_character_without_greetings_leaves_a_greeting_only_chat_empty() {
    let mut config = nyx_config();
    let mut chat = nyx_chat(&mut config);
    update(&mut chat, &mut config, &select("Aria")).unwrap();
    assert!(chat.turns.is_empty());
    assert_eq!(chat.leaf(), None);
}

#[test]
fn a_character_switch_keeps_the_greeting_once_a_turn_follows() {
    let mut config = nyx_config();
    add_hoot(&mut config);
    let mut chat = nyx_chat(&mut config);
    say_hello(&mut chat, &config);
    let before = chat.turns.clone();
    update(&mut chat, &mut config, &select("Hoot")).unwrap();
    assert_eq!(chat.turns, before);
    update(&mut chat, &mut config, &select("Aria")).unwrap();
    assert_eq!(chat.turns, before);
    assert_eq!(contents(&chat.turns[0])[0], "You made it after all.");
    chat.switch_leaf(Some(before[0].id)).unwrap();
    update(&mut chat, &mut config, &select("Hoot")).unwrap();
    assert_eq!(chat.turns[..2], before[..], "a greeting something hangs from stays");
    assert_eq!((chat.item_count(), contents(chat.tail_turn().unwrap())), (1, vec!["Hoo."]));
}

#[test]
fn another_character_replaces_a_greeting_a_delete_left_alone_and_drops_the_link_that_led_to_it() {
    let mut config = config();
    add_hoot(&mut config);
    let mut chat = Chat::new(None);
    say_hello(&mut chat, &config);
    let hi = chat::Message::with_participant(chat::Role::Assistant, "Nyx".to_owned(), "Hi.".to_owned(), &chat.source);
    chat.register_turn(chat::Turn::new(chat::Message { greeting: true, ..hi }));
    let before = chat.turns.clone();
    chat.delete_turns(&[before[0].id]).unwrap();
    update(&mut chat, &mut config, &select("Hoot")).unwrap();
    assert_eq!(chat.turns[..2], before[..], "the branch the greeting came from stays");
    assert_eq!((chat.turns.len(), contents(chat.tail_turn().unwrap())), (3, vec!["Hoo."]));
}

fn swiped_greeting(config: &mut Config) -> (Chat, Uuid) {
    let mut chat = nyx_chat(config);
    let first = chat.turns[0].id;
    chat.cycle_turn(first, Direction::Left).unwrap();
    chat.label_turn(&chat.spot(first).unwrap(), "Gate").unwrap();
    chat.toggle_turn(first).unwrap();
    update(&mut chat, config, &persona("Ada")).unwrap();
    (chat, first)
}

#[test]
fn a_persona_switch_reseeds_an_untouched_greeting_keeping_its_swipe_label_and_switch() {
    let mut config = nyx_config();
    let (chat, first) = swiped_greeting(&mut config);
    let turn = chat.tail_turn().unwrap().clone();
    assert_eq!((chat.turns.len(), chat.leaf()), (1, Some(turn.id)), "the old greeting dropped");
    assert_ne!(turn.id, first);
    assert_eq!(turn.active().unwrap().content.as_str(), "Nyx waits for Ada by the gate.");
    assert_eq!((turn.active_message, turn.label.as_deref(), turn.hidden), (Some(2), Some("Gate"), true));
}

fn regreeted(config: &mut Config) -> Chat {
    add_hoot(config);
    let (mut chat, _) = swiped_greeting(config);
    update(&mut chat, config, &persona(builtin::DEFAULT_PERSONA)).unwrap();
    config.update_item(Kind::Character, "Nyx", &map(json!({"greetings": ["Hi, {{user}}."]}))).unwrap();
    update(&mut chat, config, &persona("Ada")).unwrap();
    chat
}

#[test]
fn a_greeting_reseeded_past_the_greetings_left_lands_on_the_first() {
    let mut config = nyx_config();
    let chat = regreeted(&mut config);
    let turn = chat.tail_turn().unwrap();
    assert_eq!((contents(turn), turn.active_message), (vec!["Hi, Ada."], Some(0)));
}

#[test]
fn a_persona_and_character_switch_together_take_the_characters_greeting_whole() {
    let mut config = nyx_config();
    let mut chat = regreeted(&mut config);
    let both = SettingsPatch { persona: Some(builtin::DEFAULT_PERSONA.to_owned()), ..select("Hoot") };
    update(&mut chat, &mut config, &both).unwrap();
    let turn = chat.tail_turn().unwrap();
    assert_eq!((contents(turn), turn.label.as_deref(), turn.hidden), (vec!["Hoo."], None, false));
}

type Touch = fn(&mut Chat, &mut Config);

#[test]
fn a_persona_switch_keeps_a_greeting_edited_generated_followed_streaming_or_with_nothing_to_seed() {
    let base = nyx_config();
    let touches: [(&str, Touch); 5] = [
        ("edited", |chat, config| {
            let (turn, message) = (chat.turns[0].id, chat.turns[0].alternates[1].id);
            chat.edit_message(config, turn, message, "Back.").unwrap();
        }),
        ("generated", |chat, config| {
            let reply = chat::Message::model(chat, config);
            let turn = chat.turns[0].id;
            chat.append_message(turn, reply).unwrap();
        }),
        ("followed", |chat, config| say_hello(chat, config)),
        ("streaming", |chat, _| chat.streaming = true),
        ("nothing to seed", |_, config| {
            config.update_item(Kind::Character, "Nyx", &map(json!({"greetings": [" "]}))).unwrap();
        }),
    ];
    for (what, touch) in touches {
        let mut config = base.clone();
        let mut chat = nyx_chat(&mut config);
        touch(&mut chat, &mut config);
        let before = chat.turns.clone();
        update(&mut chat, &mut config, &persona("Ada")).unwrap();
        assert_eq!(chat.turns, before, "{what}");
    }
}

#[test]
fn a_restart_hangs_the_current_greetings_from_the_root_and_keeps_the_tree() {
    let mut config = nyx_config();
    let mut chat = nyx_chat(&mut config);
    say_hello(&mut chat, &config);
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
    update(&mut chat, &mut config, &settings_patch!(global_banned_tokens: Some(vec!["ban".to_owned()]))).unwrap();
    assert_eq!(config.sampler_globals.banned_tokens, ["ban"]);
}

fn endpoint(chat: &Chat, config: &Config, intent: EndpointIntent) -> Option<String> {
    chat.endpoint_url(config, intent).unwrap()
}

#[test]
fn a_koboldcpp_endpoint_takes_the_presets_port_or_the_overrides_address() {
    let mut config = config();
    config.connection_presets[0].port = Some(5002);
    let mut chat = local_chat(&mut config);
    let generate = endpoint(&chat, &config, EndpointIntent::TextCompletions);
    assert_eq!(generate.as_deref(), Some("http://127.0.0.1:5002/api/extra/generate/stream"));
    assert_eq!(endpoint(&chat, &config, EndpointIntent::ModelList), None);
    *chat.state.overrides_mut(Kind::Connection).unwrap() = map(json!({"address": "10.0.0.2", "port": null}));
    let abort = endpoint(&chat, &config, EndpointIntent::Abort);
    assert_eq!(abort.as_deref(), Some("http://10.0.0.2/api/extra/abort"));
}

#[test]
fn openrouter_ignores_an_address_and_port_and_a_compatible_endpoint_keeps_its_base_urls_query() {
    let mut config = config();
    let mut chat = local_chat(&mut config);
    chat.state.select(Kind::Connection, Some("Router".to_owned()));
    *chat.state.overrides_mut(Kind::Connection).unwrap() = map(json!({"address": "elsewhere", "port": 99}));
    let chat_completions = endpoint(&chat, &config, EndpointIntent::ChatCompletions);
    assert_eq!(chat_completions.as_deref(), Some("https://openrouter.ai/api/v1/chat/completions"));
    chat.state.select(Kind::Connection, None);
    let compatible = json!({"provider": "openai-compatible", "base_url": "http://10.0.0.3:8000/v1/?key=1"});
    *chat.state.overrides_mut(Kind::Connection).unwrap() = map(compatible);
    let models = endpoint(&chat, &config, EndpointIntent::ModelList);
    assert_eq!(models.as_deref(), Some("http://10.0.0.3:8000/v1/models?key=1"));
}

#[test]
fn a_chat_without_a_provider_has_no_endpoint() {
    let config = config();
    let chat = Chat::new(None);
    assert!(matches!(chat.endpoint_url(&config, EndpointIntent::ChatCompletions), Err(chat::Error::NoProvider)));
}

#[test]
fn loading_derives_the_protocol_and_drops_a_provider_naming_none() {
    let mut value = config_value();
    value["connection_presets"][0]["protocol"] = json!("chat_completions");
    let (memory, runtime) = seeded(&value);
    let closed = |overrides: Value| {
        let id = runtime.create_chat(false);
        let select = |chat: &mut Chat| {
            chat.state.select(Kind::Connection, Some("Local".to_owned()));
            *chat.state.overrides_mut(Kind::Connection).unwrap() = map(overrides);
        };
        runtime.with_chat(&id, select).unwrap();
        runtime.close_chat(&id).unwrap();
        assert_eq!(runtime.flush(), Vec::<String>::new());
        id
    };

    let id = closed(json!({}));
    let loaded = runtime.open_chat(&id).unwrap();
    let expected = map(json!({"protocol": "text_completions"}));
    assert_eq!(*loaded.state.overrides(Kind::Connection).unwrap(), expected);
    let state = saved_state(&memory, &runtime, &id);
    assert_eq!(*state.overrides(Kind::Connection).unwrap(), expected);

    let id = closed(json!({"provider": "nobody", "port": 7000}));
    let loaded = runtime.open_chat(&id).unwrap();
    assert_eq!(loaded.state.selection(Kind::Connection), None);
    assert!(loaded.state.overrides(Kind::Connection).unwrap().is_empty());
}

#[test]
fn stop_sequences_gather_the_sampler_instruct_and_context_stops() {
    let mut config = Config::default();
    let mut chat = Chat::new(None);
    *chat.state.overrides_mut(Kind::TextCompletions).unwrap() = map(json!({"stop": ["END", "END", " "]}));
    assert_eq!(
        chat.text_completions_stop_sequences(&config).unwrap(),
        ["END", "User:", "Assistant:", "System:", "\nUser:"]
    );

    chat.state.clear_overrides(Kind::TextCompletions);
    chat.state.select(Kind::InstructTemplate, Some("ChatML".to_owned()));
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
fn a_new_config_item_takes_its_trimmed_name_in_order_and_the_defaults_beneath_its_values() {
    let mut config = config();
    let kind = Kind::TextCompletions;
    let name = config.create_item(kind, None, " Fresh ", &map(json!({"top_k": 5}))).unwrap();
    assert_eq!(name, "Fresh");
    let names: Vec<&str> = config.sampler_presets.text_completions.iter().map(|preset| preset.name.as_str()).collect();
    assert_eq!(names, ["Fresh", "Loose", "Precise"]);
    let fresh = &config.sampler_presets.text_completions[0];
    assert_eq!((fresh.samplers.top_k, fresh.samplers.temperature), (5, 1.0));
}

#[test]
fn a_config_item_created_from_another_copies_its_values() {
    let mut config = config();
    let copy = config.create_item(Kind::TextCompletions, Some("Precise"), "Copy", &Map::new()).unwrap();
    assert_eq!(config.current_fields(Kind::TextCompletions, Some(&copy)).unwrap()["temperature"], json!(0.5));
}

#[test]
fn a_config_item_is_renamed_to_its_trimmed_name_in_order_updated_and_deleted_by_name() {
    let mut config = config();
    let kind = Kind::TextCompletions;
    assert_eq!(config.rename_item(kind, "Loose", "Zed").unwrap(), "Zed");
    assert_eq!(config.sampler_presets.text_completions.last().unwrap().name, "Zed");
    assert_eq!(config.rename_item(kind, "Zed", "Zed ").unwrap(), "Zed");
    config.update_item(kind, "Zed", &map(json!({"top_p": 0.25}))).unwrap();
    assert_eq!(config.current_fields(kind, Some("Zed")).unwrap()["top_p"], json!(0.25));
    config.delete_item(kind, "Zed").unwrap();
    assert!(!config.item_exists(kind, "Zed"));
}

#[test]
fn a_config_item_name_must_be_given_free_and_known() {
    let mut config = config();
    let values = Map::new();
    assert!(matches!(config.create_item(Kind::Persona, None, "  ", &values), Err(config::Error::NameRequired)));
    for taken in
        [config.create_item(Kind::Persona, None, "Ada", &values), config.rename_item(Kind::Persona, "Ada", "User")]
    {
        assert!(matches!(taken, Err(config::Error::NameTaken)));
    }
    let unknown =
        [config.rename_item(Kind::Persona, "Nobody", "X").map(drop), config.delete_item(Kind::Connection, "Nobody")];
    for unknown in unknown {
        assert!(matches!(unknown, Err(config::Error::UnknownItem { .. })));
    }
    assert_eq!(config, self::config());
}

#[test]
fn a_config_item_change_is_refused_at_its_fields_path_or_for_a_default() {
    let mut config = config();
    assert!(matches!(
        config.update_item(Kind::Persona, "Ada", &map(json!({"name": "X"}))),
        Err(config::Error::NotOverridable { .. })
    ));
    let error = config.update_item(Kind::Persona, "Ada", &map(json!({"nope": 1}))).unwrap_err();
    assert_eq!(error.path(), Some("config.personas[0].nope"));
    let error = config.create_item(Kind::Connection, None, "Bare", &Map::new()).unwrap_err();
    assert_eq!(error.path(), Some("config.connection_presets[2].provider"));
    assert!(matches!(
        config.delete_item(Kind::Persona, builtin::DEFAULT_PERSONA),
        Err(config::Error::DeleteDefault { kind: Kind::Persona })
    ));
    assert_eq!(config, self::config());
}

fn saved_config(memory: &Memory) -> Config {
    Config::load(memory).unwrap()
}

fn saved_state(memory: &Memory, runtime: &Runtime, id: &str) -> chat::State {
    memory.store(&scratch::saved(runtime, id)).open().unwrap().state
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
        Kind::LoreBook => settings_patch!(lore_settings: values.clone()),
        _ => settings_patch!(sampler_overrides: values.clone()),
    };
    let result = match via {
        "chat" => runtime.update_chat_settings(chat, &patch).map(drop),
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
    let step = |bound: Number, by: i8| match bound {
        Number::Integer(bound) => [json!(bound + i64::from(by)), json!(bound)],
        Number::Real(bound) => [json!(bound + f64::from(by) / 100.0), json!(bound)],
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

fn on_preset(runtime: &Runtime, preset: &str) -> String {
    let chat = runtime.create_chat(false);
    runtime.update_chat_settings(&chat, &settings_patch!(connection_preset: set(preset))).unwrap();
    chat
}

#[test]
fn every_bounded_connection_and_sampler_field_refuses_by_its_label_in_a_chat_and_the_library() {
    let (_, runtime) = seeded(&config_value());
    let item = |kind, name| runtime.library_item(kind, Some(name)).unwrap();
    let mut checked = 0;
    for (preset, samplers, presets) in
        [("Local", Kind::TextCompletions, "Precise"), ("Router", Kind::ChatCompletions, "Creative")]
    {
        let chat = on_preset(&runtime, preset);
        let (LibraryItem::Connection(connection), LibraryItem::Samplers(sampler)) =
            (item(Kind::Connection, preset), item(samplers, presets))
        else {
            panic!("a connection and a sampler preset")
        };
        let connection = ungrouped(&connection.groups)
            .map(|field| ((Kind::Connection, preset), field.key, cases(&field.label, field.min, field.max, &[])));
        let samplers = ungrouped(&sampler)
            .map(|field| ((samplers, presets), field.key, cases(&field.label, field.min, field.max, &field.options)));
        for (item, key, cases) in connection.chain(samplers) {
            for via in ["chat", "library"] {
                for (value, refusal) in &cases {
                    assert_eq!(&write(&runtime, &chat, via, item, key, value), refusal, "{key} = {value} via {via}");
                    checked += 1;
                }
            }
        }
    }
    assert!(checked > 150, "every bounded field of both protocols is written: {checked}");
}

#[test]
fn a_text_completions_sampler_refuses_a_value_of_the_wrong_shape_by_its_label() {
    let (_, runtime) = seeded(&config_value());
    let chat = on_preset(&runtime, "Local");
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
    ] {
        assert_eq!(write(&runtime, &chat, "chat", (Kind::TextCompletions, ""), key, &value), refusal, "{key}");
    }
}

#[test]
fn a_connections_provider_and_protocol_refuse_an_unknown_value_by_their_label() {
    let (_, runtime) = seeded(&config_value());
    let chat = on_preset(&runtime, "Local");
    for (key, refusal) in [
        ("provider", "Invalid value for Provider."),
        ("protocol", "Protocol must be one of: chat_completions, text_completions."),
    ] {
        for via in ["chat", "library"] {
            let written = write(&runtime, &chat, via, (Kind::Connection, "Local"), key, &json!("nope"));
            assert_eq!(written, refusal, "{key} via {via}");
        }
    }
}

#[test]
fn a_compatible_connection_refuses_a_bad_base_url_or_extra_fields_by_their_label() {
    let (_, runtime) = seeded(&config_value());
    let compatible = map(json!({"provider": openai_compatible::KEY, "protocol": "chat_completions"}));
    runtime.save_library_object(Kind::Connection, None, "Compatible", &compatible).unwrap();
    let chat = on_preset(&runtime, "Compatible");
    let object = "Extra request fields must be a JSON object.";
    for (key, value, refusal) in [
        ("base_url", json!("localhost:1234/v1"), "Not a valid URL."),
        ("base_url", json!("ftp://example.com/v1"), "Not a valid URL."),
        ("base_url", json!(" https://api.example.com/v1 "), ""),
        ("extra_request_fields", json!([1]), object),
        ("extra_request_fields", json!("{}"), object),
        ("extra_request_fields", json!({"thinking": false}), ""),
    ] {
        for via in ["chat", "library"] {
            let written = write(&runtime, &chat, via, (Kind::Connection, "Compatible"), key, &value);
            assert_eq!(written, refusal, "{key} = {value} via {via}");
        }
    }
}

#[test]
fn every_template_field_refuses_an_option_outside_its_list_by_its_label() {
    let (_, runtime) = seeded(&config_value());
    for kind in [Kind::ContextTemplate, Kind::InstructTemplate] {
        let name = kind.default_name().unwrap();
        let Ok(LibraryItem::Fields(fields)) = runtime.library_item(kind, Some(name)) else { panic!("a library item") };
        for field in &fields {
            for (value, refusal) in cases(&field.label, None, None, &field.options) {
                assert_eq!(write(&runtime, "", "library", (kind, name), field.key, &value), refusal, "{}", field.key);
            }
        }
    }
}

fn boolean_cases(
    label: &str,
    min: Option<Number>,
    max: Option<Number>,
    options: &[LabeledOption],
    control: Control,
) -> Vec<(Value, String)> {
    let mut cases = cases(label, min, max, options);
    if control == Control::Boolean {
        cases.push((json!("yes"), format!("{label} must be true or false.")));
    }
    cases
}

#[test]
fn every_lore_setting_refuses_by_its_label() {
    let (_, runtime) = seeded(&config_value());
    let chat = on_preset(&runtime, "Local");
    for field in ungrouped(&runtime.chat_settings(&chat).unwrap().lore_settings) {
        for (value, refusal) in &boolean_cases(&field.label, field.min, field.max, &field.options, field.control) {
            let error = write(&runtime, &chat, "chat", (Kind::LoreBook, ""), field.key, value);
            assert_eq!(&error, refusal, "{} = {value}", field.key);
        }
    }
}

#[test]
fn every_ui_option_refuses_by_its_label() {
    let (_, runtime) = seeded(&config_value());
    for field in ui_fields() {
        for (value, refusal) in boolean_cases(&field.label, field.min, field.max, &field.options, field.control) {
            let result = runtime.update_ui(&Map::from_iter([(field.key.to_owned(), value.clone())]));
            let error = result.err();
            assert_eq!(error.as_ref().map(ToString::to_string).unwrap_or_default(), refusal, "{} = {value}", field.key);
            assert!(error.is_none_or(|error| error.is_refusal()), "{} = {value} is a refusal", field.key);
        }
    }
}

#[test]
fn a_settings_patch_saves_the_chat_and_config_it_changed() {
    let (memory, runtime) = seeded(&config_value());
    let id = runtime.create_chat(false);
    let patch = settings_patch!(global_banned_tokens: Some(vec!["ban".to_owned()]), persona: Some("Ada".to_owned()));
    runtime.update_chat_settings(&id, &patch).unwrap();
    assert_eq!(saved_config(&memory).sampler_globals.banned_tokens, ["ban"]);
    assert_eq!(runtime.config().to_value(), saved_config(&memory).to_value());
    assert_eq!(saved_state(&memory, &runtime, &id).selection(Kind::Persona), Some("Ada"));
    assert_eq!(scratch::listed(&runtime, &id).unwrap().meta.persona, "Ada");
}

#[test]
fn a_failing_settings_patch_changes_nothing() {
    let (memory, runtime) = seeded(&config_value());
    let id = runtime.create_chat(false);
    let before = bundle::contents(&live_chat(&runtime, &id));
    let patch = settings_patch!(
        global_banned_tokens: Some(vec!["ban".to_owned()]), persona: Some("Ada".to_owned()),
        character: Some("Nobody".to_owned()),
    );
    assert!(runtime.update_chat_settings(&id, &patch).is_err());
    assert_eq!(bundle::contents(&live_chat(&runtime, &id)), before);
    assert_eq!(runtime.config().to_value(), config().to_value());
    assert_eq!(saved_config(&memory), config());
    runtime.flush();
    assert!(scratch::listed(&runtime, &id).is_none());
}

#[test]
fn a_character_selection_saves_its_greetings_to_the_transcript() {
    let (memory, runtime) = seeded(&config_value());
    let values = map(json!({"description": "Cat.", "greetings": ["Hi, {{user}}.", "Back?"]}));
    runtime.save_library_object(Kind::Character, None, "Nyx", &values).unwrap();
    let id = runtime.create_chat(false);
    runtime.update_chat_settings(&id, &select("Nyx")).unwrap();
    let bundle = memory.store(&scratch::saved(&runtime, &id)).open().unwrap();
    assert_eq!(bundle.turns.len(), 1, "the greetings' turn");
    assert_eq!(bundle.turns, *live_chat(&runtime, &id).turns);
    assert_eq!(contents(&bundle.turns[0]), ["Hi, User.", "Back?"]);
}

#[test]
fn saving_a_preset_writes_the_overrides_into_it() {
    let (memory, runtime) = seeded(&config_value());
    let id = runtime.create_chat(false);
    let patch = settings_patch!(system_prompt_preset: set("Neutral"), system_prompt: set("Be terse."));
    runtime.update_chat_settings(&id, &patch).unwrap();
    runtime.save_preset(&id, Kind::SystemPrompt).unwrap();
    let saved = saved_config(&memory);
    let neutral = saved.system_prompts.iter().find(|prompt| prompt.name == "Neutral").unwrap();
    assert_eq!(neutral.content, "Be terse.");
    assert_eq!(runtime.config().to_value(), saved.to_value());
    assert!(live_chat(&runtime, &id).state.overrides(Kind::SystemPrompt).unwrap().is_empty());
    assert!(saved_state(&memory, &runtime, &id).overrides(Kind::SystemPrompt).unwrap().is_empty());
}

#[test]
fn saving_a_preset_is_refused_without_a_provider_a_selection_or_overrides() {
    let (_, runtime) = seeded(&config_value());
    let id = runtime.create_chat(false);
    let error = runtime.save_preset(&id, Kind::Connection).unwrap_err();
    assert!(matches!(chat_error(error), chat::Error::NoProvider));
    let patch = settings_patch!(connection_preset: set("Local"));
    runtime.update_chat_settings(&id, &patch).unwrap();
    let error = runtime.save_preset(&id, Kind::TextCompletions).unwrap_err();
    assert!(matches!(chat_error(error), chat::Error::NoSelection { kind: Kind::TextCompletions }));
    let error = runtime.save_preset(&id, Kind::ContextTemplate).unwrap_err();
    assert!(matches!(chat_error(error), chat::Error::NoOverrides { kind: Kind::ContextTemplate }));
}

fn saved_as_mine(runtime: &Runtime) -> String {
    let id = runtime.create_chat(false);
    let patch = settings_patch!(
        connection_provider: Patch::Set(koboldcpp::KEY), connection_overrides: map(json!({"port": 6000})),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    runtime.save_preset_as(&id, Kind::Connection, "Mine").unwrap();
    id
}

#[test]
fn saving_a_preset_as_a_new_item_writes_the_chats_settings_into_it() {
    let (memory, runtime) = seeded(&config_value());
    saved_as_mine(&runtime);
    let saved = saved_config(&memory);
    let mine = saved.connection_presets.iter().find(|preset| preset.name == "Mine").unwrap();
    assert_eq!((mine.provider, mine.protocol, mine.port), (koboldcpp::KEY, Protocol::TextCompletions, Some(6000)));
}

#[test]
fn saving_a_preset_as_a_new_item_selects_it() {
    let (_, runtime) = seeded(&config_value());
    let chat = live_chat(&runtime, &saved_as_mine(&runtime));
    assert_eq!(chat.state.selection(Kind::Connection), Some("Mine"));
    assert!(chat.state.overrides(Kind::Connection).unwrap().is_empty());
}

#[test]
fn saving_a_preset_as_a_name_taken_or_blank_is_refused() {
    let (_, runtime) = seeded(&config_value());
    let id = saved_as_mine(&runtime);
    for (name, expected) in [("Local", "Name already exists."), (" ", "Name is required.")] {
        let error = runtime.save_preset_as(&id, Kind::Connection, name).unwrap_err();
        assert_eq!(error.to_string(), expected);
    }
}

#[test]
fn a_temporary_chat_changes_settings_without_saving() {
    let (memory, runtime) = seeded(&config_value());
    let id = runtime.create_chat(true);
    let patch = settings_patch!(global_banned_tokens: Some(vec!["ban".to_owned()]), persona: Some("Ada".to_owned()));
    runtime.update_chat_settings(&id, &patch).unwrap();
    assert_eq!(saved_config(&memory).sampler_globals.banned_tokens, ["ban"]);
    assert_eq!(live_chat(&runtime, &id).state.selection(Kind::Persona), Some("Ada"));
    assert_eq!(runtime.flush(), Vec::<String>::new());
    assert!(scratch::listed(&runtime, &id).is_none());
}

#[test]
fn library_objects_are_created_or_renamed_and_updated() {
    let (memory, runtime) = seeded(&config_value());
    let name = runtime
        .save_library_object(
            Kind::Character,
            None,
            "Nyx",
            &map(json!({"description": "Cat.", "display_name": "Night"})),
        )
        .unwrap();
    assert_eq!(name, "Nyx");
    let name = runtime
        .save_library_object(Kind::Character, Some("Nyx"), "Nyx 2", &map(json!({"example_messages": ["Sly."]})))
        .unwrap();
    assert_eq!(name, "Nyx 2");
    let saved = saved_config(&memory);
    let nyx = saved.characters.iter().find(|character| character.name == "Nyx 2").unwrap();
    let read = (nyx.description.as_str(), nyx.display_name.as_str(), nyx.example_messages.as_slice());
    assert_eq!(read, ("Cat.", "Night", &["Sly.".to_owned()][..]));
}

#[test]
fn a_built_in_item_can_be_edited_but_not_renamed() {
    let mut config = config();
    let before = config.clone();
    let name = builtin::DEFAULT_PERSONA;
    let renamed = config.rename_item(Kind::Persona, name, "Renamed");
    assert!(matches!(renamed, Err(config::Error::RenameBuiltin { kind: Kind::Persona, .. })));
    assert_eq!(config.rename_item(Kind::Persona, name, &format!(" {name} ")).unwrap(), name);
    assert_eq!(config, before);
    config.update_item(Kind::Persona, "User", &map(json!({"description": "Me."}))).unwrap();
    assert_eq!(config.current_fields(Kind::Persona, Some("User")).unwrap()["description"], json!("Me."));
    config.create_item(Kind::Persona, Some("User"), "Copy", &Map::new()).unwrap();
    assert!(config.item_exists(Kind::Persona, "Copy"));
}

#[test]
fn every_new_chat_starts_with_the_default_settings() {
    let (memory, runtime) = seeded(&config_value());
    let before = runtime.create_chat(false);
    let patch = settings_patch!(
        connection_preset: set("Local"), sampler_preset: set("Precise"),
        sampler_overrides: map(json!({"top_k": 10})), system_prompt_preset: set("Neutral"),
        persona: Some("Ada".to_owned()), character: Some("Aria".to_owned()),
    );
    runtime.update_defaults(&patch).unwrap();
    let defaults = runtime.config().defaults;
    let id = runtime.create_chat(false);
    let chat = live_chat(&runtime, &id);
    assert_eq!(chat.state, defaults);
    assert!(chat.turns.is_empty());
    let temporary = runtime.create_chat(true);
    assert_eq!(live_chat(&runtime, &temporary).state, defaults);
    assert_eq!(live_chat(&runtime, &before).state, Chat::new(None).state);
    runtime.close_chat(&id).unwrap();
    assert_eq!(saved_state(&memory, &runtime, &id), defaults);
}

#[test]
fn every_new_chat_opens_with_the_default_character_s_greeting() {
    let (_, runtime) = seeded(&config_value());
    let values = map(json!({"description": "Cat.", "greetings": ["Hi, {{user}}.", "Back?"]}));
    runtime.save_library_object(Kind::Character, None, "Nyx", &values).unwrap();
    let patch = SettingsPatch { persona: Some("Ada".to_owned()), ..select("Nyx") };
    runtime.update_defaults(&patch).unwrap();
    let id = runtime.create_chat(false);
    let temporary = runtime.create_chat(true);
    for id in [&id, &temporary] {
        let chat = live_chat(&runtime, id);
        assert_eq!(chat.turns.len(), 1);
        assert_eq!(contents(&chat.turns[0]), ["Hi, Ada.", "Back?"]);
    }
}

#[test]
fn a_changed_default_reaches_no_existing_chat() {
    let (memory, runtime) = seeded(&config_value());
    let open_id = runtime.create_chat(false);
    let closed_id = runtime.create_chat(false);
    runtime.close_chat(&closed_id).unwrap();
    let temporary = runtime.create_chat(true);
    let patch = settings_patch!(persona: Some("Ada".to_owned()), context_template: set("Story"));
    runtime.update_defaults(&patch).unwrap();
    let fresh = Chat::new(None).state;
    assert_eq!(live_chat(&runtime, &open_id).state, fresh);
    assert_eq!(live_chat(&runtime, &temporary).state, fresh);
    assert_eq!(saved_state(&memory, &runtime, &closed_id), fresh);
    assert_eq!(runtime.open_chat(&closed_id).unwrap().state, fresh);
    assert_eq!(runtime.config().defaults.selection(Kind::Persona), Some("Ada"));
}

#[test]
fn a_patch_on_the_defaults_is_saved_and_kept() {
    let (memory, runtime) = seeded(&config_value());
    runtime.update_defaults(&settings_patch!(character: Some("Aria".to_owned()))).unwrap();
    assert_eq!(runtime.config().to_value(), saved_config(&memory).to_value());
}

#[test]
fn a_patch_on_the_defaults_that_fails_keeps_nothing() {
    let (memory, runtime) = seeded(&config_value());
    let patch = settings_patch!(
        global_banned_tokens: Some(vec!["ban".to_owned()]), persona: Some("Ada".to_owned()),
        character: Some("Nobody".to_owned()),
    );
    assert!(runtime.update_defaults(&patch).is_err());
    assert_eq!(runtime.config().to_value(), config().to_value());
    assert_eq!(saved_config(&memory), config());
}

#[test]
fn a_sampler_override_on_defaults_without_a_provider_is_refused_and_kept_out() {
    let (_, runtime) = seeded(&config_value());
    let patch = settings_patch!(sampler_overrides: map(json!({"temperature": 0.25})));
    let error = runtime.update_defaults(&patch).unwrap_err();
    assert!(matches!(chat_error(error), chat::Error::NoProvider));
    assert_eq!(runtime.config().to_value(), config().to_value());
}

#[test]
fn a_defaults_patch_whose_config_cannot_be_written_keeps_nothing() {
    let (memory, runtime) = seeded(&config_value());
    memory.fail(Name::Config, Some("blocked"));
    let patch = settings_patch!(persona: Some("Ada".to_owned()));
    let error = runtime.update_defaults(&patch).unwrap_err();
    assert!(matches!(error, runtime::Error::Config(_)), "{error}");
    assert_eq!(runtime.config().to_value(), config().to_value());
    memory.fail(Name::Config, None);
    assert_eq!(saved_config(&memory), config());
}

#[test]
fn a_preset_saved_from_the_defaults_takes_their_overrides() {
    let (memory, runtime) = seeded(&config_value());
    let patch = settings_patch!(system_prompt_preset: set("Neutral"), system_prompt: set("Be terse."));
    runtime.update_defaults(&patch).unwrap();
    runtime.save_default_preset(Kind::SystemPrompt).unwrap();
    let saved = saved_config(&memory);
    assert_eq!(runtime.config().to_value(), saved.to_value());
    let neutral = (saved.system_prompts.iter()).find(|prompt| prompt.name == "Neutral").unwrap();
    assert_eq!(neutral.content, "Be terse.");
    assert!(saved.defaults.overrides(Kind::SystemPrompt).unwrap().is_empty());
}

#[test]
fn a_preset_saved_from_the_defaults_as_a_new_item_copies_the_selected_one_and_is_selected() {
    let (memory, runtime) = seeded(&config_value());
    let template = |config: &config::Config, name: &str| {
        let found = (config.context_templates.iter()).find(|template| template.name == name).cloned();
        found.map(|template| config::ContextTemplate { name: String::new(), ..template })
    };
    let selected = runtime.config().defaults.selection(Kind::ContextTemplate).unwrap().to_owned();
    runtime.save_default_preset_as(Kind::ContextTemplate, "Copy").unwrap();
    let saved = saved_config(&memory);
    assert_eq!(runtime.config().to_value(), saved.to_value());
    assert_eq!(template(&saved, "Copy"), template(&saved, &selected), "a template is copied as it is");
    assert_eq!(saved.defaults.selection(Kind::ContextTemplate), Some("Copy"));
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
    memory: Memory,
    runtime: Runtime,
    temporary: String,
    saved: String,
    unsaved: String,
}

fn sites() -> Sites {
    let mut value = config_value();
    value["defaults"] = json!({
        "connection": {"preset": "Local"},
        "chat_completions": {"preset": "Creative", "overrides": {"temperature": 0.7}},
        "text_completions": {"preset": "Precise", "overrides": {"top_k": 10}},
        "system_prompt": {"preset": "Neutral", "overrides": {"content": "Be terse."}},
        "context_template": {"preset": "Story"}, "instruct_template": {"preset": "Plain"},
        "persona": {"preset": "Ada", "overrides": {"description": "Tired."}},
        "character": {"preset": "Aria", "overrides": {"description": "Tea."}}, "lore": {"books": ["World", "Kingdoms"]}
    });
    chat_sites(seeded(&value))
}

fn chat_sites((memory, runtime): (Memory, Runtime)) -> Sites {
    let saved = runtime.create_chat(false);
    runtime.rename_chat(&saved, "Saved").unwrap();
    let unsaved = runtime.create_chat(false);
    let temporary = runtime.create_chat(true);
    runtime.flush();
    Sites { memory, runtime, temporary, saved, unsaved }
}

impl Sites {
    fn states(&self) -> Vec<(&'static str, chat::State)> {
        let (memory, runtime) = (&self.memory, &self.runtime);
        runtime.flush();
        vec![
            ("defaults", runtime.config().defaults),
            ("saved defaults", saved_config(memory).defaults),
            ("temporary chat", live_chat(runtime, &self.temporary).state),
            ("open saved chat", live_chat(runtime, &self.saved).state),
            ("saved chat's file", saved_state(memory, runtime, &self.saved)),
            ("open unsaved chat", live_chat(runtime, &self.unsaved).state),
        ]
    }

    fn assert_every_site(&self, kind: Kind, expected: &chat::State) {
        for (site, state) in self.states() {
            assert_eq!(&state, expected, "{kind:?} at the {site}");
        }
        assert!(scratch::listed(&self.runtime, &self.unsaved).is_none(), "{kind:?} saved the unsaved chat");
        let listed = scratch::listed(&self.runtime, &self.saved).unwrap();
        for meta in [self.memory.store(&listed.name).open().unwrap().meta, listed.meta] {
            let summary = (Some(meta.persona.as_str()), Some(meta.character.as_str()));
            assert_eq!(summary, (expected.selection(Kind::Persona), expected.selection(Kind::Character)));
        }
    }
}

fn renamed(kind: Kind, name: &str) {
    let sites = sites();
    let runtime = &sites.runtime;
    let mut expected = runtime.config().defaults;
    runtime.rename_preset(kind, name, &format!("{name} 2")).unwrap();
    expected.select(kind, Some(format!("{name} 2")));
    sites.assert_every_site(kind, &expected);
}

fn deleted(kind: Kind, name: &str) {
    let sites = sites();
    let runtime = &sites.runtime;
    let mut expected = runtime.config().defaults;
    runtime.delete_preset(kind, name).unwrap();
    expected.select(kind, kind.default_name().map(str::to_owned));
    if kind != Kind::Connection {
        expected.clear_overrides(kind);
    }
    sites.assert_every_site(kind, &expected);
}

scenarios! { a_rename_follows_every_reference_to_the_preset:
    of_a_connection => renamed(Kind::Connection, "Local");
    of_chat_completions_samplers => renamed(Kind::ChatCompletions, "Creative");
    of_text_completions_samplers => renamed(Kind::TextCompletions, "Precise");
    of_a_system_prompt => renamed(Kind::SystemPrompt, "Neutral");
    of_a_context_template => renamed(Kind::ContextTemplate, "Story");
    of_an_instruct_template => renamed(Kind::InstructTemplate, "Plain");
    of_a_persona => renamed(Kind::Persona, "Ada");
    of_a_character => renamed(Kind::Character, "Aria");
}

scenarios! { a_delete_resolves_every_reference_to_the_preset:
    of_a_connection => deleted(Kind::Connection, "Local");
    of_chat_completions_samplers => deleted(Kind::ChatCompletions, "Creative");
    of_text_completions_samplers => deleted(Kind::TextCompletions, "Precise");
    of_a_system_prompt => deleted(Kind::SystemPrompt, "Neutral");
    of_a_context_template => deleted(Kind::ContextTemplate, "Story");
    of_an_instruct_template => deleted(Kind::InstructTemplate, "Plain");
    of_a_persona => deleted(Kind::Persona, "Ada");
    of_a_character => deleted(Kind::Character, "Aria");
}

#[test]
fn a_book_rename_and_delete_reach_every_chat_list_naming_it() {
    let sites = sites();
    let runtime = &sites.runtime;
    let closed = runtime.create_chat(false);
    runtime.close_chat(&closed).unwrap();
    scratch::saved(runtime, &closed);
    let mut expected = runtime.config().defaults;
    assert_eq!(expected.lore.books, ["World", "Kingdoms"]);
    runtime.rename_preset(Kind::LoreBook, "World", "Realm").unwrap();
    expected.lore.books = vec!["Realm".to_owned(), "Kingdoms".to_owned()];
    sites.assert_every_site(Kind::LoreBook, &expected);
    runtime.delete_preset(Kind::LoreBook, "Kingdoms").unwrap();
    expected.lore.books = vec!["Realm".to_owned()];
    sites.assert_every_site(Kind::LoreBook, &expected);
    let normalized = runtime.open_chat(&closed).unwrap().state;
    assert!(normalized.lore.books.is_empty(), "a chat on disk drops the books no longer in the library as it opens");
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
    let sites = sites();
    let runtime = &sites.runtime;
    let patch = settings_patch!(connection_overrides: map(json!({"provider": "openrouter"})));
    runtime.update_chat_settings(&sites.saved, &patch).unwrap();
    runtime.delete_preset(Kind::Connection, "Local").unwrap();
    let connection = live_chat(runtime, &sites.saved).state.selections[&Kind::Connection].clone();
    assert_eq!(connection.preset, None);
    assert_eq!(connection.overrides, map(json!({"provider": "openrouter", "protocol": "chat_completions"})));
    assert_eq!(saved_state(&sites.memory, &sites.runtime, &sites.saved).selections[&Kind::Connection], connection);
}

fn tuned() -> Sites {
    let sites = sites();
    let tune = |chat: &mut Chat| {
        *chat.state.overrides_mut(Kind::ChatCompletions).unwrap() = map(json!({"temperature": 0.5}));
    };
    for id in [&sites.saved, &sites.unsaved] {
        sites.runtime.with_chat(id, tune).unwrap();
    }
    sites
}

#[test]
fn an_open_chat_is_written_from_memory_when_a_preset_it_names_is_renamed() {
    let sites = tuned();
    sites.runtime.rename_preset(Kind::Persona, "Ada", "Augusta").unwrap();
    let state = live_chat(&sites.runtime, &sites.saved).state;
    assert_eq!(state.selection(Kind::Persona), Some("Augusta"));
    assert_eq!(saved_state(&sites.memory, &sites.runtime, &sites.saved), state);
}

#[test]
fn an_open_chat_is_written_from_memory_with_its_overrides_when_a_preset_it_names_is_deleted() {
    let sites = tuned();
    sites.runtime.delete_preset(Kind::Character, "Aria").unwrap();
    let state = live_chat(&sites.runtime, &sites.saved).state;
    assert_eq!(state.selection(Kind::Character), Some(builtin::DEFAULT_CHARACTER));
    assert_eq!(*state.overrides(Kind::ChatCompletions).unwrap(), map(json!({"temperature": 0.5})));
    assert_eq!(saved_state(&sites.memory, &sites.runtime, &sites.saved), state);
}

#[test]
fn an_unsaved_or_temporary_chat_is_changed_in_memory_alone_when_a_preset_it_names_is_deleted() {
    let sites = tuned();
    sites.runtime.delete_preset(Kind::Character, "Aria").unwrap();
    let unsaved = live_chat(&sites.runtime, &sites.unsaved).state;
    assert_eq!(unsaved.selection(Kind::Character), Some(builtin::DEFAULT_CHARACTER));
    for id in [&sites.unsaved, &sites.temporary] {
        assert!(scratch::listed(&sites.runtime, id).is_none(), "never written, it is changed in memory alone");
    }
}

#[test]
fn a_rename_to_the_same_name_touches_nothing() {
    let sites = sites();
    let runtime = &sites.runtime;
    let before = sites.states();
    let read = || sites.memory.stamp(Name::Chat(&scratch::listed(runtime, &sites.saved).unwrap().name));
    let files = read();
    for (kind, name) in PRESETS {
        let saved = runtime.rename_preset(kind, name, &format!(" {name} ")).unwrap();
        assert_eq!(saved, name);
    }
    assert!(runtime.saving().is_empty());
    assert_eq!(sites.states(), before);
    assert!(scratch::listed(runtime, &sites.unsaved).is_none());
    assert!(read() == files, "no file is written");
}

fn account_sites() -> (Sites, String) {
    let mut value = config_value();
    value["connection_presets"] = json!([
        {"name": "Local", "provider": "koboldcpp", "protocol": "text_completions", "account": "Personal"},
        {"name": "Router", "provider": "openrouter", "protocol": "chat_completions", "account": "Personal"},
        {"name": "Router B", "provider": "openrouter", "protocol": "chat_completions", "account": "Personal"}
    ]);
    value["defaults"] = json!({"connection": {"preset": "Router", "overrides": {"account": "Work"}}});
    let (memory, runtime) = seeded(&value);
    runtime.set_credential(openrouter::KEY, "Personal", api_key("personal")).unwrap();
    runtime.set_credential(openrouter::KEY, "Work", api_key("work")).unwrap();
    runtime.set_credential(koboldcpp::KEY, "Personal", api_key("local")).unwrap();
    let local = runtime.create_chat(false);
    let patch = settings_patch!(connection_preset: set("Local"));
    runtime.update_chat_settings(&local, &patch).unwrap();
    let patch = settings_patch!(connection_overrides: map(json!({"account": "Work"})));
    runtime.update_chat_settings(&local, &patch).unwrap();
    (chat_sites((memory, runtime)), local)
}

fn preset_accounts(config: &Config) -> Vec<(String, Option<String>)> {
    (config.connection_presets.iter()).map(|preset| (preset.name.clone(), preset.account.clone())).collect()
}

fn named_accounts(names: [(&str, Option<&str>); 3]) -> Vec<(String, Option<String>)> {
    (names.into_iter()).map(|(preset, account)| (preset.to_owned(), account.map(str::to_owned))).collect()
}

fn assert_local_untouched(sites: &Sites, local: &str) {
    let expected = map(json!({"account": "Work"}));
    let connection = live_chat(&sites.runtime, local).state.selections[&Kind::Connection].clone();
    assert_eq!(connection.overrides, expected);
    assert_eq!(*saved_state(&sites.memory, &sites.runtime, local).overrides(Kind::Connection).unwrap(), expected);
}

#[test]
fn an_account_rename_follows_every_reference_to_it() {
    let (sites, local) = account_sites();
    let runtime = &sites.runtime;
    let mut expected = runtime.config().defaults;
    runtime.rename_account(openrouter::KEY, "Work", "Office Two").unwrap();
    expected.overrides_mut(Kind::Connection).unwrap().insert("account".to_owned(), json!("Office Two"));
    sites.assert_every_site(Kind::Connection, &expected);
    assert_local_untouched(&sites, &local);
}

#[test]
fn an_account_rename_renames_it_in_the_presets_of_its_provider_alone() {
    let (sites, _) = account_sites();
    sites.runtime.rename_account(openrouter::KEY, "Personal", "Home").unwrap();
    let presets = named_accounts([("Local", Some("Personal")), ("Router", Some("Home")), ("Router B", Some("Home"))]);
    for config in [sites.runtime.config(), saved_config(&sites.memory)] {
        assert_eq!(preset_accounts(&config), presets);
    }
}

#[test]
fn an_account_delete_leaves_every_reference_to_it_naming_none() {
    let (sites, local) = account_sites();
    let runtime = &sites.runtime;
    let mut expected = runtime.config().defaults;
    runtime.remove_account(openrouter::KEY, "Work").unwrap();
    expected.overrides_mut(Kind::Connection).unwrap().insert("account".to_owned(), Value::Null);
    sites.assert_every_site(Kind::Connection, &expected);
    assert_local_untouched(&sites, &local);
}

#[test]
fn an_account_delete_leaves_the_presets_of_its_provider_naming_none() {
    let (sites, _) = account_sites();
    sites.runtime.remove_account(openrouter::KEY, "Personal").unwrap();
    let presets = named_accounts([("Local", Some("Personal")), ("Router", None), ("Router B", None)]);
    for config in [sites.runtime.config(), saved_config(&sites.memory)] {
        assert_eq!(preset_accounts(&config), presets);
    }
}

#[test]
fn a_chat_that_opens_naming_an_account_its_provider_lacks_names_none() {
    let (sites, _) = account_sites();
    let runtime = &sites.runtime;
    let closed = runtime.create_chat(false);
    runtime.close_chat(&closed).unwrap();
    scratch::saved(runtime, &closed);
    runtime.rename_account(openrouter::KEY, "Work", "Office").unwrap();
    let opened = runtime.open_chat(&closed).unwrap().state;
    let setting = opened.setting(&runtime.config(), Kind::Connection, "account").unwrap();
    assert_eq!((setting.value, setting.base), (Value::Null, json!("Personal")), "not the renamed Office");
    assert_eq!(saved_state(&sites.memory, runtime, &closed), opened);
}

#[test]
fn a_preset_whose_provider_changes_names_no_account() {
    let (sites, _) = account_sites();
    let runtime = &sites.runtime;
    let values = map(json!({"provider": "koboldcpp", "protocol": "text_completions"}));
    runtime.save_library_object(Kind::Connection, Some("Router B"), "Router B", &values).unwrap();
    let values = map(json!({"model": "m/two"}));
    runtime.save_library_object(Kind::Connection, Some("Router"), "Router", &values).unwrap();
    assert_eq!(
        preset_accounts(&runtime.config()),
        named_accounts([("Local", Some("Personal")), ("Router", Some("Personal")), ("Router B", None),])
    );
}

fn provider_switched(runtime: &Runtime) -> String {
    let chat = runtime.create_chat(false);
    let patch = settings_patch!(connection_overrides: map(json!({"account": "Work"})));
    runtime.update_chat_settings(&chat, &patch).unwrap();
    let patch = settings_patch!(connection_overrides: map(json!({"provider": "koboldcpp"})));
    runtime.update_chat_settings(&chat, &patch).unwrap();
    chat
}

#[test]
fn a_chat_whose_provider_changes_names_no_account_in_the_accounts_place() {
    let (sites, _) = account_sites();
    let chat = provider_switched(&sites.runtime);
    let overrides = live_chat(&sites.runtime, &chat).state.overrides(Kind::Connection).cloned().unwrap();
    assert_eq!(overrides.get("account"), Some(&Value::Null), "the preset's Personal is OpenRouter's");
    assert_eq!(overrides.keys().collect::<Vec<_>>(), ["account", "provider", "protocol"], "in its place");
    assert_eq!(sites.runtime.chat_settings(&chat).unwrap().connection_account(), None);
}

#[test]
fn a_chat_switched_back_to_the_presets_provider_takes_its_account_again() {
    let (sites, _) = account_sites();
    let chat = provider_switched(&sites.runtime);
    let patch = settings_patch!(connection_overrides: map(json!({"provider": "openrouter"})));
    sites.runtime.update_chat_settings(&chat, &patch).unwrap();
    let overrides = live_chat(&sites.runtime, &chat).state.overrides(Kind::Connection).cloned().unwrap();
    assert!(!overrides.contains_key("account"), "{overrides:?}");
    assert_eq!(sites.runtime.chat_settings(&chat).unwrap().connection_account(), Some("Personal"));
}
