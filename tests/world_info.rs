use ashyo::config::{
    Config, Error, GenerationType, ImportedItem, Kind, LoreEntry, LorePosition, LoreRole, SelectiveLogic,
};
use serde_json::{Map, Value, json};

use crate::json::changed;
use crate::logs;
use crate::scratch;

pub(crate) fn import(config: &mut Config, stem: &str, file: &Value) -> ImportedItem {
    config.import_item(stem, file.to_string().as_bytes()).unwrap()
}

fn read(file: &Value) -> (Vec<LoreEntry>, Option<String>) {
    let mut config = Config::default();
    let imported = import(&mut config, "Book", file);
    (config.lore_book(&imported.name).unwrap().entries.clone(), imported.notice)
}

#[test]
fn a_world_info_file_imports_as_a_lore_book_named_after_its_file() {
    let harbor = json!({
        "uid": 12, "key": ["harbor", "/dock/i"], "keysecondary": ["fog"], "comment": "Harbor",
        "content": "Fog rolls in.\r\nAlways.", "constant": true, "selective": true, "selectiveLogic": 2,
        "addMemo": true, "order": 40, "position": 4, "depth": 6, "role": 1, "disable": true, "ignoreBudget": true,
        "excludeRecursion": true, "preventRecursion": true, "delayUntilRecursion": 2, "probability": 35,
        "useProbability": true, "outletName": "sea", "group": "Places", "groupOverride": true, "groupWeight": 250,
        "scanDepth": 3, "caseSensitive": true, "matchWholeWords": false, "useGroupScoring": true,
        "automationId": "fog", "sticky": 2, "cooldown": 1, "delay": 5, "matchPersonaDescription": true,
        "matchCharacterDescription": true, "matchCharacterPersonality": true, "matchScenario": true,
        "vectorized": false, "matchCharacterDepthPrompt": false, "matchCreatorNotes": false, "displayIndex": 0,
        "characterFilter": {"isExclude": true, "names": ["Mara"], "tags": []},
        "triggers": ["normal", "regenerate", "quiet"], "extensions": {"weight": 1}
    });
    let file = json!({"entries": {"12": harbor}, "originalData": {"name": "Card"}});
    let mut config = Config::default();
    let imported = import(&mut config, "Eldoria", &file);
    let notice = Some("Imported lore book Eldoria.".to_owned());
    assert_eq!(imported, ImportedItem { kind: Kind::LoreBook, name: "Eldoria".to_owned(), notice });
    let harbor = json!({
        "uid": 12, "comment": "Harbor", "keys": ["harbor", "/dock/i"], "secondary_keys": ["fog"], "selective": true,
        "selective_logic": "not_any", "constant": true, "enabled": false, "insertion_order": 40, "priority": 40,
        "probability": 35, "exclude_recursion": true, "prevent_recursion": true, "delay_until_recursion": 2,
        "group": "Places", "group_override": true, "group_weight": 250, "use_group_scoring": true, "sticky": 2,
        "cooldown": 1, "delay": 5, "ignore_budget": true, "position": "at_depth", "depth": 6, "role": "user",
        "outlet_name": "sea", "scan_depth": 3, "case_sensitive": true, "match_whole_words": false,
        "match_character_description": true, "match_character_personality": true, "match_scenario": true,
        "match_persona_description": true, "character_filter": {"names": ["Mara"], "exclude": true},
        "triggers": ["send", "swipe"], "automation_id": "fog", "content": "Fog rolls in.\nAlways."
    });
    let entries: Vec<Value> = config.lore_book("Eldoria").unwrap().entries.iter().map(changed).collect();
    assert_eq!(entries, [harbor], "its order is its priority too");
    let blank = import(&mut config, " ", &file);
    assert_eq!(blank.name, "Lore book", "a file named only by its extension");
    let again = import(&mut config, "Eldoria", &file);
    assert_eq!(
        (again.name.as_str(), again.notice.as_deref()),
        ("Eldoria (2)", Some("Imported lore book Eldoria (2)."))
    );
}

#[test]
fn numbered_positions_and_logics_map_to_their_names_with_the_author_s_note_at_depth_4_as_system() {
    let entries: Map<String, Value> = (0..8)
        .map(|n| (n.to_string(), json!({"uid": n, "position": n, "depth": 9, "role": 2, "selectiveLogic": n % 4})))
        .collect();
    let (entries, _) = read(&json!({"entries": entries}));
    let mapped: Vec<_> =
        entries.iter().map(|entry| (entry.position, entry.depth, entry.role, entry.selective_logic)).collect();
    let (system, assistant) = (LoreRole::System, LoreRole::Assistant);
    assert_eq!(
        mapped,
        [
            (LorePosition::BeforeChar, 9, assistant, SelectiveLogic::AndAny),
            (LorePosition::AfterChar, 9, assistant, SelectiveLogic::NotAll),
            (LorePosition::AtDepth, 4, system, SelectiveLogic::NotAny),
            (LorePosition::AtDepth, 4, system, SelectiveLogic::AndAll),
            (LorePosition::AtDepth, 9, assistant, SelectiveLogic::AndAny),
            (LorePosition::BeforeExamples, 9, assistant, SelectiveLogic::NotAll),
            (LorePosition::AfterExamples, 9, assistant, SelectiveLogic::NotAny),
            (LorePosition::Outlet, 9, assistant, SelectiveLogic::AndAll),
        ]
    );
}

