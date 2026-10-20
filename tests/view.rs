use ashyo::chat::{self, Bundle, Message, ModelReply, Patch, Role, Spot, Timing, Turn};
use ashyo::config::{Kind, Protocol, ProviderKey};
use ashyo::provider::{CredentialState, koboldcpp, openrouter};
use ashyo::runtime::{Branching, Error, Runtime};
use ashyo::settings_patch;
use ashyo::view::{
    ADD_CHARACTER, ADD_LORE_BOOK, ConnectionPresetOption, Control, CredentialRow, EntryAction, Group, ItemValue,
    LabeledOption, LibraryConnection, LibraryFields, LibraryItem, LibrarySamplers, ListEntry, NEW_ENTRY, NEW_EXAMPLE,
    NamedOption, Number, ParticipantOption, SystemPromptOption, ViewField, appearance_fields, display,
    lore_entry_fields, ungrouped,
};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

use crate::bundle;
use crate::json;
use crate::scratch;
use crate::staging;

use bundle::{ts, uuid, write};
use json::map;
use scratch::seeded;
use staging::stage_account;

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
                        "greetings": ["Hi.", {"text": "Hello.", "enabled": false}]}],
        "lore_books": [{"name": "World"}, {"name": "Kingdoms"}]
    })
}

fn chat(runtime: &Runtime, preset: &str) -> String {
    let id = runtime.create_chat(None, false);
    let patch = settings_patch!(connection_preset: Patch::Set(preset.to_owned()));
    runtime.update_chat_settings(&id, &patch).unwrap();
    id
}

trait Fields<V, X> {
    fn all(&self) -> Vec<&ViewField<V, X>>;
}

impl<V, X> Fields<V, X> for Vec<ViewField<V, X>> {
    fn all(&self) -> Vec<&ViewField<V, X>> {
        self.iter().collect()
    }
}

impl<V, X> Fields<V, X> for Vec<Group<V, X>> {
    fn all(&self) -> Vec<&ViewField<V, X>> {
        ungrouped(self).collect()
    }
}

fn keys<V, X>(fields: &impl Fields<V, X>) -> Vec<&str> {
    fields.all().into_iter().map(|field| field.key).collect()
}

fn find<'a, V, X>(fields: &'a impl Fields<V, X>, key: &str) -> &'a ViewField<V, X> {
    fields.all().into_iter().find(|field| field.key == key).unwrap_or_else(|| panic!("no field {key}"))
}

fn connection_item(runtime: &Runtime, name: &str) -> LibraryConnection {
    match runtime.library_item(Kind::Connection, Some(name)).unwrap() {
        LibraryItem::Connection(item) => item,
        other => panic!("not a connection: {other:?}"),
    }
}

fn samplers_item(runtime: &Runtime, kind: Kind) -> LibrarySamplers {
    match runtime.library_item(kind, None).unwrap() {
        LibraryItem::Samplers(item) => item,
        other => panic!("not a sampler preset: {other:?}"),
    }
}

fn fields_item(runtime: &Runtime, kind: Kind, name: Option<&str>) -> LibraryFields {
    match runtime.library_item(kind, name).unwrap() {
        LibraryItem::Fields(item) => item,
        other => panic!("not a fields item: {other:?}"),
    }
}

#[test]
fn a_chat_without_a_connection_has_no_fields() {
    let (_, runtime) = seeded("no-provider", &config_value());
    let id = runtime.create_chat(None, false);
    let settings = runtime.chat_settings(&id).unwrap();
    assert!(settings.connection.is_empty() && settings.samplers.is_empty() && settings.sampler_presets.is_empty());
}

#[test]
fn chat_completions_sampler_fields_are_grouped_and_bounded() {
    let (_, runtime) = seeded("chat-completions-samplers", &config_value());
    let fields = samplers_item(&runtime, Kind::ChatCompletions).groups;
    let titles: Vec<&str> = fields.iter().map(|group| group.title).collect();
    assert_eq!(titles, ["Output", "Sampling", "Penalties", "Model behavior", "Misc."]);
    let min_p = find(&fields, "min_p");
    assert_eq!(
        (min_p.label.as_str(), min_p.min, min_p.max),
        ("Min P", Some(Number::Real(0.0)), Some(Number::Real(1.0)))
    );
    let required: Vec<&str> = ungrouped(&fields).filter(|field| !field.nullable).map(|field| field.key).collect();
    assert_eq!(required, ["max_tokens"], "every other sampler can be unset");
    let unset: Vec<&str> =
        ungrouped(&fields).filter(|field| field.value.display == "Unset").map(|field| field.key).collect();
    let neutral = ["min_p", "top_a", "top_k", "repetition_penalty"];
    assert_eq!(unset, [&neutral[..], &["reasoning_effort", "verbosity", "logit_bias"]].concat(), "unset by default");
}

