use ashyo::chat::{Bundle, HumanMessage, Message, Meta, ModelMessage, Role, Spot, State, Turn};
use ashyo::config::{Kind, Protocol, ProviderKey};
use ashyo::context::hash_context_content;
use ashyo::provider::{koboldcpp, openrouter};
use ashyo::runtime::{Branching, Error, Paths, Runtime};
use ashyo::settings_patch;
use ashyo::view::{
    ConnectionField, ConnectionPresetOption, Control, CredentialRow, EntryAction, Group, ItemValue, LabeledOption,
    LibraryConnection, LibraryField, LibraryFields, LibraryItem, LibrarySamplers, ListEntry, ModelView, NEW_ENTRY,
    NEW_EXAMPLE, NamedOption, Number, ParticipantOption, SamplerField, SystemPromptOption, TurnView, appearance_fields,
    display, library_kinds, lore_entry_fields,
};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::bundle;
use crate::json;
use crate::scratch;

use bundle::{participants_state, ts, uuid, write};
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
fn every_control_displays_a_value_as_its_one_text() {
    use Control::*;
    let names = [LabeledOption { value: "always", label: "Always" }];
    let order = ["Top K", "Top A", "Temperature"];
    let rows = json!([{"section": "persona", "enabled": true}, {"section": "character", "enabled": false}]);
    let cases: [(Control, Value, &str); 28] = [
        (Enum, json!("always"), "Always"),
        (Enum, json!("never"), "never"),
        (Boolean, json!(false), "[ ]"),
        (Boolean, json!(true), "[x]"),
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
        (Text, json!("\n\"User\":\n"), "↵\"User\":↵"),
        (Text, json!(""), "None"),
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
fn each_list_entry_hands_its_text_flag_title_and_actions() {
    use EntryAction::{Delete, EditPrefix, EditText, MoveDown, MoveUp};
    let entry =
        |index, enabled: Option<bool>, (text, title): (&str, &str), locked, actions: &[EntryAction]| ListEntry {
            index,
            checkbox: enabled.map_or("", |enabled| if enabled { "[x]" } else { "[ ]" }).to_owned(),
            text: text.to_owned(),
            title: title.to_owned(),
            locked,
            actions: actions.to_vec(),
        };
    let (_, runtime) = runtime("checkbox-lists");
    let item = fields_item(&runtime, Kind::ContextTemplate, Some("Story"));
    let rows = find(&item.fields, "rows");
    assert_eq!((rows.control, rows.value.display.as_str()), (Control::CheckboxList, "1 of 1 enabled"));
    assert_eq!(rows.value.value, json!([{"section": "character", "prefix": "C: ", "enabled": true}]));
    let character = entry(Some(0), Some(true), ("Character · C: ", "Character prefix"), false, &[EditPrefix]);
    assert_eq!(rows.value.entries, [character]);
    let lore_off = json!({"rows": [{"section": "lore_early", "enabled": false}, {"section": "persona"}]});
    runtime.save_library_object(Kind::ContextTemplate, Some("Story"), "Story", &map(lore_off)).unwrap();
    let rows = find(&fields_item(&runtime, Kind::ContextTemplate, Some("Story")).fields, "rows").clone();
    let checkboxes: Vec<&str> = rows.value.entries.iter().map(|entry| entry.checkbox.as_str()).collect();
    assert_eq!((rows.value.display.as_str(), checkboxes), ("2 of 2 enabled", vec!["[x]", "[x]"]), "a Lore row is on");
    let shipped = fields_item(&runtime, Kind::ContextTemplate, None);
    let rows = &find(&shipped.fields, "rows").value.entries;
    assert_eq!(rows.len(), 6);
    let system = ("System prompt", "System prompt prefix");
    assert_eq!(rows[0], entry(Some(0), Some(true), system, false, &[MoveDown, EditPrefix]));
    let lore = ("Lore (early)", "Lore (early) prefix");
    assert_eq!(rows[1], entry(Some(1), Some(true), lore, true, &[MoveUp, MoveDown, EditPrefix]));
    assert_eq!(rows[5].actions, [MoveUp, EditPrefix]);

    let examples = json!({"example_messages": ["A: One.\nB: Two.", "Three."]});
    runtime.save_library_object(Kind::Character, Some("Aria"), "Aria", examples.as_object().unwrap()).unwrap();
    let item = fields_item(&runtime, Kind::Character, Some("Aria"));
    let greetings = find(&item.fields, "greetings");
    assert_eq!((greetings.control, greetings.value.display.as_str()), (Control::CheckboxList, "1 of 2 enabled"));
    assert_eq!(greetings.value.value, json!([{"text": "Hi.", "enabled": true}, {"text": "Hello.", "enabled": false}]));
    assert_eq!(
        greetings.value.entries,
        [
            entry(Some(0), Some(true), ("Hi.", "Greeting 1"), false, &[EditText, Delete]),
            entry(Some(1), Some(false), ("Hello.", "Greeting 2"), false, &[EditText, Delete]),
            entry(None, Some(false), ("", "Greeting 3"), false, &[]),
        ]
    );
    let examples = find(&item.fields, "example_messages");
    assert_eq!((examples.control, examples.value.display.as_str()), (Control::TextList, "2 entries"));
    assert_eq!(examples.value.value, json!(["A: One.\nB: Two.", "Three."]), "each example whole");
    assert_eq!(
        examples.value.entries,
        [
            entry(Some(0), None, ("A: One.\nB: Two.", "Example 1"), false, &[EditText, Delete]),
            entry(Some(1), None, ("Three.", "Example 2"), false, &[EditText, Delete]),
            entry(None, None, (NEW_EXAMPLE, "Example 3"), false, &[]),
        ],
        "no checkbox, as examples have no flag"
    );
}

#[test]
fn a_lore_book_lists_its_entries_and_an_entry_its_fields_by_their_card_names() {
    use EntryAction::{Delete, Edit, MoveDown, MoveUp};
    let (_, runtime) = runtime("lore-book");
    let entries = json!([{"comment": "The mill", "keys": ["mill"]}, {"keys": ["road", "/x,y/"], "enabled": false}]);
    runtime.save_library_object(Kind::LoreBook, None, "World", &map(json!({"entries": entries}))).unwrap();
    let book = fields_item(&runtime, Kind::LoreBook, Some("World"));
    assert_eq!(keys(&book.fields), ["scan_depth", "entries"]);
    let depth = find(&book.fields, "scan_depth");
    assert_eq!(
        (depth.label, depth.control, depth.min, depth.value.display.as_str()),
        ("Scan depth", Control::Number, Some(Number::Integer(0)), "2")
    );
    let list = find(&book.fields, "entries");
    assert_eq!((list.label, list.value.display.as_str()), ("Entries", "1 of 2 enabled"));
    let rows: Vec<(Option<usize>, &str, &str, &[EntryAction])> = (list.value.entries.iter())
        .map(|entry| (entry.index, entry.checkbox.as_str(), entry.text.as_str(), entry.actions.as_slice()))
        .collect();
    let first: &[EntryAction] = &[Edit, MoveDown, Delete];
    let last: &[EntryAction] = &[Edit, MoveUp, Delete];
    assert_eq!(
        rows,
        [(Some(0), "[x]", "The mill", first), (Some(1), "[ ]", "road, /x,y/", last), (None, "", NEW_ENTRY, &[][..])],
        "the comment, or the keys when there is none"
    );
    let entry = lore_entry_fields(&list.value.value[1]);
    let labels: Vec<(&str, Control)> = entry.iter().map(|field| (field.label, field.control)).collect();
    assert_eq!(
        labels,
        [
            ("Comment", Control::Text),
            ("Keys", Control::Keys),
            ("Secondary keys", Control::Keys),
            ("Selective", Control::Boolean),
            ("Constant", Control::Boolean),
            ("Case-sensitive", Control::Boolean),
            ("Enabled", Control::Boolean),
            ("Insertion order", Control::Number),
            ("Priority", Control::Number),
            ("Position", Control::Enum),
            ("Content", Control::TextArea),
        ]
    );
    let shown: Vec<&str> = entry.iter().map(|field| field.value.display.as_str()).collect();
    assert_eq!(
        shown,
        ["None", "road, /x,y/", "None", "[ ]", "[ ]", "[ ]", "[ ]", "100", "None", "Before character", "None"]
    );
    let options: Vec<&str> = find(&entry, "position").options.iter().map(|option| option.label).collect();
    assert_eq!(options, ["Before character", "After character"]);
}

#[test]
fn the_library_kinds_name_their_items() {
    let kinds: Vec<(Kind, &str, &str)> =
        library_kinds().iter().map(|kind| (kind.key, kind.label, kind.singular)).collect();
    assert_eq!(
        kinds,
        [
            (Kind::Connection, "Connection presets", "Connection preset"),
            (Kind::ChatCompletions, "Sampler presets (chat)", "Sampler preset"),
            (Kind::TextCompletions, "Sampler presets (text)", "Sampler preset"),
            (Kind::SystemPrompt, "System prompts", "System prompt"),
            (Kind::ContextTemplate, "Context templates", "Context template"),
            (Kind::InstructTemplate, "Instruct templates", "Instruct template"),
            (Kind::Persona, "Personas", "Persona"),
            (Kind::Character, "Characters", "Character"),
            (Kind::LoreBook, "Lore books", "Lore book"),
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
        "ashyo_dark",
        "ashyo_light",
    ];
    assert_eq!(
        fields,
        [
            ("color_scheme", Enum, schemes),
            (
                "chat_sort_by",
                Enum,
                vec!["display_name", "time_created", "time_modified", "turn_count", "duration", "file_size"],
            ),
            ("chat_sort_ascending", Boolean, vec![]),
            ("reading_format", Enum, vec!["full_width", "narrow", "classic", "accessible", "fast"]),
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
fn every_appearance_option_saves_as_a_ui_preference() {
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
    assert_eq!((account.label, account.control), ("Account", Control::Account));
    assert_eq!((&account.value.value, account.value.overridden), (&json!("Work"), true));
    assert_eq!((account.value.display.as_str(), account.value.inherited_display.as_str()), ("Work", "Personal"));
    assert_eq!(settings.connection_credential, Some(CredentialRow::Key { account: "Work".to_owned(), present: true }));
    let model = find(&settings.connection.connection_fields, "model");
    assert_eq!(model.control, Control::ModelPicker);
    assert_eq!(
        (&model.value.value, model.value.inherited_display.as_str(), model.value.overridden),
        (&json!("m/two"), "m/one", true)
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
    let group = |title, keys| Group { title, keys };
    assert_eq!(
        settings.samplers.sampler_groups,
        [
            group("Output", vec!["max_tokens", "seed"]),
            group(
                "Sampling",
                vec!["temperature", "min_p", "top_p", "top_k", "top_a", "typical_p", "tfs", "top_n_sigma"],
            ),
            group("XTC", vec!["xtc_threshold", "xtc_probability"]),
            group(
                "DRY",
                vec!["dry_multiplier", "dry_base", "dry_allowed_length", "dry_penalty_last_n", "dry_sequence_breakers"],
            ),
            group("Filters / bans", vec!["banned_tokens", "logit_bias", "stop"]),
            group("Mirostat", vec!["mirostat_mode", "mirostat_tau", "mirostat_eta"]),
            group(
                "Repetition",
                vec!["repetition_penalty", "repetition_penalty_range", "repetition_penalty_slope", "presence_penalty"],
            ),
            group("Smoothing", vec!["smoothing_factor", "smoothing_curve"]),
            group("Adaptive", vec!["adaptive_target", "adaptive_decay"]),
            group("Dynamic temperature", vec!["dynamic_temperature_range", "dynamic_temperature_exponent"]),
            group("EOS token", vec!["ban_eos_token", "ignore_eos_token"]),
            group("Grammar", vec!["grammar_string", "grammar_retain_state"]),
            group("Sampler order", vec!["sampler_order"]),
        ]
    );
    let fields = &settings.samplers.sampler_fields;
    let temperature = find(fields, "temperature");
    assert_eq!(temperature.label, "Temperature");
    assert_eq!((temperature.control, temperature.integer, temperature.nullable), (Control::Number, false, false));
    assert_eq!(
        (temperature.min, temperature.max, temperature.step),
        (None, None, Some(Number::Real(0.01))),
        "KoboldCPP bounds no temperature"
    );
    let value = &temperature.value;
    assert_eq!((&value.value, value.default_display.as_str(), value.overridden), (&json!(0.7), "1.0", true));
    let order = find(fields, "sampler_order");
    assert_eq!((order.label.as_str(), order.control), ("Sampler order", Control::Orderable));
    assert_eq!(order.order, ["Top K", "Top A", "Top P", "TFS", "Typical P", "Temperature", "Repetition penalty"]);
    let value = &order.value;
    assert_eq!(
        (&value.value, value.default_display.as_str(), value.overridden),
        (
            &json!([5, 0, 1, 2, 3, 4, 6]),
            "Repetition penalty > Top K > Top A > TFS > Typical P > Top P > Temperature",
            true
        )
    );
    let banned = find(fields, "banned_tokens");
    assert_eq!((banned.label.as_str(), banned.control), ("Banned tokens/strings", Control::BannedTokens));
    let value = &banned.value;
    assert_eq!((&value.value, value.default_display.as_str(), value.overridden), (&json!([]), "None", false));
    let related: Vec<(&str, Control)> = value.related.iter().map(|related| (related.label, related.control)).collect();
    assert_eq!(related, [("Global bans", Control::BannedTokens)]);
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
    assert!(!settings.prompt_serialized);
    assert_eq!(
        (settings.context_template.as_str(), settings.instruct_template.as_str()),
        ("Default", "Raw role labels")
    );
    assert_eq!(settings.system_prompt_preset.as_deref(), Some("Neutral"));
    assert_eq!(settings.system_prompt_default, "Be brief.");
    assert_eq!(settings.system_prompt.as_deref(), Some("Be terse."));
    assert_eq!((settings.persona.as_str(), settings.character.as_str()), ("Ada", "Assistant"));
    let participant = |name: &str| ParticipantOption { name: name.to_owned() };
    assert_eq!(settings.personas, [participant("Ada"), participant("User")]);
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
    let prompt = |name: &str| SystemPromptOption { name: name.to_owned() };
    assert_eq!(settings.system_prompts, [prompt("Default"), prompt("Neutral")]);
    assert_eq!(settings.context_templates, ["Default", "Story"]);
    assert!(settings.instruct_templates.contains(&"Plain".to_owned()));
    assert_eq!(
        *find(&settings.context_template_fields, "chat_start"),
        LibraryField {
            key: "chat_start",
            label: "Chat start",
            control: Control::Text,
            text_only: true,
            chat_only: false,
            options: &[],
            min: None,
            value: ItemValue { value: json!(""), display: "None".to_owned(), entries: Vec::new(), choices: None },
        }
    );
    assert_eq!(
        find(&settings.context_template_fields, "prompt_post_processing").options[1],
        LabeledOption { value: "merge_consecutive", label: "Merge consecutive" }
    );
    assert_eq!(settings.instruct_template_fields.len(), 18);
}

#[test]
fn a_text_completions_chat_serializes_its_prompt_and_continues() {
    let (_, runtime) = runtime("text-settings");
    let id = chat(&runtime, "Local");
    let settings = runtime.chat_settings(&id).unwrap();
    assert!(settings.prompt_serialized);
    assert!(runtime.chat_status(&id).unwrap().can_continue);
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
        content: Arc::new(content.into()),
        content_tokens: Some(2),
        content_hash: Some(hash_context_content(content)),
        moved: false,
    })
}

fn model(id: &str, content: &str) -> ModelMessage {
    ModelMessage {
        id: id.to_owned(),
        role: Role::Assistant,
        participant: "Assistant".to_owned(),
        time_created: ts("2026-08-02T10:02:00.000000Z"),
        time_modified: None,
        content: Arc::new(content.into()),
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
        moved: false,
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
        shares: None,
        copy_of: None,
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
fn a_chat_view_lists_its_path_s_active_messages() {
    let [c1, t1, t2, m1, m2, m3] = ["c1", "t1", "t2", "m1", "m2", "m3"].map(uuid);
    let (paths, runtime) = runtime("chat-view");
    let turns = vec![
        turn(t1.as_str(), vec![human(m1.as_str(), "Hello.")]),
        turn(t2.as_str(), vec![Message::Model(model(m2.as_str(), "Hi.")), Message::Model(model(m3.as_str(), "Hey."))]),
    ];
    write(&paths, &bundle(c1.as_str(), turns));
    let runtime = {
        drop(runtime);
        scratch::prepare(paths)
    };
    runtime.open_chat(c1.as_str()).unwrap();
    let view = runtime.chat_view(c1.as_str()).unwrap();
    assert_eq!((view.name.as_deref(), view.temporary, view.can_continue), (Some("Tea"), false, false));
    let [first, second] = &Vec::from(view.turns)[..] else { panic!("two turns on the path") };
    assert_eq!(
        (first.id.as_str(), first.index, first.enabled, first.active_message, first.message_count),
        (t1.as_str(), 0, true, Some(0), 1)
    );
    let message = first.message.as_ref().unwrap();
    assert_eq!((message.id.as_str(), message.role, message.participant.as_str()), (m1.as_str(), Role::User, "User"));
    assert_eq!((message.content.as_str(), message.content_tokens, message.generated), ("Hello.", Some(2), false));
    assert_eq!(message.model, None);
    assert_eq!(
        (second.id.as_str(), second.index, second.active_message, second.message_count),
        (t2.as_str(), 1, Some(1), 2)
    );
    let message = second.message.as_ref().unwrap();
    assert_eq!((message.id.as_str(), message.role, message.content.as_str()), (m3.as_str(), Role::Assistant, "Hey."));
    assert_eq!((message.content_tokens, message.generated), (None, true));
    assert_eq!(
        message.model,
        Some(ModelView {
            provider: Some("KoboldCPP".to_owned()),
            model: Some("tiny".to_owned()),
            reasoning: String::new(),
            completion_tokens: Some(3),
            reasoning_tokens: Some(0),
            content_duration: 1.5,
            reasoning_duration: 0.0,
            reply_received_time: Some(ts("2026-08-02T10:02:01.500000Z")),
        })
    );
    let turn = runtime.turn_view(c1.as_str(), t1.as_str()).unwrap();
    assert_eq!(turn.index, 0);
    assert!(matches!(runtime.turn_view(c1.as_str(), "nope"), Err(Error::Chat(ashyo::chat::Error::TurnNotFound))));
}

#[test]
fn the_tree_lists_every_branch_and_the_leaf() {
    let [c1, t0, t1, t2, t3, x1, m0, m1, m2, m3, m4, m5] =
        ["c1", "t0", "t1", "t2", "t3", "x1", "m0", "m1", "m2", "m3", "m4", "m5"].map(uuid);
    let (paths, runtime) = runtime("tree-view");
    let mut empty = turn(t0.as_str(), vec![human(m0.as_str(), "unused")]);
    empty.alternates.clear();
    empty.active_message = None;
    empty.time_created = ts("2026-08-02T10:05:00.000000Z");
    let turns = vec![
        turn(t1.as_str(), vec![human(m1.as_str(), "Hello,\n\n  there.")]),
        turn(t2.as_str(), vec![Message::Model(model(m2.as_str(), "Hi.")), Message::Model(model(m3.as_str(), "Hey."))]),
        turn(t3.as_str(), vec![human(m4.as_str(), "Tell me a story.")]),
    ];
    write(&paths, &bundle(c1.as_str(), turns));
    let runtime = {
        drop(runtime);
        scratch::prepare(paths)
    };
    runtime.open_chat(c1.as_str()).unwrap();
    runtime.switch_leaf(c1.as_str(), Some(&Spot::owned(t1.as_str()))).unwrap();
    runtime
        .with_chat(c1.as_str(), |chat| {
            chat.register_turn(turn(x1.as_str(), vec![human(m5.as_str(), "Something else.")]));
            chat.register_turn(empty);
        })
        .unwrap();
    runtime.label_turn(c1.as_str(), &Spot::owned(t2.as_str()), "first reply").unwrap();
    let fork = runtime.fork_chat(c1.as_str(), &Spot::owned(x1.as_str())).unwrap();
    runtime.label_turn(&fork, &Spot::owned(x1.as_str()), "the other way").unwrap();
    type Row = (String, Option<String>, String, Option<String>);
    let rows = |id: &str| -> (Vec<Row>, Option<String>) {
        let tree = runtime.tree_view(id).unwrap();
        let id = |at: usize| tree.turns[at].id.clone();
        let turns = (tree.turns.iter())
            .map(|turn| (turn.id.clone(), turn.parent.map(id), turn.content.to_string(), turn.label.clone()))
            .collect();
        (turns, tree.leaf.map(id))
    };
    let row = |id: &str, parent: Option<&str>, content: &str, label: Option<&str>| {
        (id.to_owned(), parent.map(str::to_owned), content.to_owned(), label.map(str::to_owned))
    };
    assert_eq!(
        rows(c1.as_str()),
        (
            vec![
                row(t1.as_str(), None, "Hello,\n\n  there.", None),
                row(t2.as_str(), Some(t1.as_str()), "Hey.", Some("first reply")),
                row(t3.as_str(), Some(t2.as_str()), "Tell me a story.", None),
                row(x1.as_str(), Some(t1.as_str()), "Something else.", None),
                row(t0.as_str(), Some(x1.as_str()), "", None),
            ],
            Some(t0.as_str().to_owned())
        )
    );
    let tree = runtime.tree_view(c1.as_str()).unwrap();
    let shared = runtime.with_chat(c1.as_str(), |chat| {
        (tree.turns.iter().zip(chat.turns.iter())).all(|(view, turn)| match turn.active() {
            Some(Message::Human(message)) => Arc::ptr_eq(&view.content, &message.content),
            Some(Message::Model(message)) => Arc::ptr_eq(&view.content, &message.content),
            None => view.content.is_empty(),
        })
    });
    assert!(shared.unwrap(), "each turn's text its active message's own, not a copy");
    assert_eq!(tree.turns[0].role, Some(Role::User));
    assert_eq!(tree.turns[4].role, None, "a turn without messages");
    let bare = &tree.turns[4];
    assert_eq!(
        (bare.time_created, bare.time_modified, bare.message_count, bare.provider),
        (ts("2026-08-02T10:05:00.000000Z"), None, 0, None),
        "a turn without messages has the turn's own creation"
    );
    let reply = &tree.turns[1];
    assert_eq!(
        (&tree.names[..], reply.provider, reply.model),
        (&["KoboldCPP".to_owned(), "tiny".to_owned()][..], Some(0), Some(1)),
        "a reply's provider and model named once in the tree's table"
    );
    assert_eq!(
        rows(&fork),
        (
            vec![
                row(t1.as_str(), None, "Hello,\n\n  there.", None),
                row(x1.as_str(), Some(t1.as_str()), "Something else.", Some("the other way"))
            ],
            Some(x1.as_str().to_owned())
        )
    );
    assert!(matches!(runtime.tree_view("nope"), Err(Error::ChatNotLoaded)));
}

#[test]
fn a_cut_keeps_its_branch_in_its_place_among_its_siblings() {
    let (_, runtime) = runtime("tree-cut-order");
    let id = runtime.create_chat(None);
    let names = ["t1", "t2", "t3", "t4", "t5", "n"];
    let ids = names.map(uuid);
    let add = |name: &str| {
        let made = turn(&uuid(name), vec![human(&uuid(&format!("{name}m")), "Hi.")]);
        runtime.with_chat(&id, |chat| chat.register_turn(made)).unwrap();
    };
    names[..5].iter().for_each(|name| add(name));
    runtime.branch(&id, &Branching::Delete(vec![ids[2].clone()])).unwrap();
    let link = runtime.with_chat(&id, |chat| chat.leaf().map(str::to_owned)).unwrap();
    runtime.switch_leaf(&id, Some(&Spot::owned(&ids[1]))).unwrap();
    add(names[5]);
    runtime.switch_leaf(&id, Some(&Spot { turn: ids[3].clone(), via: link })).unwrap();
    let tree = runtime.tree_view(&id).unwrap();
    let at = |id: &str| tree.turns.iter().position(|turn| turn.id == id).unwrap();
    let shown = |at: usize| match tree.turns[at].shares {
        Some(_) => tree.shared_turns(at)[0],
        None => at,
    };
    let under: Vec<String> = (0..tree.turns.len())
        .filter(|&turn| tree.turns[turn].parent == Some(at(&ids[1])))
        .map(|turn| tree.turns[shown(turn)].id.clone())
        .collect();
    let expected = [&ids[2], &ids[3], &ids[5]].map(String::clone);
    assert_eq!(under, expected, "the cut branch before the turn sent after it");
    let once = ids.iter().all(|id| tree.turns.iter().filter(|turn| turn.id == *id).count() == 1);
    let mut shared: Vec<Vec<&str>> = (0..tree.turns.len())
        .filter(|&turn| tree.turns[turn].shares.is_some())
        .map(|link| tree.shared_turns(link).into_iter().map(|turn| tree.turns[turn].id.as_str()).collect())
        .collect();
    shared.sort();
    let mut split = [vec![ids[3].as_str()], vec![ids[4].as_str()]];
    split.sort();
    assert!(once, "each stored turn sent once, not once a branch");
    assert_eq!(shared, split, "the switch split the link, each piece naming the turn it shares");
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
    let [c1, t1, t2, m1, m2] = ["c1", "t1", "t2", "m1", "m2"].map(uuid);
    let (paths, runtime) = runtime("stale-counts");
    let mut message = model(m2.as_str(), "A reply.");
    message.completion_tokens = 7;
    message.reasoning = "Thinking.".to_owned();
    message.reasoning_tokens = 3;
    let turns =
        vec![turn(t1.as_str(), vec![human(m1.as_str(), "Hello.")]), turn(t2.as_str(), vec![Message::Model(message)])];
    write(&paths, &bundle(c1.as_str(), turns));
    drop(runtime);
    let runtime = scratch::prepare(paths);
    runtime.open_chat(c1.as_str()).unwrap();
    let tokens = || {
        let model = runtime.turn_view(c1.as_str(), t2.as_str()).unwrap().message.unwrap().model.unwrap();
        (model.completion_tokens, model.reasoning_tokens)
    };
    assert_eq!(tokens(), (Some(7), Some(3)));
    let stamp = |chat: &mut ashyo::chat::Chat| {
        let Message::Model(message) = &mut Arc::make_mut(&mut chat.turns)[1].alternates[0] else { unreachable!() };
        message.content_hash = Some(hash_context_content("A reply."));
        message.reasoning_hash = Some(hash_context_content("Thinking."));
    };
    runtime.with_chat(c1.as_str(), stamp).unwrap();
    assert_eq!(tokens(), (Some(7), Some(3)));
    runtime.edit_message(c1.as_str(), t2.as_str(), m2.as_str(), "An edited reply.").unwrap();
    assert_eq!(tokens(), (None, Some(3)));
    let edit_reasoning = |chat: &mut ashyo::chat::Chat| {
        chat.change_message(t2.as_str(), m2.as_str(), |message| {
            let Message::Model(message) = message else { unreachable!() };
            message.edit_reasoning("Edited thinking.".to_owned());
        })
    };
    runtime.with_chat(c1.as_str(), edit_reasoning).unwrap().unwrap();
    assert_eq!(tokens(), (None, None));
    let content = runtime.turn_view(c1.as_str(), t2.as_str()).unwrap().message.unwrap();
    assert_eq!(content.content_tokens, None);
    let chat = runtime.open_chat(c1.as_str()).unwrap();
    let Message::Model(kept) = &chat.turns[1].alternates[0] else { unreachable!() };
    assert_eq!((kept.completion_tokens, kept.reasoning_tokens), (7, 3));
}

#[test]
fn a_human_message_hides_its_edited_content_count() {
    let [c1, t1, m1] = ["c1", "t1", "m1"].map(uuid);
    let (paths, runtime) = runtime("stale-human");
    write(&paths, &bundle(c1.as_str(), vec![turn(t1.as_str(), vec![human(m1.as_str(), "Hello.")])]));
    drop(runtime);
    let runtime = scratch::prepare(paths);
    runtime.open_chat(c1.as_str()).unwrap();
    let count = || {
        let turn: TurnView = runtime.turn_view(c1.as_str(), t1.as_str()).unwrap();
        turn.message.unwrap().content_tokens
    };
    assert_eq!(count(), Some(2));
    runtime.edit_message(c1.as_str(), t1.as_str(), m1.as_str(), "Goodbye.").unwrap();
    assert_eq!(count(), None);
}

#[test]
fn the_chat_list_follows_the_chosen_sort_ties_breaking_on_the_id() {
    let (paths, runtime) = runtime("chat-list");
    drop(runtime);
    let chats = [
        ("a", "Cherry", 1, 50, 100),
        ("b", "apple", 3, 10, 400),
        ("c", "banana", 0, 40, 300),
        ("d", "Apple", 2, 30, 200),
    ];
    for (id, name, turns, duration, excerpt) in chats {
        let mut chat = bundle(&uuid(id), Vec::new());
        chat.meta.name = Some(name.to_owned());
        (chat.meta.turn_count, chat.meta.duration) = (turns, duration);
        chat.meta.last_message_excerpt = "x".repeat(excerpt * 100);
        match id {
            "a" => chat.meta.time_modified = Some(ts("2026-08-05T10:00:00.000000Z")),
            "c" => chat.meta.time_created = ts("2026-08-03T10:00:00.000000Z"),
            _ => {}
        }
        write(&paths, &chat);
    }
    let runtime = scratch::prepare(paths);
    let named = |id: String| ["a", "b", "c", "d"].into_iter().find(|name| uuid(name) == id).unwrap();
    let listed = || -> Vec<&str> { runtime.list_chats().into_iter().map(|entry| named(entry.meta.id)).collect() };
    assert_eq!(listed(), ["a", "c", "b", "d"], "by default the latest change first, else the creation");
    for (by, ascending, order) in [
        ("time_modified", true, ["b", "d", "c", "a"]),
        ("display_name", true, ["b", "d", "c", "a"]),
        ("time_created", false, ["c", "a", "b", "d"]),
        ("turn_count", false, ["b", "d", "a", "c"]),
        ("duration", true, ["b", "d", "c", "a"]),
        ("file_size", false, ["b", "c", "d", "a"]),
    ] {
        runtime.update_ui(&map(json!({"chat_sort_by": by, "chat_sort_ascending": ascending}))).unwrap();
        assert_eq!(listed(), order, "{by}, ascending {ascending}");
    }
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
}
