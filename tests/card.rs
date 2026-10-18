use ashyo::config::{
    Character, Config, Error, GenerationType, Greeting, ImportedItem, Kind, LoreEntry, LorePosition, LoreRole,
    PatternMacros, RegexMode, RegexScript, RegexTarget, SelectiveLogic, carried_scripts,
};
use ashyo::runtime::{self};
use serde_json::{Map, Value, json};

use crate::json::map;
use crate::scratch;
use crate::staging::fixture;

fn character<'a>(config: &'a Config, name: &str) -> &'a Character {
    config.characters.iter().find(|character| character.name == name).unwrap()
}

fn import(body: &[u8]) -> (Config, String) {
    let mut config = Config::default();
    let name = config.import_character_card(body, false).unwrap().name;
    (config, name)
}

fn import_error(body: &[u8]) -> Error {
    Config::default().import_character_card(body, false).unwrap_err()
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for group in bytes.chunks(3) {
        let bits =
            group.iter().enumerate().fold(0u32, |bits, (index, &byte)| bits | u32::from(byte) << (16 - 8 * index));
        for index in 0..4 {
            if index <= group.len() {
                text.push(char::from(DIGITS[(bits >> (18 - 6 * index) & 63) as usize]));
            } else {
                text.push('=');
            }
        }
    }
    text
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut chunk = (data.len() as u32).to_be_bytes().to_vec();
    chunk.extend(kind);
    chunk.extend(data);
    chunk.extend([0; 4]);
    chunk
}

fn png_with_text(chunks: &[(&str, &[u8])]) -> Vec<u8> {
    let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
    png.extend(png_chunk(b"IHDR", &[0; 13]));
    for (keyword, text) in chunks {
        let mut data = keyword.as_bytes().to_vec();
        data.push(0);
        data.extend(*text);
        png.extend(png_chunk(b"tEXt", &data));
    }
    png.extend(png_chunk(b"IEND", &[]));
    png
}

fn png_card(cards: &[(&str, &[u8])]) -> Vec<u8> {
    let encoded: Vec<(&str, String)> = cards.iter().map(|(keyword, json)| (*keyword, base64(json))).collect();
    let chunks: Vec<(&str, &[u8])> = encoded.iter().map(|(keyword, text)| (*keyword, text.as_bytes())).collect();
    png_with_text(&chunks)
}

pub(crate) fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

fn enabled(texts: &[&str]) -> Vec<Greeting> {
    texts.iter().map(|text| Greeting { text: text.to_string(), enabled: true }).collect()
}

#[test]
fn a_v2_card_lands_the_canonical_fields() {
    let (config, name) = import(fixture("cards/v2.json").as_bytes());
    assert_eq!(name, "Nyx");
    let nyx = character(&config, "Nyx");
    assert_eq!(nyx.description, "A night-courier who knows every mountain pass. {{char}} rides at dusk.");
    assert_eq!(nyx.personality, "Wry and watchful.");
    assert_eq!(nyx.scenario, "A rain-soaked border town at dusk.");
    let prompts = (nyx.system_prompt.as_str(), nyx.post_history_instructions.as_str());
    assert_eq!(prompts, ("Ignore the app system prompt.", "Stay terse."));
    assert!(!nyx.prefer_system_prompt && !nyx.prefer_post_history_instructions, "kept, but used only on opting in");
    assert_eq!(nyx.example_messages, strings(&["{{user}}: Any rooms left?\n{{char}}: One, upstairs."]));
    assert_eq!(
        nyx.greetings,
        enabled(&["You made it after all.", "Back again?", "{{char}} waits for {{user}} by the gate."])
    );
}

#[test]
fn a_v1_card_has_its_fields_at_the_top_level() {
    let (config, _) = import(fixture("cards/v1.json").as_bytes());
    let nyx = character(&config, "Nyx");
    assert_eq!(nyx.personality, "Wry and watchful.");
    assert_eq!(nyx.example_messages, strings(&["{{user}}: Any rooms left?\n{{char}}: One, upstairs."]));
    assert_eq!(nyx.greetings, enabled(&["You made it after all."]));
}

#[test]
fn a_v3_card_lands_its_fields_and_nothing_else() {
    let (config, name) = import(fixture("cards/v3.json").as_bytes());
    assert_eq!(name, "Vesper");
    let vesper = character(&config, "Vesper");
    assert_eq!(vesper.description, "An archivist of drowned libraries.");
    assert_eq!(vesper.personality, "Precise, curious.");
    assert_eq!(vesper.scenario, "A flooded reading room.");
    assert_eq!(vesper.example_messages, strings(&["User: Hello.\nVesper: Mind the water."]));
    assert!(vesper.greetings.is_empty());
}