#[test]
fn every_control_displays_a_value_as_its_one_text() {
    use Control::*;
    let names = [LabeledOption { value: "always".to_owned(), label: "Always" }];
    let order = ["Top K", "Top A", "Temperature"];
    let rows = json!([{"section": "persona", "enabled": true}, {"section": "character", "enabled": false}]);
    let cases: [(Control, Value, &str); 24] = [
        (Enum, json!("always"), "Always"),
        (Enum, json!("never"), "never"),
        (Boolean, json!(false), "[ ]"),
        (TextList, json!([]), "None"),
        (TextList, json!(["Hi."]), "1 entry"),
        (TextList, json!(["Hi.", "Hey."]), "2 entries"),
        (CheckboxList, rows, "1 of 2 enabled"),
        (Orderable, json!([2, 0, 1]), "Temperature > Top K > Top A"),
        (ModelProviderPicker, json!([]), "Any provider"),
        (ModelProviderPicker, Value::Null, "Any provider"),
        (ModelProviderPicker, json!(["cerebras", "stepfun"]), "cerebras, stepfun"),
        (BannedTokens, json!([]), "None"),
        (TextArea, json!("Line one.\nLine \"two\"."), "Line one.\nLine \"two\"."),
        (TextArea, json!(""), "None"),
        (Text, json!("\n\"User\":\n"), "↵\"User\":↵"),
        (Text, Value::Null, "None"),
        (Number, json!(1.0), "1.0"),
        (Tristate, json!(true), "Yes"),
        (Tristate, json!(false), "No"),
        (Characters, json!(["Aria"]), "1 character"),
        (Characters, json!(["Aria", "Bram"]), "2 characters"),
        (RegexScripts, json!(["Hide"]), "1 script"),
        (RegexScripts, json!([]), "None"),
        (Checkboxes, json!([]), "None"),
    ];
    for (control, value, shown) in cases {
        assert_eq!(display(&value, control, &names, &order), shown, "{control:?} {value}");
    }
}

#[test]
fn each_list_entry_hands_its_text_flag_title_and_actions() {
    use EntryAction::{Delete, EditPrefix, EditText, MoveDown, MoveUp, Remove};
    let entry =
        |index, enabled: Option<bool>, (text, title): (&str, &str), locked, actions: &[EntryAction]| ListEntry {
            index,
            checkbox: enabled.map_or("", |enabled| if enabled { "[x]" } else { "[ ]" }).to_owned(),
            text: text.to_owned(),
            title: title.to_owned(),
            locked,
            actions: actions.to_vec(),
        };
    let (_, runtime) = seeded("checkbox-lists", &config_value());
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

    let books = json!({"lore_books": ["World", "Kingdoms"]});
    runtime.save_library_object(Kind::Character, Some("Aria"), "Aria", books.as_object().unwrap()).unwrap();
    let item = fields_item(&runtime, Kind::Character, Some("Aria"));
    let books = find(&item.fields, "lore_books");
    assert_eq!((books.label.as_str(), books.control), ("Lore books", Control::LoreBooks));
    assert_eq!((books.value.value.clone(), books.value.display.as_str()), (json!(["World", "Kingdoms"]), "2 books"));
    assert_eq!(books.value.choices.as_deref(), Some(&["Kingdoms".to_owned(), "World".to_owned()][..]), "every book");
    assert_eq!(
        books.value.entries,
        [
            entry(Some(0), None, ("World", "Lore book 1"), false, &[MoveDown, Remove]),
            entry(Some(1), None, ("Kingdoms", "Lore book 2"), false, &[MoveUp, Remove]),
            entry(None, None, (ADD_LORE_BOOK, "Lore book 3"), false, &[]),
        ]
    );
}

