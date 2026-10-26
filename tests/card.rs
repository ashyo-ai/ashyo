use ashyo::config::{Character, Config, Error, Greeting, Kind};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::staging::fixture;

fn character<'a>(config: &'a Config, name: &str) -> &'a Character {
    config.characters.iter().find(|character| character.name == name).unwrap()
}

fn import(body: &[u8]) -> (Config, String) {
    let mut config = Config::default();
    let name = config.import_character_card(body).unwrap().name;
    (config, name)
}

fn import_error(body: &[u8]) -> Error {
    Config::default().import_character_card(body).unwrap_err()
}

fn png_chunk(kind: [u8; 4], data: &[u8]) -> Vec<u8> {
    let mut chunk = (data.len() as u32).to_be_bytes().to_vec();
    chunk.extend(kind);
    chunk.extend(data);
    chunk.extend([0; 4]);
    chunk
}

fn png_with_text(chunks: &[(&str, &[u8])]) -> Vec<u8> {
    let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
    png.extend(png_chunk(*b"IHDR", &[0; 13]));
    for (keyword, text) in chunks {
        let mut data = keyword.as_bytes().to_vec();
        data.push(0);
        data.extend(*text);
        png.extend(png_chunk(*b"tEXt", &data));
    }
    png.extend(png_chunk(*b"IEND", &[]));
    png
}

fn png_card(cards: &[(&str, &[u8])]) -> Vec<u8> {
    let encoded: Vec<(&str, String)> = cards.iter().map(|(keyword, json)| (*keyword, STANDARD.encode(json))).collect();
    let chunks: Vec<(&str, &[u8])> = encoded.iter().map(|(keyword, text)| (*keyword, text.as_bytes())).collect();
    png_with_text(&chunks)
}

pub(crate) fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(ToString::to_string).collect()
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
    assert_eq!(nyx.example_messages, strings(&["{{user}}: Any rooms left?\n{{char}}: One, upstairs."]));
    assert_eq!(
        nyx.greetings,
        enabled(&["You made it after all.", "Back again?", "{{char}} waits for {{user}} by the gate."])
    );
    assert!(config.lore_books.is_empty(), "nor makes a lore book of the card's own");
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
    let body =
        br#"{"name":"Zed","description":[],"mes_example":{},"first_mes":7,"alternate_greetings":[1,"ok",null," "]}"#;
    let (config, _) = import(body);
    let zed = character(&config, "Zed");
    assert_eq!(zed.description, "");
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
fn a_png_prefers_the_ccv3_chunk() {
    let png =
        png_card(&[("chara", fixture("cards/v2.json").as_bytes()), ("ccv3", fixture("cards/v3.json").as_bytes())]);
    let (config, name) = import(&png);
    assert_eq!(name, "Vesper");
    assert!(!config.item_exists(Kind::Character, "Nyx"));
}

#[test]
fn png_card_text_may_hold_base64_whitespace() {
    let text = STANDARD.encode(fixture("cards/v1.json"));
    let (head, tail) = text.split_at(10);
    let spaced = format!(" {head}\r\n\t{tail} \n");
    let (_, name) = import(&png_with_text(&[("chara", spaced.as_bytes())]));
    assert_eq!(name, "Nyx");
}

#[test]
fn a_card_that_cannot_be_read_is_refused_naming_the_reason() {
    let chara = |text: &[u8]| png_with_text(&[("chara", text)]);
    let undecodable = [&b"e30"[..], b"e3=0", b"e30===", b"=e30", b"e3!0", b"/w=="].map(chara);
    let nameless = [
        &br#"{"description":"x"}"#[..],
        br#"{"name":"  "}"#,
        br#"{"name":7}"#,
        br#"{"data":{"description":"x"},"name":"Top"}"#,
    ];
    let cases: [(Vec<Vec<u8>>, &str); 5] = [
        (vec![png_with_text(&[("Comment", b"eyJ9")]), png_card(&[])], "The PNG has no embedded character card."),
        (undecodable.to_vec(), "The PNG character card data could not be decoded."),
        (vec![vec![0xff, 0xfe, b'{', b'}']], "Not a character card: expected JSON or a PNG card."),
        (
            vec![b"[1,2,3]".to_vec(), b"{\"name\":".to_vec(), Vec::new(), b"\"Nyx\"".to_vec(), chara(b"")],
            "Not a character card: expected a JSON object.",
        ),
        (nameless.map(<[u8]>::to_vec).to_vec(), "The character card has no name."),
    ];
    for (bodies, message) in cases {
        for body in bodies {
            assert_eq!(import_error(&body).to_string(), message, "{body:?}");
        }
    }
}

#[test]
fn a_card_whose_name_is_taken_gets_a_suffix_and_keeps_its_display_name() {
    let (mut config, _) = import(fixture("cards/v2.json").as_bytes());
    assert_eq!(character(&config, "Nyx").display_name, "Nyx", "both names from the card");
    assert_eq!(config.import_character_card(fixture("cards/v2.json").as_bytes()).unwrap().name, "Nyx (2)");
    assert_eq!(config.import_character_card(fixture("cards/v2.json").as_bytes()).unwrap().name, "Nyx (3)");
    assert_eq!(character(&config, "Nyx (3)").display_name, "Nyx");
}
