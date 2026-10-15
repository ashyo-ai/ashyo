use std::fs;
use std::path::PathBuf;

use ashyo::chat::{
    Bundle, Chat, Error, HumanMessage, LABEL_LIMIT, Message, Meta, ModelMessage, ParticipantSelection, Participants,
    Prompt, Role, SamplerSelection, Samplers, Selection, State, TemplateSelection, TreeViewKind, Turn,
    messages_to_string, meta_to_string, parse_messages, parse_meta, parse_state, state_to_string,
};
use serde_json::{Map, Value, json};

use crate::bundle;
use crate::json;
use crate::port;
use crate::scratch;

use bundle::ts;
use json::map;

fn meta() -> Meta {
    Meta {
        id: "8c7f5c1e-2d0b-4f6e-9a51-3b1f0e6d2c4a".to_owned(),
        name: Some("Tea".to_owned()),
        time_created: ts("2026-08-02T10:04:15.282725Z"),
        time_modified: Some(ts("2026-08-02T10:05:00.000000Z")),
        time_saved: Some(ts("2026-08-02T10:05:01.500000Z")),
        duration: 3,
        turn_count: 1,
        last_message_excerpt: "Hi.".to_owned(),
        persona: "User".to_owned(),
        personas: vec!["User".to_owned()],
        character: "Assistant".to_owned(),
        characters: vec!["Assistant".to_owned()],
    }
}

fn state() -> State {
    State {
        connection: Selection { preset: Some("Local".to_owned()), overrides: map(json!({"port": 5001})) },
        samplers: Samplers {
            chat_completions: SamplerSelection {
                preset: Some("Creative".to_owned()),
                overrides: map(json!({"temperature": 1.2, "stop": ["\n"]})),
            },
            text_completions: SamplerSelection { preset: Some("Precise".to_owned()), overrides: Map::new() },
        },
        prompt: Prompt {
            system_prompt: Selection {
                preset: Some("Neutral".to_owned()),
                overrides: map(json!({"content": "Be brief."})),
            },
            context_template: TemplateSelection { preset: Some("Default".to_owned()) },
            instruct_template: TemplateSelection { preset: Some("ChatML".to_owned()) },
        },
        participants: Participants {
            persona: ParticipantSelection { preset: "User".to_owned(), overrides: Map::new() },
            character: ParticipantSelection {
                preset: "Assistant".to_owned(),
                overrides: map(json!({"description": "Kind."})),
            },
        },
        leaf: None,
        tree_view: TreeViewKind::All,
    }
}

fn human(role: Role, participant: &str, content: &str) -> Message {
    Message::Human(HumanMessage {
        id: "b1d2c3e4-0000-4000-8000-000000000001".to_owned(),
        role,
        participant: participant.to_owned(),
        time_created: ts("2026-08-02T10:04:15.289931Z"),
        time_modified: Some(ts("2026-08-02T10:04:16.000001Z")),
        content: content.to_owned().into(),
        content_tokens: Some(4),
        content_hash: Some("ab12".to_owned()),
        moved: false,
    })
}

fn generated(content: &str) -> Message {
    Message::Model(ModelMessage {
        id: "b1d2c3e4-0000-4000-8000-000000000001".to_owned(),
        role: Role::Assistant,
        participant: "Assistant".to_owned(),
        time_created: ts("2026-08-02T10:04:15.289931Z"),
        time_modified: Some(ts("2026-08-02T10:04:16.000001Z")),
        content: content.to_owned().into(),
        content_tokens: Some(4),
        content_hash: Some("ab12".to_owned()),
        provider: Some("KoboldCpp".to_owned()),
        model: Some("mistral".to_owned()),
        reasoning: "Think.".to_owned(),
        completion_tokens: 12,
        reasoning_tokens: 3,
        reasoning_hash: Some("cd34".to_owned()),
        content_duration: 1.25,
        reasoning_duration: 0.5,
        reply_received_time: Some(ts("2026-08-02T10:04:17.123456Z")),
        finish_reason: Some("stop".to_owned()),
        moved: false,
    })
}

fn turn(enabled: bool, active_message: Option<usize>, alternates: Vec<Message>) -> Turn {
    Turn {
        id: "a38c453f-749b-4fdd-9b10-1fc566c03e11".to_owned(),
        parent: None,
        label: None,
        enabled,
        time_created: ts("2026-08-02T10:04:15.291899Z"),
        time_modified: Some(ts("2026-08-02T10:04:15.292679Z")),
        active_message,
        alternates,
    }
}

fn full_bundle() -> Bundle {
    Bundle {
        meta: meta(),
        state: state(),
        turns: vec![
            turn(true, Some(0), vec![human(Role::Assistant, "Assistant", "The scene opens.")]),
            turn(true, Some(0), vec![human(Role::User, "User", "Hello.")]),
            turn(true, Some(1), vec![generated("Hi."), generated("Hey there."), generated("Greetings.")]),
            turn(false, Some(0), vec![human(Role::User, "Ünïcödé", "日本語のテキスト — ✓ 🍵")]),
        ],
    }
}

