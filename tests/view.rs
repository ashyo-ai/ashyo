use ashyo::chat::{self, Message, ModelReply, Patch, Role, Spot, Timing, Turn};
use ashyo::config::{Kind, Protocol};
use ashyo::provider::{koboldcpp, openrouter};
use ashyo::runtime::{Branching, Error, Runtime};
use ashyo::settings_patch;
use ashyo::view::{
    ADD_CHARACTER, ADD_LORE_BOOK, ChatSettings, Control, CredentialRow, EntryAction, Group, ItemValue, LabeledOption,
    LibraryField, LibraryItem, ListEntry, NEW_ENTRY, NEW_EXAMPLE, NamedOption, Number, ViewField, display,
    lore_entry_fields, ui_fields, ungrouped,
};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

use crate::bundle;
use crate::json;
use crate::scratch;
use crate::staging;

use bundle::{ts, uuid};
use json::map;
use scratch::seeded;
use staging::stage_account;

fn config_value() -> Value {
    json!({
        "connection_presets": [
            {"name": "Local", "provider": "koboldcpp", "protocol": "text_completions"},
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
    let id = runtime.create_chat(false);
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

fn samplers_item(runtime: &Runtime, kind: Kind) -> Vec<Group<ItemValue>> {
    match runtime.library_item(kind, None).unwrap() {
        LibraryItem::Samplers(groups) => groups,
        other => panic!("not a sampler preset: {other:?}"),
    }
}

fn fields_item(runtime: &Runtime, kind: Kind, name: Option<&str>) -> Vec<LibraryField<ItemValue>> {
    match runtime.library_item(kind, name).unwrap() {
        LibraryItem::Fields(fields) => fields,
        other => panic!("not a fields item: {other:?}"),
    }
}

#[test]
fn a_chat_without_a_connection_has_no_fields() {
    let (_, runtime) = seeded(&config_value());
    let id = runtime.create_chat(false);
    let settings = runtime.chat_settings(&id).unwrap();
    assert!(settings.connection.is_empty() && settings.samplers.is_empty() && settings.sampler_presets.is_empty());
}

#[test]
fn chat_completions_sampler_fields_are_grouped_and_bounded() {
    let (_, runtime) = seeded(&config_value());
    let fields = samplers_item(&runtime, Kind::ChatCompletions);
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
    let rows = json!([{"section": "persona", "enabled": true}, {"section": "character", "enabled": false}]);
    let cases: [(Control, Value, &str); 20] = [
        (Enum, json!("always"), "Always"),
        (Enum, json!("never"), "never"),
        (Boolean, json!(false), "[ ]"),
        (TextList, json!([]), "None"),
        (TextList, json!(["Hi."]), "1 entry"),
        (TextList, json!(["Hi.", "Hey."]), "2 entries"),
        (CheckboxList, rows, "1 of 2 enabled"),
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
    ];
    for (control, value, shown) in cases {
        assert_eq!(display(&value, control, &names), shown, "{control:?} {value}");
    }
}

fn list_entry(
    index: Option<usize>,
    enabled: Option<bool>,
    (text, title): (&str, &str),
    locked: bool,
    actions: &[EntryAction],
) -> ListEntry {
    ListEntry {
        index,
        checkbox: enabled.map_or("", |enabled| if enabled { "[x]" } else { "[ ]" }).to_owned(),
        text: text.to_owned(),
        title: title.to_owned(),
        locked,
        actions: actions.to_vec(),
    }
}

#[test]
fn a_context_templates_rows_list_as_checkbox_entries_under_their_prefixes() {
    let (_, runtime) = seeded(&config_value());
    let item = fields_item(&runtime, Kind::ContextTemplate, Some("Story"));
    let rows = find(&item, "rows");
    assert_eq!((rows.control, rows.value.display.as_str()), (Control::CheckboxList, "1 of 1 enabled"));
    assert_eq!(rows.value.value, json!([{"section": "character", "prefix": "C: ", "enabled": true}]));
    let character =
        list_entry(Some(0), Some(true), ("Character · C: ", "Character prefix"), false, &[EntryAction::EditPrefix]);
    assert_eq!(rows.value.entries, [character]);
}

#[test]
fn a_lore_row_of_a_context_template_is_always_on() {
    let (_, runtime) = seeded(&config_value());
    let lore_off = json!({"rows": [{"section": "lore_early", "enabled": false}, {"section": "persona"}]});
    runtime.save_library_object(Kind::ContextTemplate, Some("Story"), "Story", &map(lore_off)).unwrap();
    let rows = find(&fields_item(&runtime, Kind::ContextTemplate, Some("Story")), "rows").clone();
    let checkboxes: Vec<&str> = rows.value.entries.iter().map(|entry| entry.checkbox.as_str()).collect();
    assert_eq!((rows.value.display.as_str(), checkboxes), ("2 of 2 enabled", vec!["[x]", "[x]"]));
}

#[test]
fn the_shipped_templates_rows_move_within_their_order_the_lore_rows_locked() {
    use EntryAction::{EditPrefix, MoveDown, MoveUp};
    let (_, runtime) = seeded(&config_value());
    let shipped = fields_item(&runtime, Kind::ContextTemplate, None);
    let rows = &find(&shipped, "rows").value.entries;
    assert_eq!(rows.len(), 5);
    let system = ("System prompt", "System prompt prefix");
    assert_eq!(rows[0], list_entry(Some(0), Some(true), system, false, &[MoveDown, EditPrefix]));
    let lore = ("Lore (early)", "Lore (early) prefix");
    assert_eq!(rows[1], list_entry(Some(1), Some(true), lore, true, &[MoveUp, MoveDown, EditPrefix]));
    assert_eq!(rows[4].actions, [MoveUp, EditPrefix]);
}

fn aria_with_examples(runtime: &Runtime) -> Vec<LibraryField<ItemValue>> {
    let examples = json!({"example_messages": ["A: One.\nB: Two.", "Three."]});
    runtime.save_library_object(Kind::Character, Some("Aria"), "Aria", examples.as_object().unwrap()).unwrap();
    fields_item(runtime, Kind::Character, Some("Aria"))
}

#[test]
fn a_characters_greetings_list_as_checkbox_entries_with_a_new_one_last() {
    use EntryAction::{Delete, EditText};
    let (_, runtime) = seeded(&config_value());
    let item = aria_with_examples(&runtime);
    let greetings = find(&item, "greetings");
    assert_eq!((greetings.control, greetings.value.display.as_str()), (Control::CheckboxList, "1 of 2 enabled"));
    assert_eq!(greetings.value.value, json!([{"text": "Hi.", "enabled": true}, {"text": "Hello.", "enabled": false}]));
    assert_eq!(
        greetings.value.entries,
        [
            list_entry(Some(0), Some(true), ("Hi.", "Greeting 1"), false, &[EditText, Delete]),
            list_entry(Some(1), Some(false), ("Hello.", "Greeting 2"), false, &[EditText, Delete]),
            list_entry(None, Some(false), ("", "Greeting 3"), false, &[]),
        ]
    );
}

#[test]
fn a_characters_examples_list_whole_as_text_entries_without_a_checkbox() {
    use EntryAction::{Delete, EditText};
    let (_, runtime) = seeded(&config_value());
    let item = aria_with_examples(&runtime);
    let examples = find(&item, "example_messages");
    assert_eq!((examples.control, examples.value.display.as_str()), (Control::TextList, "2 entries"));
    assert_eq!(examples.value.value, json!(["A: One.\nB: Two.", "Three."]), "each example whole");
    assert_eq!(
        examples.value.entries,
        [
            list_entry(Some(0), None, ("A: One.\nB: Two.", "Example 1"), false, &[EditText, Delete]),
            list_entry(Some(1), None, ("Three.", "Example 2"), false, &[EditText, Delete]),
            list_entry(None, None, (NEW_EXAMPLE, "Example 3"), false, &[]),
        ]
    );
}

#[test]
fn a_chats_lore_books_list_as_entries_to_move_or_remove_with_every_book_a_choice() {
    use EntryAction::{MoveDown, MoveUp, Remove};
    let (_, runtime) = seeded(&config_value());
    let id = runtime.create_chat(false);
    let books = settings_patch!(lore_books: Some(["World", "Kingdoms"].map(str::to_owned).to_vec()));
    runtime.update_chat_settings(&id, &books).unwrap();
    let books = runtime.chat_settings(&id).unwrap().lore_books;
    assert_eq!((books.value, books.display.as_str()), (json!(["World", "Kingdoms"]), "2 books"));
    assert_eq!(books.choices.as_deref(), Some(&["Kingdoms".to_owned(), "World".to_owned()][..]), "every book");
    assert_eq!(
        books.entries,
        [
            list_entry(Some(0), None, ("World", "Lore book 1"), false, &[MoveDown, Remove]),
            list_entry(Some(1), None, ("Kingdoms", "Lore book 2"), false, &[MoveUp, Remove]),
            list_entry(None, None, (ADD_LORE_BOOK, "Lore book 3"), false, &[]),
        ]
    );
}

fn mill_book() -> (Runtime, Vec<LibraryField<ItemValue>>) {
    let (_, runtime) = seeded(&config_value());
    let entries = json!([{"comment": "The mill", "keys": ["mill"]}, {"keys": ["road", "ford"], "enabled": false}]);
    runtime.save_library_object(Kind::LoreBook, None, "Mill", &map(json!({"entries": entries}))).unwrap();
    let book = fields_item(&runtime, Kind::LoreBook, Some("Mill"));
    (runtime, book)
}

#[test]
fn a_lore_book_lists_its_entries_by_comment_or_keys_and_the_books_one_can_go_to() {
    use EntryAction::{CopyToBook, Delete, Duplicate, Edit, MoveDown, MoveToBook, MoveUp};
    let (_, book) = mill_book();
    assert_eq!(keys(&book), ["entries"], "the depth is the chat's");
    let list = find(&book, "entries");
    assert_eq!((list.label.as_str(), list.value.display.as_str()), ("Entries", "1 of 2 enabled"));
    let rows: Vec<(Option<usize>, &str, &str, &[EntryAction])> = (list.value.entries.iter())
        .map(|entry| (entry.index, entry.checkbox.as_str(), entry.text.as_str(), entry.actions.as_slice()))
        .collect();
    let first: &[EntryAction] = &[Edit, Duplicate, MoveDown, MoveToBook, CopyToBook, Delete];
    let last: &[EntryAction] = &[Edit, Duplicate, MoveUp, MoveToBook, CopyToBook, Delete];
    let expected =
        [(Some(0), "[x]", "The mill", first), (Some(1), "[ ]", "road, ford", last), (None, "", NEW_ENTRY, &[][..])];
    assert_eq!(rows, expected);
    assert_eq!(list.value.choices.as_deref(), Some(&["Kingdoms".to_owned(), "World".to_owned()][..]));
}

#[test]
fn an_entry_of_the_only_lore_book_cannot_be_sent_to_another() {
    use EntryAction::{Delete, Duplicate, Edit, MoveDown};
    let (runtime, _) = mill_book();
    for book in ["Kingdoms", "World"] {
        runtime.delete_preset(Kind::LoreBook, book).unwrap();
    }
    let alone = find(&fields_item(&runtime, Kind::LoreBook, Some("Mill")), "entries").value.entries[0].clone();
    assert_eq!(alone.actions, [Edit, Duplicate, MoveDown, Delete]);
}

#[test]
fn an_entry_hides_secondary_logic_unless_selective_and_shows_its_default_depth_and_triggers() {
    let (_, book) = mill_book();
    let entry = lore_entry_fields(&find(&book, "entries").value.value[1], &[]);
    assert!(!keys(&entry).contains(&"selective_logic"), "secondary logic shows only while selective is on");
    let shown = |key| find(&entry, key).value.display.clone();
    assert_eq!([shown("scan_depth"), shown("triggers")], ["Default", "All"]);
}

#[test]
fn a_lore_book_s_entries_follow_the_chosen_sort_ties_keeping_book_order() {
    use EntryAction::{CopyToBook, Delete, Duplicate, Edit, MoveToBook};
    let (_, runtime) = seeded(&config_value());
    let entries = json!([
        {"comment": "beta", "insertion_order": 5},
        {"keys": ["Alpha"], "insertion_order": 1},
        {"comment": "alpha", "insertion_order": 5},
        {"comment": "Gamma", "insertion_order": 3}
    ]);
    runtime.save_library_object(Kind::LoreBook, None, "Mill", &map(json!({"entries": entries}))).unwrap();
    let listed = || find(&fields_item(&runtime, Kind::LoreBook, Some("Mill")), "entries").value.clone();
    let order = |rows: &[ListEntry]| rows.iter().map(|row| row.index).collect::<Vec<_>>();
    assert_eq!(order(&listed().entries), [Some(0), Some(1), Some(2), Some(3), None], "book order by default");
    for (by, ascending, sorted) in [
        ("book_order", false, [3, 2, 1, 0]),
        ("comment", true, [1, 2, 0, 3]),
        ("comment", false, [3, 0, 1, 2]),
        ("insertion_order", true, [1, 3, 0, 2]),
        ("insertion_order", false, [0, 2, 3, 1]),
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
fn an_entry_s_depth_and_role_show_only_at_depth() {
    let after_position = |position: &str| {
        let value = json!({"position": position, "depth": 2, "role": "user"});
        let entry = lore_entry_fields(&value, &[]);
        let at = entry.iter().position(|field| field.key == "position").unwrap();
        let rows = entry[at + 1..].iter().take_while(|field| field.key != "scan_depth");
        rows.map(|field| (field.label.clone(), field.control, field.value.display.clone())).collect::<Vec<_>>()
    };
    let row = |label: &str, control, display: &str| (label.to_owned(), control, display.to_owned());
    assert_eq!(after_position("at_depth"), [row("Depth", Control::Number, "2"), row("Role", Control::Enum, "User")]);
    assert_eq!(after_position("before_examples"), []);
    let value = json!({"position": "at_depth"});
    let roles: Vec<&str> =
        find(&lore_entry_fields(&value, &[]), "role").options.iter().map(|option| option.label).collect();
    assert_eq!(roles, ["System", "User", "Assistant"]);
}

fn matching_entry() -> Vec<LibraryField<ItemValue>> {
    let value = json!({
        "selective": true, "selective_logic": "not_all", "scan_depth": 4, "case_sensitive": false,
        "match_whole_words": true, "character_filter": {"names": ["Aria"], "exclude": true},
        "triggers": ["swipe", "send"]
    });
    lore_entry_fields(&value, &["Aria".to_owned(), "Bram".to_owned()])
}

#[test]
fn an_entrys_secondary_logic_reads_as_its_board_row() {
    let entry = matching_entry();
    let logic = find(&entry, "selective_logic");
    assert_eq!((logic.label.as_str(), logic.value.display.as_str()), ("Secondary logic", "Not all secondary keys"));
    let labels: Vec<&str> = logic.options.iter().map(|option| option.label).collect();
    assert_eq!(labels, ["Any secondary key", "All secondary keys", "No secondary key", "Not all secondary keys"]);
}

#[test]
fn an_entrys_character_filter_reads_as_its_board_rows() {
    let entry = matching_entry();
    let names = find(&entry, "character_filter.names");
    assert_eq!(names.value.value, json!(["Aria"]));
    let rows: Vec<(Option<usize>, &str, &str, &[EntryAction])> = (names.value.entries.iter())
        .map(|row| (row.index, row.text.as_str(), row.title.as_str(), row.actions.as_slice()))
        .collect();
    let expected =
        [(Some(0), "Aria", "Character 1", &[EntryAction::Remove][..]), (None, ADD_CHARACTER, "Character 2", &[])];
    assert_eq!(rows, expected);
    assert_eq!(find(&entry, "character_filter.exclude").value.display, "[x]");
}

#[test]
fn an_entrys_triggers_read_as_checkboxes_in_the_options_order() {
    let entry = matching_entry();
    let kinds = find(&entry, "triggers");
    assert_eq!(kinds.value.display, "Send, Swipe");
    let boxes: Vec<(&str, &str)> =
        kinds.value.entries.iter().map(|row| (row.checkbox.as_str(), row.text.as_str())).collect();
    assert_eq!(boxes, [("[x]", "Send"), ("[x]", "Swipe")]);
}

#[test]
fn every_ui_field_is_labeled_and_described() {
    let described = |field: &ViewField<()>| field.description.is_some_and(|text| !text.is_empty());
    assert!(ui_fields().iter().all(|field| !field.label.is_empty() && described(field)));
}

#[test]
fn every_ui_option_saves_as_a_ui_preference() {
    let mut config = ashyo::config::Config::default();
    for field in ui_fields() {
        let values: Vec<Value> = match (field.control, field.options.as_slice()) {
            (Control::Number, _) => vec![json!(0), json!(12)],
            (_, []) => vec![json!(true), json!(false)],
            (_, options) => options.iter().map(|option| json!(option.value)).collect(),
        };
        for value in values {
            config.update_ui(&map(json!({field.key: value.clone()}))).unwrap();
            assert_eq!(config.to_value()["ui"].get(field.key).unwrap_or(&value), &value);
        }
    }
}

#[test]
fn an_unknown_library_item_is_refused() {
    let (_, runtime) = seeded(&config_value());
    let error = runtime.library_item(Kind::Persona, Some("Nobody")).unwrap_err();
    assert_eq!(error.to_string(), "No persona is named \"Nobody\".");
}

fn routed_to_work() -> ChatSettings {
    let (_, runtime) = seeded(&config_value());
    let id = chat(&runtime, "Router");
    let patch = settings_patch!(connection_overrides: map(json!({"model": "m/two", "account": "Work"})));
    runtime.update_chat_settings(&id, &patch).unwrap();
    stage_account(&runtime, openrouter::KEY, "Work", "work-key");
    runtime.chat_settings(&id).unwrap()
}

#[test]
fn a_chats_account_field_carries_its_override_and_the_presets_account() {
    let settings = routed_to_work();
    let expected = [
        "account",
        "model",
        "model_providers",
        "model_quantizations",
        "allow_fallback_providers",
        "context_size",
        "context_size_auto_update",
    ];
    assert_eq!(keys(&settings.connection), expected);
    let account = find(&settings.connection, "account");
    assert_eq!((account.label.as_str(), account.control), ("Account", Control::Account));
    let value = &account.value;
    assert_eq!(
        (&value.value, value.overridden, value.display.as_str(), value.base_display.as_str()),
        (&json!("Work"), true, "Work", "Personal")
    );
    let known = CredentialRow::Known { account: "Work".to_owned(), has_key: true };
    assert_eq!(settings.connection_credential, Some(known));
}

#[test]
fn a_chats_model_field_is_a_picker_carrying_its_override_and_the_presets_model() {
    let settings = routed_to_work();
    let model = find(&settings.connection, "model");
    assert_eq!(model.control, Control::ModelPicker);
    let value = &model.value;
    assert_eq!((&value.value, value.base_display.as_str(), value.overridden), (&json!("m/two"), "m/one", true));
}

fn precise_chat() -> ChatSettings {
    let (_, runtime) = seeded(&config_value());
    let id = chat(&runtime, "Local");
    let patch = settings_patch!(
        sampler_preset: Patch::Set("Precise".to_owned()),
        sampler_overrides: map(json!({"temperature": 0.7})),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    runtime.chat_settings(&id).unwrap()
}

#[test]
fn a_chats_sampler_preset_is_listed_among_its_protocols() {
    let settings = precise_chat();
    assert_eq!(settings.sampler_preset.as_deref(), Some("Precise"));
    assert_eq!(settings.sampler_presets, ["Precise"]);
}

#[test]
fn a_chats_sampler_fields_carry_the_presets_value_and_the_override() {
    let settings = precise_chat();
    let temperature = find(&settings.samplers, "temperature");
    let bounds = (temperature.min, temperature.max, temperature.step);
    assert_eq!(bounds, (None, None, Some(Number::Real(0.01))), "KoboldCPP bounds no temperature");
    let value = &temperature.value;
    assert_eq!((&value.value, value.base_display.as_str(), value.overridden), (&json!(0.7), "1.0", true));
    let banned = find(&settings.samplers, "banned_tokens");
    assert_eq!((banned.label.as_str(), banned.control), ("Banned tokens/strings", Control::BannedTokens));
    let value = &banned.value;
    assert_eq!((&value.value, value.base_display.as_str(), value.overridden), (&json!([]), "None", false));
}

#[test]
fn a_library_sampler_field_displays_its_value() {
    let (_, runtime) = seeded(&config_value());
    let library = samplers_item(&runtime, Kind::TextCompletions);
    let temperature = find(&library, "temperature");
    assert_eq!((&temperature.value.value, temperature.value.display.as_str()), (&json!(1.0), "1.0"));
}

fn neutral_router() -> ChatSettings {
    let (_, runtime) = seeded(&config_value());
    let id = chat(&runtime, "Router");
    let patch = settings_patch!(
        system_prompt_preset: Patch::Set("Neutral".to_owned()),
        system_prompt: Patch::Set("Be terse.".to_owned()),
        persona: Some("Ada".to_owned()),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    runtime.chat_settings(&id).unwrap()
}

#[test]
fn a_chats_settings_name_its_selections() {
    let settings = neutral_router();
    let connection =
        (settings.connection_preset.as_deref(), settings.connection_provider, settings.connection_protocol);
    assert_eq!(connection, (Some("Router"), Some(openrouter::KEY), Some(Protocol::ChatCompletions)));
    let prompts = (
        settings.context_template.as_str(),
        settings.instruct_template.as_str(),
        settings.system_prompt_preset.as_deref(),
        settings.system_prompt_default.as_str(),
        settings.system_prompt.as_deref(),
    );
    assert_eq!(prompts, ("Default", "Raw role labels", Some("Neutral"), "Be brief.", Some("Be terse.")));
    assert_eq!((settings.persona.as_str(), settings.character.as_str()), ("Ada", "Assistant"));
}

#[test]
fn a_chats_settings_list_the_choices() {
    let settings = neutral_router();
    let named = (&settings.personas[..], &settings.system_prompts[..], &settings.context_templates[..]);
    assert_eq!(
        named,
        (
            &["Ada".to_owned(), "User".to_owned()][..],
            &["Default".to_owned(), "Neutral".to_owned()][..],
            &["Default".to_owned(), "Story".to_owned()][..]
        )
    );
    let presets: Vec<_> = (settings.connection_presets.iter())
        .map(|preset| (preset.name.as_str(), preset.provider, preset.protocol))
        .collect();
    assert_eq!(
        presets,
        [("Local", koboldcpp::KEY, Protocol::TextCompletions), ("Router", openrouter::KEY, Protocol::ChatCompletions)]
    );
    let protocols = [NamedOption { value: Protocol::ChatCompletions, name: "Chat Completions" }];
    assert_eq!(settings.connection_protocols, protocols);
    assert!(settings.instruct_templates.contains(&"Plain".to_owned()));
}

#[test]
fn a_context_template_text_field_has_no_bounds_and_shows_none_when_empty() {
    let settings = neutral_router();
    let start = find(&settings.context_template_fields, "chat_start");
    assert_eq!((start.min, start.max, start.step), (None, None, None));
    let value = ItemValue { value: json!(""), display: "None".to_owned(), entries: Vec::new(), choices: None };
    assert_eq!(start.value, value);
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
    let content = Arc::new(content.into());
    let model = ModelReply { provider, model, completion_tokens: 3, timing, ..ModelReply::default() };
    let (time_created, base) = (ts("2026-08-02T10:02:00.000000Z"), bundle::message("m", Role::Assistant, "Assistant"));
    Message { id, time_created, content, reply: Some(Box::new(model)), ..base }
}

fn turn(id: Uuid, messages: Vec<Message>) -> Turn {
    let active = messages.len() as u16 - 1;
    Turn { id, time_created: ts("2026-08-02T10:01:00.000000Z"), ..bundle::turn("t", messages, active) }
}

fn closed(runtime: &Runtime, turns: Vec<Turn>) -> String {
    let id = runtime.create_chat(false);
    runtime.rename_chat(&id, "Tea").unwrap();
    runtime.with_chat(&id, |chat| turns.into_iter().for_each(|turn| chat.register_turn(turn))).unwrap();
    runtime.close_chat(&id).unwrap();
    assert_eq!(runtime.flush(), Vec::<String>::new());
    id
}

#[test]
fn a_chat_view_lists_its_path_s_turns_and_their_active_message() {
    let [t1, t2, m1, m2, m3] = ["t1", "t2", "m1", "m2", "m3"].map(uuid);
    let (_, runtime) = seeded(&config_value());
    let turns = vec![turn(t1, vec![human(m1, "Hello.")]), turn(t2, vec![model(m2, "Hi."), model(m3, "Hey.")])];
    let c1 = closed(&runtime, turns);
    runtime.open_chat(&c1).unwrap();
    let view = runtime.chat_view(&c1).unwrap();
    assert_eq!((view.name.as_str(), view.temporary), ("Tea", false));
    let [first, second] = &Vec::from(view.turns)[..] else { panic!("two turns on the path") };
    assert_eq!(
        (first.id, first.index, first.hidden, first.active_message, first.message_count()),
        (t1, 0, false, Some(0), 1)
    );
    assert_eq!((second.id, second.index, second.active_message, second.message_count()), (t2, 1, Some(1), 2));
}

type TreeRow = (Uuid, Option<Uuid>, String, Option<String>);

struct Treed {
    runtime: Runtime,
    c1: String,
    fork: String,
}

fn treed() -> Treed {
    let [t0, t1, t2, t3, x1, m0, m1, m2, m3, m4, m5] =
        ["t0", "t1", "t2", "t3", "x1", "m0", "m1", "m2", "m3", "m4", "m5"].map(uuid);
    let (_, runtime) = seeded(&config_value());
    let mut empty = turn(t0, vec![human(m0, "unused")]);
    empty.alternates.clear();
    empty.active_message = None;
    empty.time_created = ts("2026-08-02T10:05:00.000000Z");
    let turns = vec![
        turn(t1, vec![human(m1, "Hello,\n\n  there.")]),
        turn(t2, vec![model(m2, "Hi."), model(m3, "Hey.")]),
        turn(t3, vec![human(m4, "Tell me a story.")]),
    ];
    let c1 = closed(&runtime, turns);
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
    Treed { runtime, c1, fork }
}

fn tree_rows(runtime: &Runtime, id: &str) -> (Vec<TreeRow>, Option<Uuid>) {
    let tree = runtime.tree_view(id).unwrap();
    let id = |at: usize| tree.turns[at].id;
    let turns = (tree.turns.iter())
        .map(|turn| (turn.id, turn.parent.map(id), turn.content.to_string(), turn.label.clone()))
        .collect();
    (turns, tree.leaf.map(id))
}

fn tree_row(id: &str, parent: Option<&str>, content: &str, label: Option<&str>) -> TreeRow {
    (uuid(id), parent.map(uuid), content.to_owned(), label.map(str::to_owned))
}

#[test]
fn the_tree_lists_every_branch_and_the_leaf() {
    let Treed { runtime, c1, .. } = treed();
    let expected = vec![
        tree_row("t1", None, "Hello,\n\n  there.", None),
        tree_row("t2", Some("t1"), "Hey.", Some("first reply")),
        tree_row("t3", Some("t2"), "Tell me a story.", None),
        tree_row("x1", Some("t1"), "Something else.", None),
        tree_row("t0", Some("x1"), "", None),
    ];
    assert_eq!(tree_rows(&runtime, &c1), (expected, Some(uuid("t0"))));
}

#[test]
fn each_turn_of_the_tree_holds_its_active_messages_own_text() {
    let Treed { runtime, c1, .. } = treed();
    let tree = runtime.tree_view(&c1).unwrap();
    let shared = runtime.with_chat(&c1, |chat| {
        (tree.turns.iter().zip(chat.turns.iter())).all(|(view, turn)| match turn.active() {
            Some(message) => Arc::ptr_eq(&view.content, &message.content),
            None => view.content.is_empty(),
        })
    });
    assert!(shared.unwrap(), "not a copy");
}

#[test]
fn a_tree_turn_without_messages_has_no_role_and_the_turns_own_creation() {
    let Treed { runtime, c1, .. } = treed();
    let tree = runtime.tree_view(&c1).unwrap();
    assert_eq!((tree.turns[0].role, tree.turns[4].role), (Some(Role::User), None));
    let bare = &tree.turns[4];
    assert_eq!(
        (bare.time_created, bare.time_modified, bare.message_count, bare.provider),
        (ts("2026-08-02T10:05:00.000000Z"), None, 0, None)
    );
}

#[test]
fn a_trees_replies_name_their_provider_and_model_once_in_its_table() {
    let Treed { runtime, c1, .. } = treed();
    let tree = runtime.tree_view(&c1).unwrap();
    let reply = &tree.turns[1];
    assert_eq!(
        (&tree.names[..], reply.provider, reply.model),
        (&["KoboldCPP".to_owned(), "tiny".to_owned()][..], Some(0), Some(1))
    );
}

#[test]
fn a_forks_tree_lists_its_path_alone_and_a_chat_not_loaded_has_none() {
    let Treed { runtime, fork, .. } = treed();
    let expected = vec![
        tree_row("t1", None, "Hello,\n\n  there.", None),
        tree_row("x1", Some("t1"), "Something else.", Some("the other way")),
    ];
    assert_eq!(tree_rows(&runtime, &fork), (expected, Some(uuid("x1"))));
    assert!(matches!(runtime.tree_view("nope"), Err(Error::ChatNotLoaded)));
}

#[test]
fn a_cut_keeps_its_branch_in_its_place_among_its_siblings() {
    let (_, runtime) = seeded(&config_value());
    let id = runtime.create_chat(false);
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
    let (_, runtime) = seeded(&config_value());
    let id = runtime.create_chat(true);
    let view = runtime.chat_view(&id).unwrap();
    assert!(view.temporary && view.turns.is_empty());
    assert!(matches!(runtime.chat_view("nope"), Err(Error::ChatNotLoaded)));
}

#[test]
fn a_local_chat_shows_its_address_port_account_and_window_fields() {
    let (_, runtime) = seeded(&config_value());
    let local = runtime.chat_settings(&chat(&runtime, "Local")).unwrap();
    let fields = &local.connection;
    assert_eq!(keys(fields), ["address", "port", "account", "context_size", "context_size_auto_update"]);
    let auto_update = find(fields, "context_size_auto_update");
    assert_eq!((auto_update.control, auto_update.label.as_str()), (Control::Boolean, "Auto-update on connect"));
    assert_eq!(auto_update.value.value, json!(false));
}

#[test]
fn an_openrouter_chat_shows_its_quantizations_providers_and_fallback() {
    let (_, runtime) = seeded(&config_value());
    let router = runtime.chat_settings(&chat(&runtime, "Router")).unwrap();
    let fields = &router.connection;
    let quantizations = find(fields, "model_quantizations");
    let values: Vec<&str> = quantizations.options.iter().map(|option| option.value.as_str()).collect();
    let expected = ["int4", "int8", "fp4", "mxfp4", "nvfp4", "fp6", "fp8", "mxfp8", "fp16", "bf16", "fp32", "unknown"];
    assert_eq!((quantizations.control, values), (Control::MultiSelect, expected.to_vec()));
    let providers = find(fields, "model_providers");
    assert_eq!((providers.control, providers.options.is_empty()), (Control::ModelProviderPicker, true));
    assert_eq!(find(fields, "allow_fallback_providers").value.value, json!(true));
}

#[test]
fn a_saved_routing_preset_shows_its_routing() {
    let (_, runtime) = seeded(&config_value());
    let values = map(json!({
        "provider": "openrouter",
        "protocol": "chat_completions",
        "model_providers": ["chutes"],
        "allow_fallback_providers": false
    }));
    let name = runtime.save_library_object(Kind::Connection, None, "Routing preset", &values).unwrap();
    let LibraryItem::Connection(item) = runtime.library_item(Kind::Connection, Some(&name)).unwrap() else { panic!() };
    let providers = find(&item.groups, "model_providers");
    assert_eq!((&providers.value.value, providers.value.display.as_str()), (&json!(["chutes"]), "chutes"));
    assert!(item.groups.iter().any(|group| group.title == "Routing"));
}

#[test]
fn context_template_fields_mark_their_protocol() {
    let (_, runtime) = seeded(&config_value());
    let settings = runtime.chat_settings(&runtime.create_chat(false)).unwrap();
    let marked = |key| find(&settings.context_template_fields, key).extra;
    assert_eq!(marked("chat_start"), Some(Protocol::TextCompletions));
    assert_eq!(marked("squash_system_messages"), Some(Protocol::ChatCompletions));
}