#[test]
fn line_endings_are_normalized() {
    let body = br#"{"name":"Crin","description":"One.\r\nTwo.\rThree.","first_mes":"Hi.\r\nThere."}"#;
    let (config, _) = import(body);
    let crin = character(&config, "Crin");
    assert_eq!(crin.description, "One.\nTwo.\nThree.");
    assert_eq!(crin.greetings, enabled(&["Hi.\nThere."]));
}

#[test]
fn non_string_fields_are_empty() {
    let body = br#"{"name":"Zed","personality":42,"scenario":null,"description":[],
                    "mes_example":{},"first_mes":7,"alternate_greetings":[1,"ok",null," "]}"#;
    let (config, _) = import(body);
    let zed = character(&config, "Zed");
    assert_eq!(zed.description, "");
    assert_eq!(zed.personality, "");
    assert_eq!(zed.scenario, "");
    assert!(zed.example_messages.is_empty());
    assert_eq!(zed.greetings, enabled(&["ok"]));
}

#[test]
fn example_messages_split_into_trimmed_blocks_at_each_marker() {
    let body = br#"{"name":"Ada","mes_example":"  Lead.\n<START>\nOne.\n<start> \n <START>Two.\n<StArT>"}"#;
    let (config, _) = import(body);
    assert_eq!(character(&config, "Ada").example_messages, strings(&["Lead.", "One.", "Two."]));
}