fn null_bundle() -> Bundle {
    let null_human = HumanMessage {
        id: "b1d2c3e4-0000-4000-8000-000000000002".to_owned(),
        role: Role::Assistant,
        participant: "Assistant".to_owned(),
        time_created: ts("2026-08-02T10:04:15.289931Z"),
        time_modified: None,
        content: String::new().into(),
        content_tokens: None,
        content_hash: None,
        moved: false,
    };
    let null_model = ModelMessage {
        id: "b1d2c3e4-0000-4000-8000-000000000002".to_owned(),
        role: Role::Assistant,
        participant: "Assistant".to_owned(),
        time_created: ts("2026-08-02T10:04:15.289931Z"),
        time_modified: None,
        content: String::new().into(),
        content_tokens: None,
        content_hash: None,
        provider: None,
        model: None,
        reasoning: String::new(),
        completion_tokens: 0,
        reasoning_tokens: 0,
        reasoning_hash: None,
        content_duration: 0.0,
        reasoning_duration: 0.0,
        reply_received_time: None,
        finish_reason: None,
        moved: false,
    };
    let null_selection = || Selection { preset: None, overrides: Map::new() };
    let null_sampler = || SamplerSelection { preset: None, overrides: Map::new() };
    let mut state = state();
    state.connection = null_selection();
    state.samplers.chat_completions = null_sampler();
    state.samplers.text_completions = null_sampler();
    state.prompt.system_prompt = null_selection();
    state.prompt.context_template.preset = None;
    state.prompt.instruct_template.preset = None;
    Bundle {
        meta: Meta {
            name: None,
            time_modified: None,
            time_saved: None,
            personas: Vec::new(),
            characters: Vec::new(),
            ..meta()
        },
        state,
        turns: vec![
            Turn { time_modified: None, ..turn(true, None, Vec::new()) },
            Turn {
                time_modified: None,
                ..turn(true, Some(0), vec![Message::Model(null_model), Message::Human(null_human)])
            },
        ],
    }
}

fn round_trip(name: &str, bundle: &Bundle) {
    let dir = scratch::dir(name);
    bundle.write(&dir).unwrap();
    assert_eq!(&Bundle::read(&dir).unwrap(), bundle);
    let names = |dir: &PathBuf| {
        let mut names: Vec<_> =
            fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    };
    assert_eq!(names(&dir), ["messages.jsonl", "meta.json", "state.json"]);
    let mut bundle = bundle.clone();
    let renamed = |old: &str, turns: &[Turn]| {
        let index = turns.iter().position(|turn| turn.id == old).unwrap();
        format!("a38c453f-749b-4fdd-9b10-{index:012}")
    };
    let turns = bundle.turns.clone();
    bundle.state.leaf = bundle.state.leaf.map(|leaf| renamed(&leaf, &turns));
    for (t, turn) in bundle.turns.iter_mut().enumerate() {
        turn.id = format!("a38c453f-749b-4fdd-9b10-{t:012}");
        turn.parent = turn.parent.as_ref().map(|parent| renamed(parent, &turns));
        for (m, message) in turn.alternates.iter_mut().enumerate() {
            let id = format!("b1d2c3e4-0000-4000-8000-{t:06}{m:06}");
            match message {
                Message::Human(message) => message.id = id,
                Message::Model(message) => message.id = id,
            }
        }
    }
    let path = scratch::dir(&format!("{name}-database")).join("chat.db");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut chat = Chat::from_bundle(bundle.clone());
    chat.save(&path).unwrap();
    let saved = Bundle::open(&path).unwrap();
    assert_eq!(saved.turns, bundle.turns);
    assert_eq!((saved.meta, saved.state), (chat.meta(), chat.state));
}

#[test]
fn a_summed_duration_round_trips_to_the_same_bits() {
    let mut bundle = full_bundle();
    let Message::Model(model) = &mut bundle.turns[2].alternates[0] else {
        panic!("a generated message");
    };
    model.content_duration = 1.4004539999999999;
    model.reasoning_duration = 0.1 + 0.2;
    round_trip("summed-durations", &bundle);
}

