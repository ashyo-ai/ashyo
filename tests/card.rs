use std::fs;
use std::path::PathBuf;

use ashyo::config::{Character, Config, Error, Kind};
use ashyo::runtime::{self, Paths, Runtime};

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/cards")
        .join(name);
    fs::read(path).unwrap()
}

fn character<'a>(config: &'a Config, name: &str) -> &'a Character {
    config
        .characters
        .iter()
        .find(|character| character.name == name)
        .unwrap()
}

fn import(body: &[u8]) -> (Config, String) {
    let mut config = Config::default();
    let name = config.import_character_card(body).unwrap();
    (config, name)
}

fn import_error(body: &[u8]) -> Error {
    Config::default().import_character_card(body).unwrap_err()
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for group in bytes.chunks(3) {
        let bits = group.iter().enumerate().fold(0u32, |bits, (index, &byte)| {
            bits | u32::from(byte) << (16 - 8 * index)
        });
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

/// A PNG with a `tEXt` chunk for each keyword and text of `chunks`.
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

/// A PNG carrying each keyword's card JSON base64-encoded.
fn png_card(cards: &[(&str, &[u8])]) -> Vec<u8> {
    let encoded: Vec<(&str, String)> = cards
        .iter()
        .map(|(keyword, json)| (*keyword, base64(json)))
        .collect();
    let chunks: Vec<(&str, &[u8])> = encoded
        .iter()
        .map(|(keyword, text)| (*keyword, text.as_bytes()))
        .collect();
    png_with_text(&chunks)
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

#[test]
fn a_v2_card_lands_the_canonical_fields() {
    let (config, name) = import(&fixture("v2.json"));
    assert_eq!(name, "Nyx");
    let nyx = character(&config, "Nyx");
    assert_eq!(
        nyx.description,
        "A night-courier who knows every mountain pass. {{char}} rides at dusk."
    );
    assert_eq!(nyx.personality, "Wry and watchful.");
    assert_eq!(nyx.scenario, "A rain-soaked border town at dusk.");
    assert_eq!(
        nyx.example_messages,
        strings(&["{{user}}: Any rooms left?\n{{char}}: One, upstairs."])
    );
    assert_eq!(
        nyx.greetings,
        strings(&[
            "You made it after all.",
            "Back again?",
            "{{char}} waits for {{user}} by the gate."
        ])
    );
}

#[test]
fn a_v1_card_has_its_fields_at_the_top_level() {
    let (config, _) = import(&fixture("v1.json"));
    let nyx = character(&config, "Nyx");
    assert_eq!(nyx.personality, "Wry and watchful.");
    assert_eq!(
        nyx.example_messages,
        strings(&["{{user}}: Any rooms left?\n{{char}}: One, upstairs."])
    );
    assert_eq!(nyx.greetings, strings(&["You made it after all."]));
}

#[test]
fn a_v3_card_lands_its_fields_and_nothing_else() {
    let (config, name) = import(&fixture("v3.json"));
    assert_eq!(name, "Vesper");
    let vesper = character(&config, "Vesper");
    assert_eq!(vesper.description, "An archivist of drowned libraries.");
    assert_eq!(vesper.personality, "Precise, curious.");
    assert_eq!(vesper.scenario, "A flooded reading room.");
    assert_eq!(
        vesper.example_messages,
        strings(&["User: Hello.\nVesper: Mind the water."])
    );
    assert!(vesper.greetings.is_empty());
}

#[test]
fn line_endings_are_normalized() {
    let body =
        br#"{"name":"Crin","description":"One.\r\nTwo.\rThree.","first_mes":"Hi.\r\nThere."}"#;
    let (config, _) = import(body);
    let crin = character(&config, "Crin");
    assert_eq!(crin.description, "One.\nTwo.\nThree.");
    assert_eq!(crin.greetings, strings(&["Hi.\nThere."]));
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
    assert_eq!(zed.greetings, strings(&["ok"]));
}

#[test]
fn example_messages_split_into_trimmed_blocks_at_each_marker_in_any_case() {
    let body = br#"{"name":"Ada","mes_example":"  Lead.\n<START>\nOne.\n<start> \n <START>Two.\n<StArT>"}"#;
    let (config, _) = import(body);
    assert_eq!(
        character(&config, "Ada").example_messages,
        strings(&["Lead.", "One.", "Two."])
    );
}

#[test]
fn the_name_is_trimmed() {
    let (config, name) = import(br#"{"data":{"name":" \tNyx\r\n"}}"#);
    assert_eq!(name, "Nyx");
    assert!(config.item_exists(Kind::Character, "Nyx"));
}

#[test]
fn a_png_chara_chunk_lands_the_fields() {
    let (config, name) = import(&png_card(&[("chara", &fixture("v2.json"))]));
    assert_eq!(name, "Nyx");
    assert_eq!(character(&config, "Nyx").personality, "Wry and watchful.");
}

#[test]
fn a_png_prefers_the_ccv3_chunk() {
    let png = png_card(&[
        ("chara", &fixture("v2.json")),
        ("ccv3", &fixture("v3.json")),
    ]);
    let (config, name) = import(&png);
    assert_eq!(name, "Vesper");
    assert!(!config.item_exists(Kind::Character, "Nyx"));
}

#[test]
fn png_card_text_may_hold_base64_whitespace() {
    let text = base64(&fixture("v1.json"));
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
    assert!(matches!(
        import_error(&png_card(&[])),
        Error::PngWithoutCard
    ));
}

#[test]
fn undecodable_png_card_data_is_an_error() {
    for text in [&b"e30"[..], b"e3=0", b"e30===", b"=e30", b"e3!0", b"/w=="] {
        let error = import_error(&png_with_text(&[("chara", text)]));
        assert!(matches!(error, Error::PngCardUndecodable), "{text:?}");
        assert_eq!(
            error.to_string(),
            "The PNG character card data could not be decoded."
        );
    }
}

#[test]
fn a_body_neither_png_nor_text_is_an_error() {
    let error = import_error(&[0xff, 0xfe, b'{', b'}']);
    assert!(matches!(error, Error::NotCardData));
    assert_eq!(
        error.to_string(),
        "Not a character card: expected JSON or a PNG card."
    );
}

#[test]
fn a_card_that_is_not_a_json_object_is_an_error() {
    for body in [&b"[1,2,3]"[..], b"{\"name\":", b"", b"\"Nyx\""] {
        let error = import_error(body);
        assert!(matches!(error, Error::CardNotObject), "{body:?}");
        assert_eq!(
            error.to_string(),
            "Not a character card: expected a JSON object."
        );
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
fn a_card_whose_name_is_taken_is_an_error() {
    let (mut config, _) = import(&fixture("v2.json"));
    let error = config
        .import_character_card(&fixture("v2.json"))
        .unwrap_err();
    assert!(matches!(error, Error::NameTaken { .. }));
    assert_eq!(error.to_string(), "Name already exists.");
}

fn scratch(name: &str) -> Paths {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("card")
        .join(name);
    let _ = fs::remove_dir_all(&root);
    Paths {
        config_file: root.join("config").join("ashyo").join("ashyo.json"),
        chats_dir: root.join("data").join("ashyo").join("chats"),
        shipped_tokenizers_dir: ashyo::tokenizer::shipped_tokenizers_dir(),
    }
}

#[test]
fn the_runtime_saves_an_imported_character_in_the_config() {
    let paths = scratch("import");
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    let name = runtime
        .import_character_card(&png_card(&[("chara", &fixture("v2.json"))]))
        .unwrap();
    assert_eq!(name, "Nyx");
    let (expected, _) = import(&fixture("v2.json"));
    assert_eq!(runtime.config(), expected);
    assert_eq!(Config::load(&paths.config_file).unwrap(), expected);
}

#[test]
fn a_failed_runtime_import_changes_nothing() {
    let paths = scratch("failed");
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    let error = runtime
        .import_character_card(br#"{"description":"x"}"#)
        .unwrap_err();
    assert!(matches!(
        error,
        runtime::Error::Config(Error::CardWithoutName)
    ));
    assert_eq!(runtime.config(), Config::default());
    assert!(!paths.config_file.exists());
}

#[test]
fn a_library_save_round_trips_the_greetings() {
    let paths = scratch("save-greetings");
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    let name = runtime.import_character_card(&fixture("v2.json")).unwrap();
    let values = serde_json::json!({"greetings": ["Well met."]});
    let saved = runtime
        .save_library_object(
            Kind::Character,
            Some(&name),
            "Nyx 2",
            values.as_object().unwrap(),
        )
        .unwrap();
    assert_eq!(saved, "Nyx 2");
    assert_eq!(
        character(&runtime.config(), "Nyx 2").greetings,
        ["Well met."]
    );
    let reloaded = Config::load(&paths.config_file).unwrap();
    assert_eq!(character(&reloaded, "Nyx 2").greetings, ["Well met."]);
}
