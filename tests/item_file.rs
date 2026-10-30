use ashyo::config::{Config, Error, Kind, Protocol};
use ashyo::runtime;
use serde_json::{Map, Value, json};

use crate::json::map;
use crate::logs;
use crate::scratch;

fn without(mut fields: Map<String, Value>, keys: &[&str]) -> Map<String, Value> {
    fields.retain(|key, _| !keys.contains(&key.as_str()));
    fields
}

fn import(config: &mut Config, file: &Value) -> Result<(Kind, String), Error> {
    config.import_item(file.to_string().as_bytes()).map(|imported| (imported.kind, imported.name))
}

fn refusal(file: &Value) -> String {
    let mut config = Config::default();
    let error = import(&mut config, file).unwrap_err();
    assert!(error.is_refusal(), "{error}");
    assert_eq!(config, Config::default(), "a refused file changes nothing");
    runtime::Error::from(error).to_string()
}

fn exported() -> Config {
    let mut config = Config::default();
    let local = json!({"provider": "koboldcpp", "protocol": "text_completions", "account": "Work", "port": 5001});
    config.create_item(Kind::Connection, None, "Local", &map(local)).unwrap();
    config.create_item(Kind::ChatCompletions, None, "Warm", &map(json!({"temperature": 1.5}))).unwrap();
    config.create_item(Kind::TextCompletions, None, "Cold", &map(json!({"top_k": 5}))).unwrap();
    config.update_item(Kind::Persona, "User", &map(json!({"display_name": "Mike"}))).unwrap();
    let entry = json!({"keys": ["mill"], "content": "It burned.",
                       "character_filter": {"names": ["Aria"], "exclude": true}, "triggers": ["swipe"]});
    let world = json!({"entries": [entry]});
    config.create_item(Kind::LoreBook, None, "World", &map(world)).unwrap();
    config
}

fn reimported(config: &mut Config, kind: Kind, name: &str) -> String {
    let text = config.export_item(kind, name).unwrap();
    config.import_item(text.as_bytes()).unwrap().name
}

#[test]
fn every_kind_exports_its_full_fields_and_imports_back_under_a_free_name() {
    let mut config = exported();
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
        let imported = config.import_item(text.as_bytes()).unwrap();
        assert_eq!((imported.kind, &imported.name), (kind, &format!("{name} (2)")));
        let copy = config.current_fields(kind, Some(&imported.name)).unwrap();
        assert_eq!(without(copy, &["name", "account"]), without(fields, &["name", "account"]), "{kind}");
    }
}

#[test]
fn a_connection_preset_exports_its_own_providers_fields_and_imports_back_without_an_account() {
    let mut config = exported();
    let preset = serde_json::from_str::<Value>(&config.export_item(Kind::Connection, "Local").unwrap()).unwrap();
    let keys: Vec<&str> = preset.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys.join(" "),
        "version kind name provider protocol address port context_size context_size_auto_update"
    );
    let name = reimported(&mut config, Kind::Connection, "Local");
    let copy = config.connection_presets.iter().find(|preset| preset.name == name).unwrap();
    assert_eq!((copy.account.as_deref(), copy.port, copy.protocol), (None, Some(5001), Protocol::TextCompletions));
}

#[test]
fn a_display_name_travels_with_its_export_and_keeps_through_the_suffix() {
    let mut config = exported();
    let name = reimported(&mut config, Kind::Persona, "User");
    let copy = config.personas.iter().find(|persona| persona.name == name).unwrap();
    assert_eq!(copy.display_name, "Mike");
}

#[test]
fn an_imported_book_numbers_its_entries_without_a_uid_past_its_highest() {
    let mut config = Config::default();
    let file = json!({"version": 0, "kind": "lore_book", "name": "World", "entries": [{}, {"uid": 4}, {}]});
    config.import_item(file.to_string().as_bytes()).unwrap();
    let book = config.lore_book("World").unwrap();
    let uids: Vec<i64> = book.entries.iter().map(|entry| entry.uid).collect();
    assert_eq!((uids, book.next_uid), (vec![5, 4, 6], 7));
}

