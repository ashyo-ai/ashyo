use std::fs;

use ashyo::config::{Config, Error, Kind, Protocol};
use ashyo::runtime;
use serde_json::{Map, Value, json};

use crate::json::map;
use crate::scratch;

fn without(mut fields: Map<String, Value>, keys: &[&str]) -> Map<String, Value> {
    fields.retain(|key, _| !keys.contains(&key.as_str()));
    fields
}

fn import(config: &mut Config, file: &Value) -> Result<(Kind, String), Error> {
    config.import_item("item", file.to_string().as_bytes(), false).map(|imported| (imported.kind, imported.name))
}

pub(crate) fn refusal(file: &Value) -> String {
    let mut config = Config::default();
    let error = import(&mut config, file).unwrap_err();
    assert!(error.is_refusal(), "{error}");
    assert_eq!(config, Config::default(), "a refused file changes nothing");
    runtime::Error::from(error).to_string()
}

#[test]
fn every_kind_exports_its_full_fields_and_imports_back_under_a_free_name() {
    let mut config = Config::default();
    let local = json!({"provider": "koboldcpp", "protocol": "text_completions", "account": "Work", "port": 5001});
    config.create_item(Kind::Connection, None, "Local", &map(local)).unwrap();
    config.create_item(Kind::ChatCompletions, None, "Warm", &map(json!({"temperature": 1.5}))).unwrap();
    config.create_item(Kind::TextCompletions, None, "Cold", &map(json!({"top_k": 5}))).unwrap();
    config.update_item(Kind::Persona, "User", &map(json!({"display_name": "Mike"}))).unwrap();
    let entry = json!({"keys": ["mill"], "priority": 2, "automation_id": "mill-fire", "content": "It burned.",
                       "character_filter": {"names": ["Aria"], "exclude": true}, "triggers": ["swipe"]});
    let world = json!({"entries": [entry]});
    config.create_item(Kind::LoreBook, None, "World", &map(world)).unwrap();
    let hide = json!({"global": true, "pattern": "/\\[stats\\]/g", "trim_strings": ["{{char}}"],
                      "applies_to": ["replies", "reasoning"], "mode": "display_only", "max_depth": 2});
    config.create_item(Kind::RegexScript, None, "Hide", &map(hide)).unwrap();
    let items = [
        (Kind::Connection, "Local"),
        (Kind::ChatCompletions, "Warm"),
        (Kind::TextCompletions, "Cold"),
        (Kind::SystemPrompt, "Default"),
        (Kind::ContextTemplate, "Default"),
        (Kind::InstructTemplate, "ChatML"),
        (Kind::Persona, "User"),
        (Kind::Character, "Assistant"),
        (Kind::LoreBook, "World"),
        (Kind::RegexScript, "Hide"),
    ];
    for (kind, name) in items {
        let text = config.export_item(kind, name).unwrap();
        assert!(text.starts_with("{\n  \"version\": 0,\n  \"kind\": "), "pretty-printed: {text}");
        let file: Value = serde_json::from_str(&text).unwrap();
        let fields = config.current_fields(kind, Some(name)).unwrap();
        let mut head = json!({"version": 0, "kind": kind.file_kind()});
        head.as_object_mut().unwrap().extend(without(fields.clone(), &["account"]));
        if kind != Kind::Connection {
            assert_eq!(file, head, "every field of the {kind}");
        }
        let imported = config.import_item(name, text.as_bytes(), false).unwrap();
        assert_eq!((imported.kind, &imported.name), (kind, &format!("{name} (2)")));
        let copy = config.current_fields(kind, Some(&imported.name)).unwrap();
        assert_eq!(without(copy, &["name", "account"]), without(fields, &["name", "account"]), "{kind}");
    }
    let preset = serde_json::from_str::<Value>(&config.export_item(Kind::Connection, "Local").unwrap()).unwrap();
    let keys: Vec<&str> = preset.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            "version",
            "kind",
            "name",
            "provider",
            "protocol",
            "address",
            "port",
            "context_size",
            "context_size_auto_update"
        ],
        "a preset's own provider's fields, no account"
    );
    let copy = config.connection_presets.iter().find(|preset| preset.name == "Local (2)").unwrap();
    assert_eq!((copy.account.as_deref(), copy.port, copy.protocol), (None, Some(5001), Protocol::TextCompletions));
    let mike = config.personas.iter().find(|persona| persona.name == "User (2)").unwrap();
    assert_eq!(mike.display_name, "Mike", "the display name travels and keeps through the suffix");
}

#[test]
fn an_imported_book_numbers_its_entries_without_a_uid_past_its_highest() {
    let mut config = Config::default();
    let file = json!({"version": 0, "kind": "lore_book", "name": "World", "entries": [{}, {"uid": 4}, {}]});
    config.import_item("World", file.to_string().as_bytes(), false).unwrap();
    let book = config.lore_book("World").unwrap();
    let uids: Vec<i64> = book.entries.iter().map(|entry| entry.uid).collect();
    assert_eq!((uids, book.next_uid), (vec![5, 4, 6], 7));
}