#[test]
fn a_lore_book_lists_its_entries_and_an_entry_hides_secondary_logic_and_shows_its_default_depth_and_triggers() {
    use EntryAction::{CopyToBook, Delete, Duplicate, Edit, MoveDown, MoveToBook, MoveUp};
    let (_, runtime) = seeded("lore-book", &config_value());
    let entries = json!([{"comment": "The mill", "keys": ["mill"]}, {"keys": ["road", "/x,y/"], "enabled": false}]);
    runtime.save_library_object(Kind::LoreBook, None, "Mill", &map(json!({"entries": entries}))).unwrap();
    let book = fields_item(&runtime, Kind::LoreBook, Some("Mill"));
    assert_eq!(keys(&book.fields), ["entries"], "the depth is the chat's");
    let list = find(&book.fields, "entries");
    assert_eq!((list.label.as_str(), list.value.display.as_str()), ("Entries", "1 of 2 enabled"));
    let rows: Vec<(Option<usize>, &str, &str, &[EntryAction])> = (list.value.entries.iter())
        .map(|entry| (entry.index, entry.checkbox.as_str(), entry.text.as_str(), entry.actions.as_slice()))
        .collect();
    let first: &[EntryAction] = &[Edit, Duplicate, MoveDown, MoveToBook, CopyToBook, Delete];
    let last: &[EntryAction] = &[Edit, Duplicate, MoveUp, MoveToBook, CopyToBook, Delete];
    assert_eq!(
        rows,
        [(Some(0), "[x]", "The mill", first), (Some(1), "[ ]", "road, /x,y/", last), (None, "", NEW_ENTRY, &[][..])],
        "the comment, or the keys when there is none"
    );
    let others = ["Kingdoms".to_owned(), "World".to_owned()];
    assert_eq!(list.value.choices.as_deref(), Some(&others[..]), "the books an entry can go to");
    for book in others {
        runtime.delete_preset(Kind::LoreBook, &book).unwrap();
    }
    let alone = find(&fields_item(&runtime, Kind::LoreBook, Some("Mill")).fields, "entries").value.entries[0].clone();
    assert_eq!(alone.actions, [Edit, Duplicate, MoveDown, Delete], "no other book to send an entry to");
    let entry = lore_entry_fields(&list.value.value[1], &[]);
    assert!(!keys(&entry).contains(&"selective_logic"), "secondary logic shows only while selective is on");
    let shown = |key| find(&entry, key).value.display.clone();
    assert_eq!([shown("scan_depth"), shown("triggers")], ["Default", "All"]);
}

#[test]
fn a_lore_book_s_entries_follow_the_chosen_sort_ties_keeping_book_order() {
    use EntryAction::{CopyToBook, Delete, Duplicate, Edit, MoveToBook};
    let (_, runtime) = seeded("lore-sort", &config_value());
    let entries = json!([
        {"comment": "beta", "insertion_order": 5, "priority": 2},
        {"keys": ["Alpha"], "insertion_order": 1},
        {"comment": "alpha", "insertion_order": 5, "priority": 0},
        {"comment": "Gamma", "insertion_order": 3, "priority": -1}
    ]);
    runtime.save_library_object(Kind::LoreBook, None, "Mill", &map(json!({"entries": entries}))).unwrap();
    let listed = || find(&fields_item(&runtime, Kind::LoreBook, Some("Mill")).fields, "entries").value.clone();
    let order = |rows: &[ListEntry]| rows.iter().map(|row| row.index).collect::<Vec<_>>();
    assert_eq!(order(&listed().entries), [Some(0), Some(1), Some(2), Some(3), None], "book order by default");
    for (by, ascending, sorted) in [
        ("book_order", false, [3, 2, 1, 0]),
        ("comment", true, [1, 2, 0, 3]),
        ("comment", false, [3, 0, 1, 2]),
        ("insertion_order", true, [1, 3, 0, 2]),
        ("insertion_order", false, [0, 2, 3, 1]),
        ("priority", true, [3, 1, 2, 0]),
        ("priority", false, [0, 1, 2, 3]),
    ] {
        runtime.update_ui(&map(json!({"lore_entry_sort_by": by, "lore_entry_sort_ascending": ascending}))).unwrap();
        let list = listed();
        let expected: Vec<Option<usize>> = sorted.into_iter().map(Some).chain([None]).collect();
        assert_eq!(order(&list.entries), expected, "{by}, ascending {ascending}");
        assert_eq!(
            list.entries[0].actions,
            [Edit, Duplicate, MoveToBook, CopyToBook, Delete],
            "no moves off book order"
        );
        assert_eq!(list.value[1]["keys"], json!(["Alpha"]), "the list itself keeps book order");
    }
}

#[test]
fn an_entry_s_depth_and_role_show_only_at_depth_and_its_outlet_name_only_for_an_outlet() {
    let after_position = |position: &str| {
        let value = json!({"position": position, "depth": 2, "role": "user", "outlet_name": "Trophies"});
        let entry = lore_entry_fields(&value, &[]);
        let at = entry.iter().position(|field| field.key == "position").unwrap();
        let rows = entry[at + 1..].iter().take_while(|field| field.key != "scan_depth");
        rows.map(|field| (field.label.clone(), field.control, field.value.display.clone())).collect::<Vec<_>>()
    };
    let row = |label: &str, control, display: &str| (label.to_owned(), control, display.to_owned());
    assert_eq!(after_position("at_depth"), [row("Depth", Control::Number, "2"), row("Role", Control::Enum, "User")]);
    assert_eq!(after_position("outlet"), [row("Outlet name", Control::Text, "Trophies")]);
    assert_eq!(after_position("before_examples"), []);
    let value = json!({"position": "at_depth"});
    let roles: Vec<&str> =
        find(&lore_entry_fields(&value, &[]), "role").options.iter().map(|option| option.label).collect();
    assert_eq!(roles, ["System", "User", "Assistant"]);
}