#[test]
fn entries_keep_their_display_order_then_uid_and_their_uid_while_it_is_free() {
    let file = json!({"entries": {
        "a": {"uid": 5, "displayIndex": 2, "comment": "five"},
        "b": {"uid": 3, "displayIndex": 2, "comment": "three"},
        "c": {"uid": 9, "displayIndex": 0, "comment": "nine"},
        "d": {"comment": "neither"},
        "e": {"uid": 1, "comment": "one"},
        "f": {"uid": 3, "displayIndex": 4, "comment": "three again"}
    }});
    let (entries, _) = read(&file);
    let order: Vec<_> = entries.iter().map(|entry| (entry.comment.as_str(), entry.uid)).collect();
    let rule = "a missing display index reads as the uid, an entry with neither goes last, and a uid already taken \
                gives way to the book's next";
    assert_eq!(
        order,
        [("nine", 9), ("one", 1), ("three", 3), ("five", 5), ("three again", 10), ("neither", 11)],
        "{rule}"
    );
}

#[test]
fn a_world_info_entry_reads_a_wrong_value_as_its_new_entry_value() {
    let file = json!({"entries": {"0": {
        "constant": "yes", "selectiveLogic": "x", "depth": -3, "role": 7, "scanDepth": 4000, "caseSensitive": "yes",
        "characterFilter": [], "triggers": "normal", "outletName": 3
    }}});
    let (entries, _) = read(&file);
    let read = LoreEntry { priority: Some(100), depth: 0, scan_depth: Some(1000), ..LoreEntry::default() };
    assert_eq!(entries, [read], "numbers clamped into range, every other value at its new-entry value");
}

#[test]
fn the_notice_counts_what_was_dropped_and_names_each_unknown_key_once() {
    let file = json!({"name": "Eldoria", "entries": {
        "0": {"vectorized": true, "matchCharacterDepthPrompt": true, "matchCreatorNotes": true,
              "triggers": ["impersonate"], "colour": 1},
        "1": {"vectorized": true, "characterFilter": {"isExclude": false, "names": [], "tags": ["t1"], "mode": 1},
              "colour": 2, "weight": 3},
        "2": {"vectorized": true, "characterFilter": {"names": ["Mara"], "tags": ["t1"]},
              "triggers": ["impersonate", "continue", "swipe", "regenerate"]},
        "3": {"characterFilter": {"isExclude": true, "tags": ["t2"]}, "triggers": ["impersonate"], "disable": true},
        "4": {"triggers": ["continue"]},
        "5": {"triggers": ["quiet"]},
        "6": {"triggers": ["impersonate", "quiet"]}
    }, "originalData": {}});
    let (entries, notice) = read(&file);
    let expected = "Imported lore book Book. Dropped vectorized matching on 3 entries, tag filters on 3 entries, \
                    Character's Note matching on 1 entry, creator's notes matching on 1 entry, impersonate \
                    triggers on 4 entries and continue triggers on 2 entries. Disabled 1 entry that fired only on \
                    impersonate, 1 entry that fired only on continue and 1 entry that fired only for tagged \
                    characters. Ignored unknown keys \"name\", \"colour\", \"characterFilter.mode\" and \"weight\".";
    assert_eq!(notice.as_deref(), Some(expected));
    let kept: Vec<_> = entries.iter().map(|entry| (entry.enabled, entry.triggers.clone())).collect();
    let rule = "an entry left firing on no kind or for every character by the drop is disabled, unless it already was, \
                and an entry with a quiet trigger is not counted as firing only on impersonate or continue";
    let disabled = (false, vec![]);
    let swipe = (true, vec![GenerationType::Swipe]);
    assert_eq!(
        kept,
        [disabled.clone(), disabled.clone(), swipe, disabled.clone(), disabled.clone(), disabled.clone(), disabled],
        "{rule}"
    );
    let (entries, notice) = read(&json!({"entries": {}, "extra": 1}));
    let lone = "Imported lore book Book. Ignored unknown key \"extra\".";
    assert_eq!((entries.len(), notice.as_deref()), (0, Some(lone)), "an empty book still imports");
}

#[test]
fn only_an_entries_object_makes_a_file_without_a_kind_world_info() {
    let error = Config::default().import_item("Book", json!({"entries": []}).to_string().as_bytes()).unwrap_err();
    assert!(matches!(error, Error::CardWithoutName), "the card importer's refusal: {error}");
}

#[test]
fn the_runtime_saves_an_import_and_logs_its_notice_in_full() {
    let (paths, runtime) = scratch::prepared("world-info");
    let mark = logs::mark();
    let file = json!({"entries": {"0": {"colour": 1}}});
    runtime.import_item("Eldoria", file.to_string().as_bytes()).unwrap();
    let logged = "INFO ashyo::runtime Imported library item LoreBook \"Eldoria\": Imported lore book Eldoria. \
                  Ignored unknown key \"colour\".";
    assert!(logs::lines_since(mark).iter().any(|line| line == logged), "{logged}");
    let saved = Config::load(&paths.config_file).unwrap();
    assert!(saved.lore_book("Eldoria").is_some(), "the import is saved in the config");
}