#[test]
fn an_item_file_is_refused_for_anything_its_export_would_not_write() {
    let invalid = Config::default().import_item("item", b"{\"kind\": ", false).unwrap_err();
    assert_eq!(invalid.to_string(), "Not a valid item file.");
    assert_eq!(refusal(&json!({"kind": "lorebook", "name": "Lore"})), "Unknown item kind \"lorebook\".");
    for (version, named) in [(json!(1), "1"), (json!("0"), "\"0\"")] {
        let file = json!({"version": version, "kind": "persona", "name": "Ada", "description": ""});
        assert_eq!(refusal(&file), format!("Unsupported item file version {named}."));
    }
    assert_eq!(
        refusal(&json!({"kind": "persona", "name": "Ada", "description": "", "colour.hue": "red"})),
        "Unknown key \"colour.hue\" in this persona."
    );
    assert_eq!(
        refusal(&json!({"kind": "context_template", "name": "Rows", "rows": [{"section": "persona", "bogus": 1}]})),
        "Unknown key \"bogus\" in this context template."
    );
    assert_eq!(refusal(&json!({"kind": "persona", "name": "Ada"})), "Missing key \"description\" in this persona.");
    assert_eq!(
        refusal(&json!({"kind": "context_template", "name": "Rows", "rows": [{"prefix": "x"}]})),
        "Missing key \"section\" in this context template."
    );
    let preset = json!({"kind": "connection_preset", "name": "Local", "provider": "koboldcpp"});
    assert_eq!(refusal(&preset.clone()), "Missing key \"protocol\" in this connection preset.");
    let mut preset = preset;
    preset["protocol"] = json!("text_completions");
    for (key, value) in [("account", json!("Work")), ("api_key", json!("sk-1")), ("model", json!("m"))] {
        let mut file = preset.clone();
        file[key] = value;
        assert_eq!(refusal(&file), format!("Unknown key \"{key}\" in this connection preset."));
    }
    assert_eq!(refusal(&json!({"kind": "system_prompt", "name": "  "})), "Name is required.");
    let greetings = vec!["Hi."; 65_536];
    let character = json!({"kind": "character", "name": "Nyx", "description": "", "greetings": greetings});
    assert_eq!(refusal(&character), "Greetings can hold at most 65535 entries.");
    assert_eq!(
        refusal(&json!({"kind": "chat_completions_sampler_preset", "name": "Hot", "temperature": 5})),
        "Temperature must be between 0.0 and 2.0."
    );
}

#[test]
fn an_absent_field_takes_its_type_s_default_and_a_display_name_the_file_s_own_name() {
    let mut config = Config::default();
    config.create_item(Kind::Character, None, "Nyx", &map(json!({"description": "A courier."}))).unwrap();
    let character = json!({"kind": "character", "name": " Nyx ", "description": "Cat."});
    assert_eq!(import(&mut config, &character).unwrap(), (Kind::Character, "Nyx (2)".to_owned()));
    let nyx = config.characters.iter().find(|character| character.name == "Nyx (2)").unwrap();
    assert_eq!((nyx.display_name.as_str(), nyx.personality.as_str()), ("Nyx", ""), "the file's own name");
    import(&mut config, &json!({"kind": "context_template", "name": "Bare"})).unwrap();
    let bare = config.context_templates.iter().find(|template| template.name == "Bare").unwrap();
    assert!(bare.rows.is_empty(), "the type's default, not the built-in's");
}

#[test]
fn a_book_or_script_list_travels_by_name_and_drops_a_name_nothing_has() {
    let mut config = Config::default();
    config.create_item(Kind::LoreBook, None, "World", &Map::new()).unwrap();
    config.create_item(Kind::RegexScript, None, "World", &Map::new()).unwrap();
    let lists = [(Kind::Character, "lore_books"), (Kind::Persona, "lore_books"), (Kind::Character, "regex_scripts")];
    for (kind, list) in lists {
        let file = |names: Value| json!({"kind": kind.file_kind(), "name": "Nyx", "description": "", list: names});
        let names = |config: &Config, name: &str| -> Vec<String> {
            let fields = config.current_fields(kind, Some(name)).unwrap();
            serde_json::from_value(fields[list].clone()).unwrap()
        };
        let (_, name) = import(&mut config, &file(json!(["World"]))).unwrap();
        assert_eq!(names(&config, &name), ["World"]);
        let (_, name) = import(&mut config, &file(json!(["Elsewhere", "World"]))).unwrap();
        assert_eq!(names(&config, &name), ["World"], "the {kind:?} arrives without the {list} it names alone");
    }
}

#[test]
fn the_runtime_writes_an_export_through_a_temporary_file_of_its_own() {
    let (paths, runtime) = scratch::prepared("item-file");
    fs::create_dir_all(paths.data_dir()).unwrap();
    let path = paths.data_dir().join("User.json");
    let planted = paths.data_dir().join("User.tmp");
    fs::write(&planted, "Mine.").unwrap();
    runtime.export_item(Kind::Persona, "User", &path).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(text, runtime.config().export_item(Kind::Persona, "User").unwrap());
    assert_eq!(fs::read_to_string(&planted).unwrap(), "Mine.", "a sibling the export does not own is left alone");
    let names = fs::read_dir(paths.data_dir()).unwrap().map(|entry| entry.unwrap().file_name());
    let left: Vec<_> = names.filter(|name| name.to_string_lossy().ends_with(".tmp")).collect();
    assert_eq!(left, ["User.tmp"], "no temporary file left");
    let longest = paths.data_dir().join(format!("{}.json", "é".repeat(125)));
    runtime.export_item(Kind::Persona, "User", &longest).unwrap();
    assert_eq!(fs::read_to_string(&longest).unwrap(), text, "a file name of 255 bytes");
}