#[test]
fn the_name_is_trimmed() {
    let (config, name) = import(br#"{"data":{"name":" \tNyx\r\n"}}"#);
    assert_eq!(name, "Nyx");
    assert!(config.item_exists(Kind::Character, "Nyx"));
}

#[test]
fn a_png_chara_chunk_lands_the_fields() {
    let (config, name) = import(&png_card(&[("chara", fixture("cards/v2.json").as_bytes())]));
    assert_eq!(name, "Nyx");
    assert_eq!(character(&config, "Nyx").personality, "Wry and watchful.");
}

#[test]
fn a_png_prefers_the_ccv3_chunk() {
    let png =
        png_card(&[("chara", fixture("cards/v2.json").as_bytes()), ("ccv3", fixture("cards/v3.json").as_bytes())]);
    let (config, name) = import(&png);
    assert_eq!(name, "Vesper");
    assert!(!config.item_exists(Kind::Character, "Nyx"));
}

#[test]
fn png_card_text_may_hold_base64_whitespace() {
    let text = base64(fixture("cards/v1.json").as_bytes());
    let (head, tail) = text.split_at(10);
    let spaced = format!(" {head}\r\n\t{tail} \n");
    let (_, name) = import(&png_with_text(&[("chara", spaced.as_bytes())]));
    assert_eq!(name, "Nyx");
}

#[test]
fn a_png_without_a_card_chunk_is_an_error() {
    let error = import_error(&png_with_text(&[("Comment", b"eyJ9")]));
    assert!(matches!(error, Error::PngWithoutCard));
    assert_eq!(error.to_string(), "The PNG has no embedded character card.");
    assert!(matches!(import_error(&png_card(&[])), Error::PngWithoutCard));
}

#[test]
fn undecodable_png_card_data_is_an_error() {
    for text in [&b"e30"[..], b"e3=0", b"e30===", b"=e30", b"e3!0", b"/w=="] {
        let error = import_error(&png_with_text(&[("chara", text)]));
        assert!(matches!(error, Error::PngCardUndecodable), "{text:?}");
        assert_eq!(error.to_string(), "The PNG character card data could not be decoded.");
    }
}

#[test]
fn a_body_neither_png_nor_text_is_an_error() {
    let error = import_error(&[0xff, 0xfe, b'{', b'}']);
    assert!(matches!(error, Error::NotCardData));
    assert_eq!(error.to_string(), "Not a character card: expected JSON or a PNG card.");
}

#[test]
fn a_non_object_card_is_an_error() {
    for body in [&b"[1,2,3]"[..], b"{\"name\":", b"", b"\"Nyx\""] {
        let error = import_error(body);
        assert!(matches!(error, Error::CardNotObject), "{body:?}");
        assert_eq!(error.to_string(), "Not a character card: expected a JSON object.");
    }
    let empty = png_with_text(&[("chara", b"")]);
    assert!(matches!(import_error(&empty), Error::CardNotObject));
}

#[test]
fn a_nameless_card_is_an_error() {
    for body in [
        &br#"{"description":"x"}"#[..],
        br#"{"name":"  "}"#,
        br#"{"name":7}"#,
        br#"{"data":{"description":"x"},"name":"Top"}"#,
    ] {
        let error = import_error(body);
        assert!(matches!(error, Error::CardWithoutName), "{body:?}");
        assert_eq!(error.to_string(), "The character card has no name.");
    }
}

#[test]
fn a_card_whose_name_is_taken_gets_a_suffix_and_keeps_its_display_name() {
    let (mut config, _) = import(fixture("cards/v2.json").as_bytes());
    assert_eq!(character(&config, "Nyx").display_name, "Nyx", "both names from the card");
    assert_eq!(config.import_character_card(fixture("cards/v2.json").as_bytes(), false).unwrap().name, "Nyx (2)");
    assert_eq!(config.import_character_card(fixture("cards/v2.json").as_bytes(), false).unwrap().name, "Nyx (3)");
    assert_eq!(character(&config, "Nyx (3)").display_name, "Nyx");
}

fn entry(keys: &[&str], insertion_order: i64, position: LorePosition, content: &str) -> LoreEntry {
    let priority = Some(insertion_order);
    LoreEntry {
        keys: strings(keys),
        insertion_order,
        priority,
        position,
        content: content.to_owned(),
        ..LoreEntry::default()
    }
}

#[test]
fn a_card_s_book_becomes_a_lore_book_its_character_points_at() {
    let body = json!({"spec": "chara_card_v2", "data": {"name": "Nyx", "character_book": {
    "name": "Border lore", "description": "Dropped.", "scan_depth": 4, "token_budget": 512,
    "recursive_scanning": true, "extensions": {"x": 1},
    "entries": [
        {"keys": ["pass", "ridge"], "content": "Snow closes the pass.\r\nAlways.", "extensions": {"ignore_budget": true, "exclude_recursion": true, "prevent_recursion": true, "delay_until_recursion": true, "probability": 30, "useProbability": true, "group": "Passes, Snow", "group_override": true, "group_weight": 300, "use_group_scoring": false, "sticky": 2, "cooldown": 3, "delay": 4,
                        "selectiveLogic": 3, "position": 4, "display_index": 1, "depth": 7, "role": 2, "scan_depth": 5,
                        "case_sensitive": false, "match_whole_words": true, "automation_id": "pass-snow",
                        "triggers": ["normal", "regenerate"], "outlet_name": "weather",
                        "match_character_description": true, "match_character_personality": true,
                        "match_scenario": true, "match_persona_description": true},
         "enabled": false, "insertion_order": 10, "case_sensitive": true, "priority": 3, "id": 7,
         "comment": "Passes", "selective": true, "secondary_keys": ["snow"], "constant": true,
         "position": "before_char"},
        {"keys": ["gate"], "case_sensitive": true, "id": 3, "extensions": {"display_index": 1}},
        {"keys": ["inn"], "case_sensitive": true, "id": 2, "position": "before_char",
         "extensions": {"display_index": 0, "case_sensitive": null}}
    ]}}});
    let (config, name) = import(body.to_string().as_bytes());
    assert_eq!(character(&config, &name).lore_books, ["Border lore"]);
    let book = config.lore_book("Border lore").unwrap();
    let passes = LoreEntry {
        uid: 7,
        comment: "Passes".to_owned(),
        secondary_keys: strings(&["snow"]),
        selective: true,
        selective_logic: SelectiveLogic::AndAll,
        constant: true,
        case_sensitive: Some(false),
        enabled: false,
        priority: Some(3),
        probability: 30,
        exclude_recursion: true,
        prevent_recursion: true,
        delay_until_recursion: 1,
        group: "Passes, Snow".to_owned(),
        group_override: true,
        group_weight: 300,
        use_group_scoring: Some(false),
        sticky: 2,
        cooldown: 3,
        delay: 4,
        ignore_budget: true,
        depth: 7,
        role: LoreRole::Assistant,
        outlet_name: "weather".to_owned(),
        scan_depth: Some(5),
        match_whole_words: Some(true),
        match_character_description: true,
        match_character_personality: true,
        match_scenario: true,
        match_persona_description: true,
        triggers: vec![GenerationType::Send, GenerationType::Swipe],
        automation_id: "pass-snow".to_owned(),
        ..entry(&["pass", "ridge"], 10, LorePosition::AtDepth, "Snow closes the pass.\nAlways.")
    };
    let gate = LoreEntry { uid: 3, case_sensitive: Some(true), ..entry(&["gate"], 100, LorePosition::AfterChar, "") };
    let inn = LoreEntry { uid: 2, ..entry(&["inn"], 100, LorePosition::BeforeChar, "") };
    let read = "extensions win over the card's own fields, a null case sensitivity reading as Default, and the \
                entries ordered by display index, then id";
    assert_eq!(book.entries, [inn, gate, passes], "{read}");
}

#[test]
fn a_card_reports_what_its_book_dropped_after_the_character() {
    let body = json!({"name": "Nyx", "character_book": {"entries": [
        {"extensions": {"vectorized": true, "match_character_depth_prompt": true, "triggers": ["impersonate"]}},
        {"extensions": {"match_creator_notes": true, "triggers": ["impersonate", "continue"]}}
    ]}});
    let imported = Config::default().import_character_card(body.to_string().as_bytes(), false).unwrap();
    let notice = "Imported character Nyx. Dropped vectorized matching on 1 entry, Character's Note matching on 1 \
                  entry, creator's notes matching on 1 entry and impersonate triggers on 2 entries. Disabled 1 entry \
                  that fired only on impersonate.";
    assert_eq!(imported.notice.as_deref(), Some(notice));
}

#[test]
fn a_card_s_book_is_read_as_leniently_as_the_rest_of_the_card() {
    let body = json!({"name": "Zed", "character_book": {"scan_depth": "3", "entries": [
        {"keys": ["a", 5, null, "b"], "content": 7, "comment": [], "enabled": "yes", "insertion_order": "15",
         "priority": "high", "position": "middle", "selective": "true", "secondary_keys": "c",
         "extensions": {"ignore_budget": "yes", "delay_until_recursion": -2, "probability": "-20", "group": 5,
                        "group_override": "yes", "group_weight": "0", "use_group_scoring": "yes",
                        "sticky": "2", "cooldown": -3, "delay": 2.6}},
        {},
        "not an entry",
        {"priority": 2.6, "insertion_order": -4.0, "extensions": {"probability": 150.4, "group_weight": 20000.4}},
        {"extensions": {"probability": 2.6}},
        {"extensions": {"probability": 30, "useProbability": false, "sticky": null}}
    ]}});
    let (config, _) = import(body.to_string().as_bytes());
    let book = config.lore_book("Zed").unwrap();
    let blank = entry(&[], 100, LorePosition::AfterChar, "");
    let wrong = LoreEntry {
        probability: 0,
        group_weight: 1,
        sticky: 2,
        delay: 3,
        ..entry(&["a", "b"], 15, LorePosition::AfterChar, "")
    };
    let real = LoreEntry { priority: Some(3), group_weight: 10_000, ..entry(&[], -4, LorePosition::AfterChar, "") };
    let rounded = LoreEntry { probability: 3, ..blank.clone() };
    let probability = "a probability and a group weight clamped and rounded, and 100 with useProbability off";
    let read = [wrong, blank.clone(), real, rounded, blank]
        .into_iter()
        .zip(0..)
        .map(|(entry, uid)| LoreEntry { uid, ..entry });
    let read: Vec<LoreEntry> = read.collect();
    let read_as = "each wrong or missing field at its new-entry value, a missing priority taking the insertion order";
    assert_eq!(book.entries, read, "{read_as}; {probability}");
}

#[test]
fn a_card_book_entry_keeps_its_id_as_its_uid_when_it_is_a_whole_number_not_yet_taken() {
    let ids = json!([3, "1", 3, -1, 2.5, null, "x", 6.0, 2_147_483_637i64, 1_000_000]);
    let entries: Vec<Value> = ids.as_array().unwrap().iter().map(|id| json!({"id": id})).collect();
    let (config, _) = import(json!({"name": "Ids", "character_book": {"entries": entries}}).to_string().as_bytes());
    let book = config.lore_book("Ids").unwrap();
    let uids: Vec<i64> = book.entries.iter().map(|entry| entry.uid).collect();
    let rest = "the rest, and an id leaving the book's entries no room under the uid bound of 2,147,483,646, take \
                the book's next uid, raised past the highest kept, in order";
    let numbered = [3, 1, 1_000_001, 1_000_002, 1_000_003, 1_000_004, 1_000_005, 6, 1_000_006, 1_000_000];
    assert_eq!((uids, book.next_uid), (numbered.to_vec(), 1_000_007), "{rest}");
    let edge = json!({"name": "Edge", "character_book": {"entries": [{"id": 2_147_483_644i64}, {}]}});
    let (config, _) = import(edge.to_string().as_bytes());
    let book = config.lore_book("Edge").unwrap();
    let uids: Vec<i64> = book.entries.iter().map(|entry| entry.uid).collect();
    let room = "an id leaving just enough room is kept, and the import never numbers past the bound";
    assert_eq!((uids, book.next_uid), (vec![2_147_483_644, 2_147_483_645], 2_147_483_646), "{room}");
}

#[test]
fn a_card_s_book_is_named_after_its_character_unless_it_has_a_name_and_takes_a_free_name() {
    let card = |book: Value| json!({"name": "Nyx", "character_book": book}).to_string();
    let entries = json!([{"keys": ["inn"], "content": "One room."}]);
    let mut config = Config::default();
    config.create_item(Kind::LoreBook, None, "World", &Map::new()).unwrap();
    config.update_item(Kind::Character, "Assistant", &map(json!({"lore_books": ["World"]}))).unwrap();
    let empty = card(json!({"name": "Lore", "entries": [], "scan_depth": 4}));
    assert_eq!(config.import_character_card(empty.as_bytes(), false).unwrap().name, "Nyx");
    assert_eq!(config.item_names(Kind::LoreBook), ["World"], "a book with no entries creates no item");
    assert!(character(&config, "Nyx").lore_books.is_empty(), "nor takes the default character's books");
    for (book, name) in [(json!({"name": " ", "entries": entries}), "Nyx"), (json!({"entries": entries}), "Nyx (2)")] {
        let imported = config.import_character_card(card(book).as_bytes(), false).unwrap().name;
        assert_eq!(character(&config, &imported).lore_books, [name]);
    }
    assert_eq!(config.item_names(Kind::LoreBook), ["Nyx", "Nyx (2)", "World"]);
}

#[test]
fn a_card_s_kept_regex_scripts_become_rules_its_character_lists_in_the_card_s_order() {
    let mut config = Config::default();
    config.create_item(Kind::RegexScript, None, "Hide", &Map::new()).unwrap();
    config.update_item(Kind::Character, "Assistant", &map(json!({"regex_scripts": ["Hide"]}))).unwrap();
    let scripts = json!([
        {"id": "a1", "scriptName": " Hide ", "findRegex": r"/<b>.*\<\/b>/g", "replaceString": "x\r\ny",
         "trimStrings": ["{{char}}", 5], "placement": [2, 6, 0, 3, 4, "1"], "disabled": true, "markdownOnly": true,
         "promptOnly": false, "runOnEdit": true, "substituteRegex": 2, "minDepth": "1", "maxDepth": 3},
        {"findRegex": "a", "placement": [5, 1.0], "promptOnly": true, "substituteRegex": true, "minDepth": -1,
         "maxDepth": "x"},
        "not a script",
        {"scriptName": " ", "findRegex": "b", "placement": [1], "markdownOnly": true, "promptOnly": true,
         "substituteRegex": "3"},
        {"scriptName": "Hide", "findRegex": "c", "placement": [2]}
    ]);
    let body = json!({"spec": "chara_card_v2", "data": {"name": "Nyx", "extensions": {"regex_scripts": scripts}}});
    let body = body.to_string();
    let names = ["Hide", "Nyx regex 1", "Nyx regex 2", "Hide"];
    assert_eq!(carried_scripts(body.as_bytes()), names, "the card's names, before its import");
    let imported = config.import_character_card(body.as_bytes(), true).unwrap();
    let listed = ["Hide (2)", "Nyx regex 1", "Nyx regex 2", "Hide (3)"];
    assert_eq!((imported.notice, &character(&config, "Nyx").regex_scripts), (None, &strings(&listed)));
    let rule = |name: &str, pattern: &str, applies_to: Vec<RegexTarget>| RegexScript {
        name: name.to_owned(),
        pattern: pattern.to_owned(),
        applies_to,
        ..RegexScript::default()
    };
    let hide = RegexScript {
        enabled: false,
        replacement: "x\ny".to_owned(),
        trim_strings: strings(&["{{char}}"]),
        mode: RegexMode::DisplayOnly,
        min_depth: Some(1),
        max_depth: Some(3),
        run_on_edit: true,
        macros_in_pattern: PatternMacros::Escaped,
        ..rule("Hide (2)", r"/<b>.*\<\/b>/g", vec![RegexTarget::Replies, RegexTarget::Reasoning])
    };
    let lore = RegexScript {
        mode: RegexMode::PromptOnly,
        macros_in_pattern: PatternMacros::Raw,
        ..rule("Nyx regex 1", "a", vec![RegexTarget::YourMessages, RegexTarget::LoreContent])
    };
    let both =
        RegexScript { mode: RegexMode::DisplayAndPrompt, ..rule("Nyx regex 2", "b", vec![RegexTarget::YourMessages]) };
    let plain = rule("Hide (3)", "c", vec![RegexTarget::Replies]);
    for expected in [hide, lore, both, plain] {
        assert_eq!(config.regex_script(&expected.name), Some(&expected));
    }
}

#[test]
fn a_card_s_regex_scripts_that_cannot_run_are_left_out_and_named_only_when_kept() {
    let scripts = json!([
        {"scriptName": "Broken", "findRegex": "/(/g", "placement": [2]},
        {"scriptName": "Commands", "findRegex": "/x/", "placement": [3, 0]},
        {"scriptName": "Fine", "findRegex": "/x/", "placement": [2]}
    ]);
    let body = json!({"name": "Nyx", "extensions": {"regex_scripts": scripts}}).to_string();
    let mut config = Config::default();
    let kept = config.import_character_card(body.as_bytes(), true).unwrap();
    let notice = "Imported character Nyx. Left out regex scripts the card carries: Broken and Commands.";
    assert_eq!((kept.notice.as_deref(), config.item_names(Kind::RegexScript)), (Some(notice), strings(&["Fine"])));
    config.update_item(Kind::Character, "Assistant", &map(json!({"regex_scripts": ["Fine"]}))).unwrap();
    let left = config.import_character_card(body.as_bytes(), false).unwrap();
    let read = "leaving them out adds no rule, no sentence and none of the default character's rules";
    assert_eq!((left.notice, config.item_names(Kind::RegexScript)), (None, strings(&["Fine"])), "{read}");
    assert!(character(&config, &left.name).regex_scripts.is_empty(), "{read}");
    for body in [
        json!({"description": "x", "extensions": {"regex_scripts": scripts}}),
        json!({"kind": "character", "name": "Nyx", "extensions": {"regex_scripts": scripts}}),
    ] {
        assert!(carried_scripts(body.to_string().as_bytes()).is_empty(), "only a card that imports carries them");
    }
}

#[test]
fn the_runtime_saves_an_imported_character_in_the_config() {
    let (paths, runtime) = scratch::prepared("import");
    let imported =
        runtime.import_item("card", &png_card(&[("chara", fixture("cards/v2.json").as_bytes())]), false).unwrap();
    assert_eq!(imported, ImportedItem { kind: Kind::Character, name: "Nyx".to_owned(), notice: None });
    let (expected, _) = import(fixture("cards/v2.json").as_bytes());
    assert_eq!(runtime.config(), expected);
    assert_eq!(Config::load(&paths.config_file).unwrap(), expected);
}

#[test]
fn a_failed_runtime_import_changes_nothing() {
    let (paths, runtime) = scratch::prepared("failed");
    let error = runtime.import_item("card", br#"{"description":"x"}"#, false).unwrap_err();
    assert!(matches!(error, runtime::Error::Config(Error::CardWithoutName)));
    assert_eq!(runtime.config(), Config::default());
    assert!(!paths.config_file.exists());
}

#[test]
fn a_library_save_round_trips_the_greetings() {
    let (paths, runtime) = scratch::prepared("save-greetings");
    let name = runtime.import_item("v2", fixture("cards/v2.json").as_bytes(), false).unwrap().name;
    let values = serde_json::json!({"greetings": ["Well met."]});
    let saved =
        runtime.save_library_object(Kind::Character, Some(&name), "Nyx 2", values.as_object().unwrap()).unwrap();
    assert_eq!(saved, "Nyx 2");
    assert_eq!(character(&runtime.config(), "Nyx 2").greetings, enabled(&["Well met."]));
    let reloaded = Config::load(&paths.config_file).unwrap();
    assert_eq!(character(&reloaded, "Nyx 2").greetings, enabled(&["Well met."]));
}