#[test]
fn an_entry_s_matching_options_read_as_their_board_rows() {
    use EntryAction::Remove;
    let value = json!({
        "selective": true, "selective_logic": "not_all", "scan_depth": 4, "case_sensitive": false,
        "match_whole_words": true, "character_filter": {"names": ["Aria"], "exclude": true},
        "triggers": ["sysgen", "send"]
    });
    let entry = lore_entry_fields(&value, &["Aria".to_owned(), "Bram".to_owned()]);
    let shown = |key: &str| find(&entry, key).value.display.clone();
    let logic = find(&entry, "selective_logic");
    assert_eq!(
        (logic.label.as_str(), shown("selective_logic")),
        ("Secondary logic", "Not all secondary keys".to_owned())
    );
    let labels: Vec<&str> = logic.options.iter().map(|option| option.label).collect();
    assert_eq!(labels, ["Any secondary key", "All secondary keys", "No secondary key", "Not all secondary keys"]);
    let names = find(&entry, "character_filter.names");
    assert_eq!(names.value.value, json!(["Aria"]));
    let rows: Vec<(Option<usize>, &str, &str, &[EntryAction])> = (names.value.entries.iter())
        .map(|row| (row.index, row.text.as_str(), row.title.as_str(), row.actions.as_slice()))
        .collect();
    assert_eq!(rows, [(Some(0), "Aria", "Character 1", &[Remove][..]), (None, ADD_CHARACTER, "Character 2", &[])]);
    assert_eq!(shown("character_filter.exclude"), "[x]");
    let kinds = find(&entry, "triggers");
    assert_eq!(kinds.value.display, "Send, /sysgen", "in the options' order");
    let boxes: Vec<(&str, &str)> =
        kinds.value.entries.iter().map(|row| (row.checkbox.as_str(), row.text.as_str())).collect();
    assert_eq!(boxes, [("[x]", "Send"), ("[ ]", "Swipe"), ("[ ]", "Continue"), ("[x]", "/sysgen")]);
}

#[test]
fn every_appearance_field_is_labeled_and_described() {
    let described = |field: &ViewField<()>| field.description.is_some_and(|text| !text.is_empty());
    assert!(appearance_fields().iter().all(|field| !field.label.is_empty() && described(field)));
}