#[test]
fn nulls_round_trip() {
    let bundle = null_bundle();
    round_trip("nulls", &bundle);
    let meta = meta_to_string(&bundle.meta);
    assert!(meta.contains(r#""name":null,"#), "{meta}");
    let state = state_to_string(&bundle.state);
    assert_eq!(state.matches(r#""preset": null"#).count(), 6, "{state}");
    let messages = messages_to_string(&bundle.turns);
    for key in [
        "time_modified",
        "active_message",
        "content_tokens",
        "content_hash",
        "provider",
        "model",
        "reasoning_hash",
        "reply_received_time",
        "finish_reason",
    ] {
        assert!(messages.contains(&format!(r#""{key}":null"#)), "{key}");
    }
}

#[test]
fn a_journal_replays_over_the_messages_by_its_last_word() {
    let dir = scratch::dir("journal-replay");
    let mut bundle = full_bundle();
    for (n, turn) in bundle.turns.iter_mut().enumerate() {
        turn.id = format!("t{n}");
    }
    bundle.write(&dir).unwrap();
    let [first, second, _, fourth] = <[Turn; 4]>::try_from(bundle.turns.clone()).unwrap();
    let labelled = |label: &str| Turn { label: Some(label.to_owned()), ..second.clone() };
    let new = Turn { id: "n".to_owned(), ..first.clone() };
    let marker = |id: &str| format!("{{\"kind\":\"deleted\",\"id\":\"{id}\"}}\n");
    let whole = [
        messages_to_string(&[labelled("once"), labelled("twice")]),
        marker("t2"),
        messages_to_string(std::slice::from_ref(&new)),
        marker("t0"),
        messages_to_string(std::slice::from_ref(&first)),
    ]
    .concat();
    let journal = dir.join("journal.jsonl");
    let torn = [whole.as_bytes(), br#"{"kind":"turn","id":"t3","label":"caf"#, &[0xC3]].concat();
    fs::write(&journal, &torn).unwrap();
    let expected = vec![labelled("twice"), fourth, new, first];
    assert_eq!(
        Bundle::read(&dir).unwrap().turns,
        expected,
        "the last line wins, a marker deletes, the line torn inside a character is dropped"
    );
    assert_eq!(fs::read(&journal).unwrap(), torn, "reading changes nothing");
}

#[test]
fn empty_transcript_round_trips_as_an_empty_file() {
    let bundle = Bundle { turns: Vec::new(), ..full_bundle() };
    let dir = scratch::dir("empty");
    bundle.write(&dir).unwrap();
    assert_eq!(fs::read_to_string(dir.join("messages.jsonl")).unwrap(), "");
    assert_eq!(Bundle::read(&dir).unwrap(), bundle);
}

#[test]
fn rewriting_overwrites_in_place() {
    let dir = scratch::dir("rewrite");
    full_bundle().write(&dir).unwrap();
    let bundle = null_bundle();
    bundle.write(&dir).unwrap();
    assert_eq!(Bundle::read(&dir).unwrap(), bundle);
}

const META_TEXT: &str = r#"{"kind":"meta","id":"8c7f5c1e-2d0b-4f6e-9a51-3b1f0e6d2c4a","name":"Tea","time_created":"2026-08-02T10:04:15.282725Z","time_modified":"2026-08-02T10:05:00.000000Z","time_saved":"2026-08-02T10:05:01.500000Z","duration":3,"turn_count":1,"last_message_excerpt":"Hi.","persona":"User","personas":["User"],"character":"Assistant","characters":["Assistant"]}"#;

const STATE_TEXT: &str = r#"{
  "kind": "state",
  "connection": {
    "preset": "Local",
    "overrides": {
      "port": 5001
    }
  },
  "samplers": {
    "chat_completions": {
      "preset": "Creative",
      "overrides": {
        "temperature": 1.2,
        "stop": [
          "\n"
        ]
      }
    },
    "text_completions": {
      "preset": "Precise",
      "overrides": {}
    }
  },
  "prompt": {
    "system_prompt": {
      "preset": "Neutral",
      "overrides": {
        "content": "Be brief."
      }
    },
    "context_template": {
      "preset": "Default"
    },
    "instruct_template": {
      "preset": "ChatML"
    }
  },
  "participants": {
    "persona": {
      "preset": "User",
      "overrides": {}
    },
    "character": {
      "preset": "Assistant",
      "overrides": {
        "description": "Kind."
      }
    }
  }
}"#;

fn small_turns() -> Vec<Turn> {
    vec![turn(true, Some(0), vec![human(Role::User, "User", "Hello.")]), turn(false, Some(0), vec![generated("Hi.")])]
}

const MESSAGES_TEXT: &str = concat!(
    r#"{"kind":"turn","id":"a38c453f-749b-4fdd-9b10-1fc566c03e11","enabled":true,"time_created":"2026-08-02T10:04:15.291899Z","time_modified":"2026-08-02T10:04:15.292679Z","active_message":0,"alternates":[{"id":"b1d2c3e4-0000-4000-8000-000000000001","role":"user","participant":"User","time_created":"2026-08-02T10:04:15.289931Z","time_modified":"2026-08-02T10:04:16.000001Z","content":"Hello.","content_tokens":4,"content_hash":"ab12","generated":false}]}"#,
    "\n",
    r#"{"kind":"turn","id":"a38c453f-749b-4fdd-9b10-1fc566c03e11","enabled":false,"time_created":"2026-08-02T10:04:15.291899Z","time_modified":"2026-08-02T10:04:15.292679Z","active_message":0,"alternates":[{"id":"b1d2c3e4-0000-4000-8000-000000000001","role":"assistant","participant":"Assistant","time_created":"2026-08-02T10:04:15.289931Z","time_modified":"2026-08-02T10:04:16.000001Z","content":"Hi.","content_tokens":4,"content_hash":"ab12","generated":true,"provider":"KoboldCpp","model":"mistral","reasoning":"Think.","completion_tokens":12,"reasoning_tokens":3,"reasoning_hash":"cd34","content_duration":1.25,"reasoning_duration":0.5,"reply_received_time":"2026-08-02T10:04:17.123456Z","finish_reason":"stop"}]}"#,
    "\n",
);

#[test]
fn a_system_message_is_written_and_read_under_the_system_role() {
    let turns = vec![turn(true, Some(0), vec![human(Role::System, "System", "The storm passes.")])];
    let text = messages_to_string(&turns);
    assert!(text.contains(r#""role":"system","participant":"System","#), "{text}");
    assert_eq!(parse_messages(&text).unwrap(), turns);
}

#[test]
fn files_have_the_exact_wire_text() {
    let dir = scratch::dir("wire");
    let bundle = Bundle { meta: meta(), state: state(), turns: small_turns() };
    bundle.write(&dir).unwrap();
    let read = |name| fs::read_to_string(dir.join(name)).unwrap();
    assert_eq!(read("meta.json"), META_TEXT);
    assert_eq!(read("state.json"), STATE_TEXT);
    assert_eq!(read("messages.jsonl"), MESSAGES_TEXT);
    assert_eq!(parse_meta(META_TEXT).unwrap(), bundle.meta);
    assert_eq!(parse_state(STATE_TEXT).unwrap(), bundle.state);
    assert_eq!(parse_messages(MESSAGES_TEXT).unwrap(), bundle.turns);
}

fn tree_bundle() -> Bundle {
    let mut turns = small_turns();
    turns[0].id = "a38c453f-749b-4fdd-9b10-1fc566c03e10".to_owned();
    turns[1].parent = Some(turns[0].id.clone());
    turns[1].label = Some("Kept — ✓".to_owned());
    if let Message::Model(message) = &mut turns[1].alternates[0] {
        message.moved = true;
    }
    let state = State { leaf: Some(turns[1].id.clone()), tree_view: TreeViewKind::ActiveBranch, ..state() };
    Bundle { meta: meta(), state, turns }
}

#[test]
fn an_older_chats_sampler_group_visibility_is_read_and_dropped() {
    let mut value = state_value();
    value["samplers"]["chat_completions"]["hidden_groups"] = json!(["penalties"]);
    value["samplers"]["text_completions"]["hidden_groups"] = json!([]);
    let read = parse_state(&value.to_string()).unwrap();
    assert_eq!(read, state());
}

#[test]
fn parent_label_moved_leaf_and_tree_view_are_written_only_when_set() {
    let bundle = tree_bundle();
    round_trip("tree", &bundle);
    let messages = messages_to_string(&bundle.turns);
    let lines: Vec<&str> = messages.lines().collect();
    assert!(
        lines[0].starts_with(r#"{"kind":"turn","id":"a38c453f-749b-4fdd-9b10-1fc566c03e10","enabled":true,"#),
        "{}",
        lines[0]
    );
    assert!(
        lines[1].starts_with(concat!(
            r#"{"kind":"turn","id":"a38c453f-749b-4fdd-9b10-1fc566c03e11","#,
            r#""parent":"a38c453f-749b-4fdd-9b10-1fc566c03e10","label":"Kept — ✓","enabled":false,"#
        )),
        "{}",
        lines[1]
    );
    assert!(lines[1].contains(r#""generated":true,"moved":true,"provider":"#), "{}", lines[1]);
    let state = state_to_string(&bundle.state);
    assert!(
        state.ends_with(concat!(
            "  },\n",
            r#"  "leaf": "a38c453f-749b-4fdd-9b10-1fc566c03e11","#,
            "\n",
            r#"  "tree_view": "active_branch""#,
            "\n}"
        )),
        "{state}"
    );
    assert!(!STATE_TEXT.contains("leaf") && !STATE_TEXT.contains("tree_view") && !MESSAGES_TEXT.contains("parent"));
    let mut all = state_value();
    all["tree_view"] = json!("all");
    assert_eq!(parse_state(&all.to_string()).unwrap(), self::state(), "all, written out, reads as when left out");
    assert!(!MESSAGES_TEXT.contains("label") && !MESSAGES_TEXT.contains("moved"));
    assert_eq!(parse_state(&state).unwrap(), bundle.state);
    assert_eq!(parse_messages(&messages).unwrap(), bundle.turns);
}

#[test]
fn a_parent_must_name_another_turn_without_a_cycle() {
    for (parent, line) in
        [(json!("zz"), 1), (json!(null), 1), (json!(5), 1), (json!("a38c453f-749b-4fdd-9b10-1fc566c03e11"), 1)]
    {
        let (error, path) = messages_error(|values| {
            values[0]["id"] = json!("a38c453f-749b-4fdd-9b10-1fc566c03e10");
            values[line]["parent"] = parent.clone();
        });
        assert!(matches!(error, Error::InvalidValue { .. }), "{parent}");
        assert_eq!(path, format!("messages[{line}].parent"), "{parent}");
    }
    let (error, path) = messages_error(|values| {
        values[0]["id"] = json!("a38c453f-749b-4fdd-9b10-1fc566c03e10");
        values[0]["parent"] = json!("a38c453f-749b-4fdd-9b10-1fc566c03e11");
        values[1]["parent"] = json!("a38c453f-749b-4fdd-9b10-1fc566c03e10");
    });
    assert!(matches!(error, Error::InvalidValue { .. }));
    assert_eq!(path, "messages[0].parent", "a cycle");
}

#[test]
fn a_written_label_must_be_one_trimmed_line_whatever_its_width() {
    for label in [json!(""), json!(" padded"), json!("two\nlines"), json!(null)] {
        let (error, path) = messages_error(|values| {
            values[1]["label"] = label.clone();
        });
        assert!(matches!(error, Error::InvalidValue { .. }), "{label}");
        assert_eq!(path, "messages[1].label", "{label}");
    }
    for label in ["x".repeat(LABEL_LIMIT + 1), "日".repeat(LABEL_LIMIT / 2 + 1)] {
        let mut values = messages_values();
        values[1]["label"] = json!(label);
        assert!(parse_messages(&messages_text(&values)).is_ok(), "saved under an older limit: {label}");
    }
}

#[test]
fn the_leaf_must_name_a_turn_of_the_chat() {
    let mut state = state_value();
    state["leaf"] = json!(null);
    let error = parse_state(&state.to_string()).unwrap_err();
    assert_eq!(error.path(), Some("state.leaf"));

    let dir = scratch::dir("stray-leaf");
    let mut bundle = tree_bundle();
    bundle.state.leaf = Some("zz".to_owned());
    bundle.write(&dir).unwrap();
    let error = Bundle::read(&dir).unwrap_err();
    assert!(matches!(error, Error::InvalidValue { .. }));
    assert_eq!(error.path(), Some("state.leaf"));
}

#[test]
fn timestamps_round_trip_exactly() {
    for text in ["1970-01-01T00:00:00.000000Z", "2026-08-02T10:04:15.282725Z", "2026-12-31T23:59:59.999999Z"] {
        let meta_text = META_TEXT.replace("2026-08-02T10:04:15.282725Z", text);
        let meta = parse_meta(&meta_text).unwrap();
        assert_eq!(meta.time_created.to_string(), text);
        assert_eq!(meta_to_string(&meta), meta_text);
    }
}

#[test]
fn non_canonical_timestamps_are_rejected() {
    for text in [
        "2026-08-02T10:04:15Z",
        "2026-08-02T10:04:15.282Z",
        "2026-08-02T10:04:15.282725+00:00",
        "2026-08-02T12:04:15.282725+02:00",
        "2026-08-02 10:04:15.282725Z",
        "2026-08-02T10:04:15.282725z",
        "yesterday",
    ] {
        let meta_text = META_TEXT.replace("2026-08-02T10:04:15.282725Z", text);
        let error = parse_meta(&meta_text).unwrap_err();
        assert!(matches!(error, Error::InvalidValue { .. }), "{text}");
        assert_eq!(error.path(), Some("meta.time_created"), "{text}");
    }
}

fn meta_value() -> Value {
    serde_json::from_str(META_TEXT).unwrap()
}

fn state_value() -> Value {
    serde_json::from_str(STATE_TEXT).unwrap()
}

fn messages_values() -> Vec<Value> {
    MESSAGES_TEXT.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
}

fn messages_text(values: &[Value]) -> String {
    values.iter().map(|value| format!("{value}\n")).collect()
}

#[derive(Clone, Copy, Debug)]
enum Document {
    Meta,
    State,
    Messages,
}

fn document_error(document: Document, edit: &dyn Fn(&mut Value)) -> Error {
    match document {
        Document::Meta => {
            let mut value = meta_value();
            edit(&mut value);
            parse_meta(&value.to_string()).unwrap_err()
        }
        Document::State => {
            let mut value = state_value();
            edit(&mut value);
            parse_state(&value.to_string()).unwrap_err()
        }
        Document::Messages => {
            let mut value = Value::Array(messages_values());
            edit(&mut value);
            parse_messages(&messages_text(value.as_array().unwrap())).unwrap_err()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Rejected {
    UnknownKey,
    MissingKey,
    InvalidValue,
}

fn rejected(error: &Error) -> Rejected {
    match error {
        Error::UnknownKey { .. } => Rejected::UnknownKey,
        Error::MissingKey { .. } => Rejected::MissingKey,
        Error::InvalidValue { .. } => Rejected::InvalidValue,
        error => panic!("not a validation error: {error}"),
    }
}

fn messages_error(edit: impl FnOnce(&mut Vec<Value>)) -> (Error, String) {
    let mut values = messages_values();
    edit(&mut values);
    let error = parse_messages(&messages_text(&values)).unwrap_err();
    let path = error.path().expect("a validation error").to_owned();
    (error, path)
}

fn remove(value: &mut Value, key: &str) {
    value.as_object_mut().unwrap().shift_remove(key);
}

#[test]
fn a_bad_key_or_value_is_rejected_with_its_path() {
    use Document::*;
    use Rejected::*;
    type Case<'a> = (Document, &'a dyn Fn(&mut Value), Rejected, &'a str);
    let cases: &[Case] = &[
        (Meta, &|v| v["extra"] = json!("x"), UnknownKey, "meta.extra"),
        (
            State,
            &|v| v["samplers"]["text_completions"]["extra"] = json!(1),
            UnknownKey,
            "state.samplers.text_completions.extra",
        ),
        (
            State,
            &|v| v["prompt"]["context_template"]["overrides"] = json!({}),
            UnknownKey,
            "state.prompt.context_template.overrides",
        ),
        (
            Messages,
            &|v| v[1]["alternates"][0]["extra"] = json!("Assistant"),
            UnknownKey,
            "messages[1].alternates[0].extra",
        ),
        (Messages, &|v| v[0]["extra"] = json!(0), UnknownKey, "messages[0].extra"),
        (
            Messages,
            &|v| v[0]["alternates"][0]["provider"] = json!(null),
            UnknownKey,
            "messages[0].alternates[0].provider",
        ),
        (
            Messages,
            &|v| v[1]["alternates"][0]["generated"] = json!(false),
            UnknownKey,
            "messages[1].alternates[0].provider",
        ),
        (Meta, &|v| remove(v, "time_saved"), MissingKey, "meta.time_saved"),
        (State, &|v| remove(v, "kind"), MissingKey, "state.kind"),
        (
            State,
            &|v| remove(&mut v["samplers"]["chat_completions"], "preset"),
            MissingKey,
            "state.samplers.chat_completions.preset",
        ),
        (
            Messages,
            &|v| remove(&mut v[1]["alternates"][0], "finish_reason"),
            MissingKey,
            "messages[1].alternates[0].finish_reason",
        ),
        (
            Messages,
            &|v| remove(&mut v[0]["alternates"][0], "generated"),
            MissingKey,
            "messages[0].alternates[0].generated",
        ),
        (
            Messages,
            &|v| remove(&mut v[0]["alternates"][0], "participant"),
            MissingKey,
            "messages[0].alternates[0].participant",
        ),
        (
            Messages,
            &|v| remove(&mut v[1]["alternates"][0], "participant"),
            MissingKey,
            "messages[1].alternates[0].participant",
        ),
        (Meta, &|v| v["name"] = json!(5), InvalidValue, "meta.name"),
        (Meta, &|v| v["personas"] = json!(["User", 1]), InvalidValue, "meta.personas[1]"),
        (Meta, &|v| v["turn_count"] = json!(-1), InvalidValue, "meta.turn_count"),
        (Meta, &|v| v["kind"] = json!("state"), InvalidValue, "meta.kind"),
        (
            State,
            &|v| v["participants"]["persona"]["preset"] = Value::Null,
            InvalidValue,
            "state.participants.persona.preset",
        ),
        (State, &|v| v["connection"]["overrides"] = json!([]), InvalidValue, "state.connection.overrides"),
        (State, &|v| v["tree_view"] = json!("labels-only"), InvalidValue, "state.tree_view"),
        (State, &|v| v["tree_view"] = json!(null), InvalidValue, "state.tree_view"),
        (
            Messages,
            &|v| v[0]["alternates"][0]["content"] = json!(null),
            InvalidValue,
            "messages[0].alternates[0].content",
        ),
        (
            Messages,
            &|v| v[1]["alternates"][0]["participant"] = json!(null),
            InvalidValue,
            "messages[1].alternates[0].participant",
        ),
        (
            Messages,
            &|v| v[1]["alternates"][0]["content_duration"] = json!("1s"),
            InvalidValue,
            "messages[1].alternates[0].content_duration",
        ),
        (Messages, &|v| v[1]["enabled"] = json!("no"), InvalidValue, "messages[1].enabled"),
        (Messages, &|v| v[1]["kind"] = json!("meta"), InvalidValue, "messages[1].kind"),
        (Messages, &|v| v[1]["active_message"] = json!(1), InvalidValue, "messages[1].active_message"),
        (Messages, &|v| v[1]["active_message"] = json!(null), InvalidValue, "messages[1].active_message"),
        (Messages, &|v| v[1]["active_message"] = json!(-1), InvalidValue, "messages[1].active_message"),
        (
            Messages,
            &|v| (v[1]["active_message"], v[1]["alternates"]) = (json!(0), json!([])),
            InvalidValue,
            "messages[1].active_message",
        ),
        (
            Messages,
            &|v| v[0]["alternates"][0]["role"] = json!("narrator"),
            InvalidValue,
            "messages[0].alternates[0].role",
        ),
        (Messages, &|v| v[0]["alternates"][0]["role"] = json!("User"), InvalidValue, "messages[0].alternates[0].role"),
        (Messages, &|v| v[0]["alternates"][0]["role"] = json!(null), InvalidValue, "messages[0].alternates[0].role"),
    ];
    for &(document, edit, expected, path) in cases {
        let error = document_error(document, edit);
        assert_eq!((rejected(&error), error.path()), (expected, Some(path)), "{document:?} at {path}");
    }
}

#[test]
fn malformed_json_names_its_file_or_line() {
    assert!(matches!(
        parse_meta("{").unwrap_err(),
        Error::Parse { path, .. } if path == "meta"
    ));
    assert!(matches!(
        parse_state("").unwrap_err(),
        Error::Parse { path, .. } if path == "state"
    ));
    let text = MESSAGES_TEXT.replacen('\n', "\n\n", 1);
    assert!(matches!(
        parse_messages(&text).unwrap_err(),
        Error::Parse { path, .. } if path == "messages[1]"
    ));
}

#[test]
fn a_directory_without_meta_is_not_a_chat() {
    let dir = scratch::dir("not_a_chat");
    assert!(matches!(
        Bundle::read(&dir).unwrap_err(),
        Error::NotAChat { dir: error_dir } if error_dir == dir
    ));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("state.json"), STATE_TEXT).unwrap();
    fs::write(dir.join("messages.jsonl"), MESSAGES_TEXT).unwrap();
    assert!(matches!(Bundle::read(&dir).unwrap_err(), Error::NotAChat { .. }));
}

#[test]
fn a_missing_state_or_messages_file_is_named() {
    for name in ["state.json", "messages.jsonl"] {
        let dir = scratch::dir(&format!("missing_{name}"));
        full_bundle().write(&dir).unwrap();
        fs::remove_file(dir.join(name)).unwrap();
        assert!(matches!(
            Bundle::read(&dir).unwrap_err(),
            Error::MissingFile { path } if path == dir.join(name)
        ));
    }
}

fn keyed_bundle(id: &str, name: Option<&str>, key: &str) -> Bundle {
    let mut state = bundle::participants_state("User", "Assistant");
    state.connection.overrides = map(json!({
        "provider": "openrouter", "protocol": "chat_completions", "api_key": key
    }));
    Bundle { meta: Meta { id: id.to_owned(), name: name.map(str::to_owned), ..meta() }, state, turns: Vec::new() }
}

#[test]
fn a_bundles_api_key_becomes_an_account_its_chat_overrides() {
    use ashyo::provider::openrouter;
    use ashyo::runtime::Runtime;
    let (paths, runtime) = scratch::prepared("held-key");
    let runtime = port::offline(runtime);
    let credential = json!({"type": "api_key", "api_key": "other"});
    runtime.set_credential(openrouter::KEY, "Tea", credential).unwrap();
    let ids = ["c0ffee01-0000-4000-8000-000000000001", "c0ffee02-0000-4000-8000-000000000002"];
    let ids = ids.map(str::to_owned);
    let unnamed = "c0ffee03-0000-4000-8000-000000000003".to_owned();
    bundle::write(&paths, &keyed_bundle(&ids[0], Some("  Tea "), "chat-key"));
    bundle::write(&paths, &keyed_bundle(&ids[1], Some("Coffee"), "chat-key"));
    bundle::write(&paths, &keyed_bundle(&unnamed, None, "third-key"));
    let overrides = |runtime: &Runtime, id: &str| runtime.open_chat(id).unwrap().state.connection.overrides;
    let expected =
        |account: &str| map(json!({"provider": "openrouter", "protocol": "chat_completions", "account": account}));
    let check = |runtime: &Runtime| {
        assert_eq!(overrides(runtime, &ids[0]), expected("Tea-2"), "a clash suffixed");
        assert_eq!(overrides(runtime, &ids[1]), expected("Tea-2"), "one key, one account");
        assert_eq!(overrides(runtime, &unnamed), expected(&unnamed), "an unnamed chat's id");
        let mut accounts = vec!["Tea".to_owned(), "Tea-2".to_owned(), unnamed.clone()];
        accounts.sort_by_key(|name| name.to_lowercase());
        assert_eq!(runtime.accounts(openrouter::KEY).unwrap(), accounts);
        let key = |name: &str| runtime.api_key(openrouter::KEY, name).unwrap().unwrap();
        assert_eq!(key("Tea-2"), "chat-key");
        assert_eq!(key(&unnamed), "third-key");
    };
    check(&runtime);
    let state = |runtime: &Runtime, id: &str| {
        state_to_string(&Bundle::open(&scratch::listed(runtime, id).unwrap().path).unwrap().state)
    };
    assert!(state(&runtime, &ids[0]).contains("api_key"), "the load writes no chat");
    drop(runtime);
    let runtime = port::offline(scratch::prepare(paths.clone()));
    check(&runtime);
    for id in ids.iter().chain([&unnamed]) {
        assert!(runtime.open_chat(id).unwrap().time_modified > meta().time_modified);
        runtime.close_chat(id).unwrap();
        assert_eq!(runtime.flush(), Vec::<String>::new());
        assert!(!state(&runtime, id).contains("api_key"), "the next save drops the key");
    }
    drop(runtime);
    check(&port::offline(scratch::prepare(paths)));
}

fn passage(seed: usize) -> String {
    const WORDS: [&str; 24] = [
        "lantern", "river", "quietly", "the", "mill", "beyond", "copper", "village", "wind", "and", "stone", "night",
        "a", "bridge", "under", "climbs", "old", "pass", "warm", "of", "glass", "slowly", "tower", "over",
    ];
    let mut state = (seed as u64).wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    let mut text = format!("Passage {seed}.");
    while text.len() < 8192 {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        text.push(' ');
        text.push_str(WORDS[(state >> 33) as usize % WORDS.len()]);
    }
    text
}

fn query<T: rusqlite::types::FromSql>(path: &std::path::Path, sql: &str) -> Vec<T> {
    let connection = rusqlite::Connection::open(path).unwrap();
    let mut statement = connection.prepare(sql).unwrap();
    statement.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
}

#[test]
fn text_is_compressed_against_a_dictionary_trained_at_two_mebibytes_and_again_each_time_it_doubles() {
    let path = scratch::dir("dictionaries").join("chat.db");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut chat = Chat::new(None);
    let add = |chat: &mut Chat, seeds: std::ops::Range<usize>| {
        for seed in seeds {
            let message = HumanMessage::new(chat, &ashyo::config::Config::default(), passage(seed));
            chat.register_turn(Turn::new(Message::Human(message)));
        }
    };
    add(&mut chat, 0..300);
    chat.save(&path).unwrap();
    let first: Vec<i64> = query(&path, "SELECT size FROM dictionary");
    assert_eq!(first.len(), 1);
    assert!(first[0] >= 2 * 1024 * 1024, "{first:?}");
    let plain: Vec<i64> = query(&path, "SELECT sum(size) FROM text WHERE dictionary IS NULL");
    assert_eq!(plain, first, "the rows before it stay without one");
    assert_eq!(query::<i64>(&path, "SELECT count(*) FROM text WHERE dictionary = 1"), [44]);

    add(&mut chat, 300..560);
    chat.save(&path).unwrap();
    let sizes: Vec<i64> = query(&path, "SELECT size FROM dictionary ORDER BY id");
    assert_eq!(sizes.len(), 2);
    assert!(sizes[1] >= 2 * sizes[0], "{sizes:?}");
    let [stored, size] = [query::<i64>(&path, "SELECT sum(length(data)) FROM text")[0], 560 * 8192];
    assert!(stored * 2 < size, "{stored} of {size} bytes");
    let saved = Bundle::open(&path).unwrap();
    assert_eq!(saved.turns, *chat.turns, "every row reads back through its own dictionary");

    let compressed: Vec<Vec<u8>> =
        query(&path, "SELECT m.id FROM message m JOIN text t ON t.id = m.content WHERE t.dictionary IS NOT NULL");
    for id in compressed {
        let id = uuid::Uuid::from_slice(&id).unwrap().to_string();
        chat.change_message(&id, |message| message.edit(String::new())).unwrap();
    }
    chat.save(&path).unwrap();
    let before = fs::metadata(&path).unwrap().len();
    ashyo::chat::sweep(&path, &chat.id).unwrap();
    assert_eq!(query::<i64>(&path, "SELECT id FROM dictionary"), [2], "the newest stays though no row uses it");
    assert_eq!(query::<i64>(&path, "SELECT count(*) FROM text WHERE dictionary IS NOT NULL"), [0]);
    assert_eq!(query::<i64>(&path, "PRAGMA freelist_count"), [0]);
    assert!(fs::metadata(&path).unwrap().len() < before, "the freed space is given back");
}

#[test]
fn a_database_whose_turns_loop_is_refused() {
    let path = scratch::dir("database-loop").join("chat.db");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut chat = Chat::new(None);
    for text in ["Hello.", "Again."] {
        let message = HumanMessage::new(&chat, &ashyo::config::Config::default(), text.to_owned());
        chat.register_turn(Turn::new(Message::Human(message)));
    }
    chat.save(&path).unwrap();
    rusqlite::Connection::open(&path).unwrap().execute("UPDATE turn SET parent = id", []).unwrap();
    let error = Bundle::open(&path).unwrap_err().to_string();
    assert!(error.contains("a turn's parent is not valid"), "{error}");
}