#[test]
fn an_item_file_is_refused_for_anything_its_export_would_not_write() {
    let invalid = Config::default().import_item(b"{\"kind\": ").unwrap_err();
    assert_eq!(invalid.to_string(), "Not a valid item file.");
    let preset =
        json!({"kind": "connection_preset", "name": "Local", "provider": "koboldcpp", "protocol": "text_completions"});
    let mut cases = vec![
        (json!({}), "Not a valid item file.".to_owned()),
        (json!({"kind": "lorebook", "name": "Lore"}), "Unknown item kind \"lorebook\".".to_owned()),
        (
            json!({"kind": "persona", "name": "Ada", "description": "", "colour.hue": "red"}),
            "Unknown key \"colour.hue\" in this persona.".to_owned(),
        ),
        (
            json!({"kind": "context_template", "name": "Rows", "rows": [{"section": "persona", "bogus": 1}]}),
            "Unknown key \"bogus\" in this context template.".to_owned(),
        ),
        (json!({"kind": "persona", "name": "Ada"}), "Missing key \"description\" in this persona.".to_owned()),
        (
            json!({"kind": "context_template", "name": "Rows", "rows": [{"prefix": "x"}]}),
            "Missing key \"section\" in this context template.".to_owned(),
        ),
        (
            json!({"kind": "connection_preset", "name": "Local", "provider": "koboldcpp"}),
            "Missing key \"protocol\" in this connection preset.".to_owned(),
        ),
        (json!({"kind": "system_prompt", "name": "  "}), "Name is required.".to_owned()),
        (
            json!({"kind": "chat_completions_sampler_preset", "name": "Hot", "temperature": 5}),
            "Temperature must be between 0.0 and 2.0.".to_owned(),
        ),
    ];
    for (version, named) in [(json!(1), "1"), (json!("0"), "\"0\"")] {
        let file = json!({"version": version, "kind": "persona", "name": "Ada", "description": ""});
        cases.push((file, format!("Unsupported item file version {named}.")));
    }
    for (key, value) in [("account", json!("Work")), ("api_key", json!("sk-1")), ("model", json!("m"))] {
        let mut file = preset.clone();
        file[key] = value;
        cases.push((file, format!("Unknown key \"{key}\" in this connection preset.")));
    }
    for (file, refused) in cases {
        assert_eq!(refusal(&file), refused, "{file}");
    }
}

#[test]
fn an_absent_field_takes_its_type_s_default_and_a_display_name_the_file_s_own_name() {
    let mut config = Config::default();
    config.create_item(Kind::Character, None, "Nyx", &map(json!({"description": "A courier."}))).unwrap();
    let character = json!({"kind": "character", "name": " Nyx ", "description": "Cat."});
    assert_eq!(import(&mut config, &character).unwrap(), (Kind::Character, "Nyx (2)".to_owned()));
    let nyx = config.characters.iter().find(|character| character.name == "Nyx (2)").unwrap();
    assert_eq!((nyx.display_name.as_str(), nyx.example_messages.len()), ("Nyx", 0), "the file's own name");
    import(&mut config, &json!({"kind": "context_template", "name": "Bare"})).unwrap();
    let bare = config.context_templates.iter().find(|template| template.name == "Bare").unwrap();
    assert!(bare.rows.is_empty(), "the type's default, not the built-in's");
}

#[test]
fn the_runtime_saves_an_import_and_logs_it() {
    let (memory, runtime) = scratch::prepared();
    let mark = logs::mark();
    let file = json!({"kind": "persona", "name": "Ada", "description": "Me."});
    runtime.import_item(file.to_string().as_bytes()).unwrap();
    let logged = "INFO ashyo::runtime Imported library item Persona \"Ada\"";
    assert!(logs::lines_since(mark).iter().any(|line| line == logged), "{logged}");
    let saved = Config::load(&memory).unwrap();
    assert!(saved.personas.iter().any(|persona| persona.name == "Ada"), "the import is saved in the config");
}