#[test]
fn every_appearance_option_saves_as_a_ui_preference() {
    let mut config = ashyo::config::Config::default();
    for field in appearance_fields() {
        let values: Vec<Value> = match field.options.as_slice() {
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
    let (_, runtime) = seeded("unknown-item", &config_value());
    let error = runtime.library_item(Kind::Persona, Some("Nobody")).unwrap_err();
    assert_eq!(error.to_string(), "No persona is named \"Nobody\".");
}

#[test]
fn chat_connection_fields_carry_their_override_and_inherited_values() {
    let (_, runtime) = seeded("chat-connection", &config_value());
    let id = chat(&runtime, "Router");
    let patch = settings_patch!(
        connection_overrides: map(json!({"model": "m/two", "account": "Work"})),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    stage_account(&runtime, openrouter::KEY, "Work", "work-key");
    let settings = runtime.chat_settings(&id).unwrap();
    assert_eq!(
        keys(&settings.connection),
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
    let account = find(&settings.connection, "account");
    assert_eq!((account.label.as_str(), account.control), ("Account", Control::Account));
    assert_eq!((&account.value.value, account.value.overridden), (&json!("Work"), true));
    assert_eq!((account.value.display.as_str(), account.value.base_display.as_str()), ("Work", "Personal"));
    let state = CredentialState::Key { present: true };
    assert_eq!(settings.connection_credential, Some(CredentialRow::Known { account: "Work".to_owned(), state }));
    let model = find(&settings.connection, "model");
    assert_eq!(model.control, Control::ModelPicker);
    assert_eq!(
        (&model.value.value, model.value.base_display.as_str(), model.value.overridden),
        (&json!("m/two"), "m/one", true)
    );
}

#[test]
fn chat_sampler_fields_carry_the_preset_and_override_values_and_library_fields_display_theirs() {
    let (_, runtime) = seeded("chat-samplers", &config_value());
    let id = chat(&runtime, "Local");
    let patch = settings_patch!(
        sampler_preset: Patch::Set("Precise".to_owned()),
        sampler_overrides: map(json!({"temperature": 0.7, "sampler_order": [5, 5, 9, 0]})),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    let settings = runtime.chat_settings(&id).unwrap();
    assert_eq!(settings.sampler_preset.as_deref(), Some("Precise"));
    assert_eq!(settings.sampler_presets, ["Precise"]);
    let fields = &settings.samplers;
    let temperature = find(fields, "temperature");
    assert_eq!(
        (temperature.min, temperature.max, temperature.step),
        (None, None, Some(Number::Real(0.01))),
        "KoboldCPP bounds no temperature"
    );
    let value = &temperature.value;
    assert_eq!((&value.value, value.base_display.as_str(), value.overridden), (&json!(0.7), "1.0", true));
    let order = find(fields, "sampler_order");
    assert_eq!((order.label.as_str(), order.control), ("Sampler order", Control::Orderable));
    assert_eq!(order.extra.order, ["Top K", "Top A", "Top P", "TFS", "Typical P", "Temperature", "Repetition penalty"]);
    let value = &order.value;
    assert_eq!(
        (&value.value, value.base_display.as_str(), value.overridden),
        (
            &json!([5, 0, 1, 2, 3, 4, 6]),
            "Repetition penalty > Top K > Top A > TFS > Typical P > Top P > Temperature",
            true
        )
    );
    let banned = find(fields, "banned_tokens");
    assert_eq!((banned.label.as_str(), banned.control), ("Banned tokens/strings", Control::BannedTokens));
    let value = &banned.value;
    assert_eq!((&value.value, value.base_display.as_str(), value.overridden), (&json!([]), "None", false));
    let related: Vec<(&str, Control)> =
        banned.extra.related.iter().map(|related| (related.label, related.control)).collect();
    assert_eq!(related, [("Global bans", Control::BannedTokens)]);
    let library = samplers_item(&runtime, Kind::TextCompletions).groups;
    let temperature = find(&library, "temperature");
    assert_eq!((&temperature.value.value, temperature.value.display.as_str()), (&json!(1.0), "1.0"));
}

#[test]
fn chat_settings_list_the_choices() {
    let (_, runtime) = seeded("chat-settings", &config_value());
    let id = chat(&runtime, "Router");
    let patch = settings_patch!(
        system_prompt_preset: Patch::Set("Neutral".to_owned()),
        system_prompt: Patch::Set("Be terse.".to_owned()),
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
    assert_eq!(
        settings.connection_protocols,
        [NamedOption { value: Protocol::ChatCompletions, name: "Chat Completions" }]
    );
    let prompt = |name: &str| SystemPromptOption { name: name.to_owned() };
    assert_eq!(settings.system_prompts, [prompt("Default"), prompt("Neutral")]);
    assert_eq!(settings.context_templates, ["Default", "Story"]);
    assert!(settings.instruct_templates.contains(&"Plain".to_owned()));
    let start = find(&settings.context_template_fields, "chat_start");
    assert_eq!((start.min, start.max, start.step), (None, None, None));
    let value = ItemValue { value: json!(""), display: "None".to_owned(), entries: Vec::new(), choices: None };
    assert_eq!(start.value, value);
}

#[test]
fn a_text_completions_chat_serializes_its_prompt_and_continues() {
    let (_, runtime) = seeded("text-settings", &config_value());
    let id = chat(&runtime, "Local");
    let settings = runtime.chat_settings(&id).unwrap();
    assert!(settings.prompt_serialized);
    assert!(runtime.chat_status(&id).unwrap().can_continue);
    assert_eq!(settings.connection_protocol, Some(Protocol::TextCompletions));
    assert!(runtime.chat_view(&id).unwrap().can_continue);
}

fn human(id: Uuid, content: &str) -> Message {
    let at = ts("2026-08-02T10:01:00.000000Z");
    let (content_tokens, content_hash) = (Some(2), Some(chat::hash(content)));
    let content = Arc::new(content.into());
    let base = bundle::message("m", Role::User, "User");
    Message { id, time_created: at, content, content_tokens, content_hash, ..base }
}

fn model(id: Uuid, content: &str) -> Message {
    let reply_received_time = Some(ts("2026-08-02T10:02:01.500000Z"));
    let timing = Timing { content_duration: 1.5, reasoning_duration: 0.0, reply_received_time };
    let (provider, model) = (Some("KoboldCPP".into()), Some("tiny".into()));
    let (content, finish_reason) = (Arc::new(content.into()), Some("stop".to_owned()));
    let model = ModelReply { provider, model, completion_tokens: 3, timing, finish_reason, ..ModelReply::default() };
    let (time_created, base) = (ts("2026-08-02T10:02:00.000000Z"), bundle::message("m", Role::Assistant, "Assistant"));
    Message { id, time_created, content, reply: Some(Box::new(model)), ..base }
}

fn turn(id: Uuid, messages: Vec<Message>) -> Turn {
    let active = messages.len() as u16 - 1;
    Turn { id, time_created: ts("2026-08-02T10:01:00.000000Z"), ..bundle::turn("t", messages, active) }
}

fn bundle(id: &str, turns: Vec<Turn>) -> Bundle {
    let mut bundle = bundle::bundle(id, "User", "Assistant", turns);
    bundle.meta.name = Some("Tea".to_owned());
    bundle
}

#[test]
fn a_chat_view_lists_its_path_s_turns_and_their_active_message() {
    let c1 = uuid("c1").to_string();
    let [t1, t2, m1, m2, m3] = ["t1", "t2", "m1", "m2", "m3"].map(uuid);
    let (paths, runtime) = seeded("chat-view", &config_value());
    let turns = vec![turn(t1, vec![human(m1, "Hello.")]), turn(t2, vec![model(m2, "Hi."), model(m3, "Hey.")])];
    write(&paths, &bundle(&c1, turns));
    let runtime = {
        drop(runtime);
        scratch::prepare(paths)
    };
    runtime.open_chat(&c1).unwrap();
    let view = runtime.chat_view(&c1).unwrap();
    assert_eq!((view.name.as_deref(), view.temporary, view.can_continue), (Some("Tea"), false, false));
    let [first, second] = &Vec::from(view.turns)[..] else { panic!("two turns on the path") };
    assert_eq!(
        (first.id, first.index, first.enabled, first.active_message, first.message_count()),
        (t1, 0, true, Some(0), 1)
    );
    assert_eq!((second.id, second.index, second.active_message, second.message_count()), (t2, 1, Some(1), 2));
    let turn = runtime.turn_view(&c1, t1).unwrap();
    assert_eq!(turn.index, 0);
    assert!(matches!(runtime.turn_view(&c1, Uuid::nil()), Err(Error::Chat(ashyo::chat::Error::TurnNotFound))));
}

#[test]
fn the_tree_lists_every_branch_and_the_leaf() {
    type Row = (Uuid, Option<Uuid>, String, Option<String>);
    let c1 = uuid("c1").to_string();
    let [t0, t1, t2, t3, x1, m0, m1, m2, m3, m4, m5] =
        ["t0", "t1", "t2", "t3", "x1", "m0", "m1", "m2", "m3", "m4", "m5"].map(uuid);
    let (paths, runtime) = seeded("tree-view", &config_value());
    let mut empty = turn(t0, vec![human(m0, "unused")]);
    empty.alternates.clear();
    empty.active_message = None;
    empty.time_created = ts("2026-08-02T10:05:00.000000Z");
    let turns = vec![
        turn(t1, vec![human(m1, "Hello,\n\n  there.")]),
        turn(t2, vec![model(m2, "Hi."), model(m3, "Hey.")]),
        turn(t3, vec![human(m4, "Tell me a story.")]),
    ];
    write(&paths, &bundle(&c1, turns));
    let runtime = {
        drop(runtime);
        scratch::prepare(paths)
    };
    runtime.open_chat(&c1).unwrap();
    runtime.switch_leaf(&c1, Some(&Spot::owned(t1))).unwrap();
    runtime
        .with_chat(&c1, |chat| {
            chat.register_turn(turn(x1, vec![human(m5, "Something else.")]));
            chat.register_turn(empty);
        })
        .unwrap();
    runtime.label_turn(&c1, &Spot::owned(t2), "first reply").unwrap();
    let fork = runtime.fork_chat(&c1, &Spot::owned(x1)).unwrap();
    runtime.label_turn(&fork, &Spot::owned(x1), "the other way").unwrap();
    let rows = |id: &str| -> (Vec<Row>, Option<Uuid>) {
        let tree = runtime.tree_view(id).unwrap();
        let id = |at: usize| tree.turns[at].id;
        let turns = (tree.turns.iter())
            .map(|turn| (turn.id, turn.parent.map(id), turn.content.to_string(), turn.label.clone()))
            .collect();
        (turns, tree.leaf.map(id))
    };
    let row = |id: Uuid, parent: Option<Uuid>, content: &str, label: Option<&str>| {
        (id, parent, content.to_owned(), label.map(str::to_owned))
    };
    assert_eq!(
        rows(&c1),
        (
            vec![
                row(t1, None, "Hello,\n\n  there.", None),
                row(t2, Some(t1), "Hey.", Some("first reply")),
                row(t3, Some(t2), "Tell me a story.", None),
                row(x1, Some(t1), "Something else.", None),
                row(t0, Some(x1), "", None),
            ],
            Some(t0)
        )
    );
    let tree = runtime.tree_view(&c1).unwrap();
    let shared = runtime.with_chat(&c1, |chat| {
        (tree.turns.iter().zip(chat.turns.iter())).all(|(view, turn)| match turn.active() {
            Some(message) => Arc::ptr_eq(&view.content, &message.content),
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
                row(t1, None, "Hello,\n\n  there.", None),
                row(x1, Some(t1), "Something else.", Some("the other way"))
            ],
            Some(x1)
        )
    );
    assert!(matches!(runtime.tree_view("nope"), Err(Error::ChatNotLoaded)));
}

#[test]
fn a_cut_keeps_its_branch_in_its_place_among_its_siblings() {
    let (_, runtime) = seeded("tree-cut-order", &config_value());
    let id = runtime.create_chat(None, false);
    let names = ["t1", "t2", "t3", "t4", "t5", "n"];
    let ids = names.map(uuid);
    let add = |name: &str| {
        let made = turn(uuid(name), vec![human(uuid(&format!("{name}m")), "Hi.")]);
        runtime.with_chat(&id, |chat| chat.register_turn(made)).unwrap();
    };
    names[..5].iter().for_each(|name| add(name));
    runtime.branch(&id, &Branching::Delete(vec![ids[2]])).unwrap();
    let link = runtime.with_chat(&id, |chat| chat.leaf()).unwrap();
    runtime.switch_leaf(&id, Some(&Spot::owned(ids[1]))).unwrap();
    add(names[5]);
    runtime.switch_leaf(&id, Some(&Spot { turn: ids[3], via: link })).unwrap();
    let tree = runtime.tree_view(&id).unwrap();
    let at = |id: Uuid| tree.turns.iter().position(|turn| turn.id == id).unwrap();
    let shown = |at: usize| match tree.turns[at].shares {
        Some(_) => tree.shared_turns(at)[0],
        None => at,
    };
    let under: Vec<Uuid> = (0..tree.turns.len())
        .filter(|&turn| tree.turns[turn].parent == Some(at(ids[1])))
        .map(|turn| tree.turns[shown(turn)].id)
        .collect();
    let expected = [ids[2], ids[3], ids[5]];
    assert_eq!(under, expected, "the cut branch before the turn sent after it");
    let once = ids.iter().all(|id| tree.turns.iter().filter(|turn| turn.id == *id).count() == 1);
    let mut shared: Vec<Vec<Uuid>> = (0..tree.turns.len())
        .filter(|&turn| tree.turns[turn].shares.is_some())
        .map(|link| tree.shared_turns(link).into_iter().map(|turn| tree.turns[turn].id).collect())
        .collect();
    shared.sort();
    let mut split = [vec![ids[3]], vec![ids[4]]];
    split.sort();
    assert!(once, "each stored turn sent once, not once a branch");
    assert_eq!(shared, split, "the switch split the link, each piece naming the turn it shares");
}

#[test]
fn the_temporary_chat_is_marked() {
    let (_, runtime) = seeded("temporary", &config_value());
    let id = runtime.create_chat(None, true);
    let view = runtime.chat_view(&id).unwrap();
    assert!(view.temporary && view.turns.is_empty());
    assert!(matches!(runtime.chat_view("nope"), Err(Error::ChatNotLoaded)));
}

#[test]
fn the_frontend_view_hides_stale_counts() {
    let c1 = uuid("c1").to_string();
    let [t1, t2, m1, m2] = ["t1", "t2", "m1", "m2"].map(uuid);
    let (paths, runtime) = seeded("stale-counts", &config_value());
    let mut message = model(m2, "A reply.");
    message.content_tokens = Some(2);
    message.reply_mut().completion_tokens = 7;
    message.reply_mut().reasoning = Arc::new("Thinking.".into());
    message.reply_mut().reasoning_tokens = 3;
    let turns = vec![turn(t1, vec![human(m1, "Hello.")]), turn(t2, vec![message])];
    write(&paths, &bundle(&c1, turns));
    drop(runtime);
    let runtime = scratch::prepare(paths);
    runtime.open_chat(&c1).unwrap();
    let tokens = || {
        let tokens = runtime.turn_view(&c1, t2).unwrap().active().unwrap().current_tokens();
        (tokens.completion, tokens.reasoning)
    };
    assert_eq!(tokens(), (Some(7), Some(3)));
    let stamp = |chat: &mut ashyo::chat::Chat| {
        let turn = Arc::make_mut(&mut Arc::make_mut(&mut chat.turns)[1]);
        let message = &mut turn.alternates[0];
        let Some(model) = &mut message.reply else { unreachable!() };
        message.content_hash = Some(chat::hash("A reply."));
        model.reasoning_hash = Some(chat::hash("Thinking."));
    };
    runtime.with_chat(&c1, stamp).unwrap();
    assert_eq!(tokens(), (Some(7), Some(3)));
    runtime.edit_message(&c1, t2, m2, false, "An edited reply.").unwrap();
    assert_eq!(tokens(), (None, Some(3)));
    let edit_reasoning = |chat: &mut ashyo::chat::Chat| {
        chat.change_message(t2, m2, |message| message.edit_reasoning("Edited thinking.".to_owned()))
    };
    runtime.with_chat(&c1, edit_reasoning).unwrap().unwrap();
    assert_eq!(tokens(), (None, None));
    let content = runtime.turn_view(&c1, t2).unwrap().active().unwrap().current_tokens();
    assert_eq!(content.content, None);
    let chat = runtime.open_chat(&c1).unwrap();
    let Some(kept) = &chat.turns[1].alternates[0].reply else { unreachable!() };
    assert_eq!((kept.completion_tokens, kept.reasoning_tokens), (7, 3));
}

#[test]
fn the_chat_list_follows_the_chosen_sort_ties_breaking_on_the_id() {
    let (paths, runtime) = seeded("chat-list", &config_value());
    drop(runtime);
    let chats = [
        ("a", "Cherry", 1, 50, 100),
        ("b", "apple", 3, 10, 400),
        ("c", "banana", 0, 40, 300),
        ("d", "Apple", 2, 30, 200),
    ];
    for (id, name, turns, duration, excerpt) in chats {
        let mut chat = bundle(&uuid(id).to_string(), Vec::new());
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
    let named = |id: String| ["a", "b", "c", "d"].into_iter().find(|name| uuid(name).to_string() == id).unwrap();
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
fn a_chat_shows_the_connection_fields_its_provider_takes() {
    let (_, runtime) = seeded("gating", &config_value());
    let local = runtime.chat_settings(&chat(&runtime, "Local")).unwrap();
    let fields = &local.connection;
    assert_eq!(keys(fields), ["address", "port", "account", "context_size", "context_size_auto_update"]);
    let auto_update = find(fields, "context_size_auto_update");
    assert_eq!((auto_update.control, auto_update.label.as_str()), (Control::Boolean, "Auto-update on connect"));
    assert_eq!(auto_update.value.value, json!(false));
    let router = runtime.chat_settings(&chat(&runtime, "Router")).unwrap();
    let fields = &router.connection;
    let keys = keys(fields);
    assert!(!keys.contains(&"address"));
    assert!(keys.contains(&"model"));
    let quantizations = find(fields, "model_quantizations");
    assert_eq!(quantizations.control, Control::MultiSelect);
    let values: Vec<&str> = quantizations.options.iter().map(|option| option.value.as_str()).collect();
    assert_eq!(
        values,
        ["int4", "int8", "fp4", "mxfp4", "nvfp4", "fp6", "fp8", "mxfp8", "fp16", "bf16", "fp32", "unknown"]
    );
    let providers = find(fields, "model_providers");
    assert_eq!((providers.control, providers.options.is_empty()), (Control::ModelProviderPicker, true));
    assert_eq!(find(fields, "allow_fallback_providers").value.value, json!(true));
}

#[test]
fn a_saved_routing_preset_shows_its_routing() {
    let (_, runtime) = seeded("routing-preset", &config_value());
    let values = map(json!({
        "provider": "openrouter",
        "protocol": "chat_completions",
        "model_providers": ["chutes"],
        "allow_fallback_providers": false
    }));
    let name = runtime.save_library_object(Kind::Connection, None, "Routing preset", &values).unwrap();
    let item = connection_item(&runtime, &name);
    let providers = find(&item.groups, "model_providers");
    assert_eq!((&providers.value.value, providers.value.display.as_str()), (&json!(["chutes"]), "chutes"));
    assert!(item.groups.iter().any(|group| group.title == "Routing"));
}

#[test]
fn context_template_fields_mark_their_protocol() {
    let (_, runtime) = seeded("template-fields", &config_value());
    let settings = runtime.chat_settings(&runtime.create_chat(None, false)).unwrap();
    let marked = |key| find(&settings.context_template_fields, key).extra;
    assert_eq!(marked("chat_start"), Some(Protocol::TextCompletions));
    assert_eq!(marked("squash_system_messages"), Some(Protocol::ChatCompletions));
}
