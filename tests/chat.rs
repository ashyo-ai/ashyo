use std::fs;
use std::path::PathBuf;

use ashyo::chat::{
    Bundle, Error, HumanMessage, Message, Meta, ModelMessage, ParticipantSelection, Participants,
    Prompt, Role, SamplerSelection, Samplers, Selection, State, TemplateSelection, Turn,
    messages_to_string, meta_to_string, parse_messages, parse_meta, parse_state, state_to_string,
};
use serde_json::{Map, Value, json};

#[path = "support/bundle.rs"]
mod bundle;
#[path = "support/json.rs"]
mod json;
#[path = "support/scratch.rs"]
mod scratch;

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
        connection: Selection {
            preset: Some("Local".to_owned()),
            overrides: map(json!({"port": 5001})),
        },
        samplers: Samplers {
            chat_completions: SamplerSelection {
                preset: Some("Creative".to_owned()),
                overrides: map(json!({"temperature": 1.2, "stop": ["\n"]})),
                hidden_groups: vec!["penalties".to_owned()],
            },
            text_completions: SamplerSelection {
                preset: Some("Precise".to_owned()),
                overrides: Map::new(),
                hidden_groups: Vec::new(),
            },
        },
        prompt: Prompt {
            system_prompt: Selection {
                preset: Some("Neutral".to_owned()),
                overrides: map(json!({"content": "Be brief."})),
            },
            context_template: TemplateSelection {
                preset: Some("Default".to_owned()),
            },
            instruct_template: TemplateSelection {
                preset: Some("ChatML".to_owned()),
            },
        },
        participants: Participants {
            persona: ParticipantSelection {
                preset: "User".to_owned(),
                overrides: Map::new(),
            },
            character: ParticipantSelection {
                preset: "Assistant".to_owned(),
                overrides: map(json!({"description": "Kind."})),
            },
        },
        leaf: None,
    }
}

fn human(role: Role, participant: &str, content: &str) -> Message {
    Message::Human(HumanMessage {
        id: "b1d2c3e4-0000-4000-8000-000000000001".to_owned(),
        role,
        participant: participant.to_owned(),
        time_created: ts("2026-08-02T10:04:15.289931Z"),
        time_modified: Some(ts("2026-08-02T10:04:16.000001Z")),
        content: content.to_owned(),
        content_tokens: Some(4),
        content_hash: Some("ab12".to_owned()),
    })
}

fn generated(content: &str) -> Message {
    Message::Model(ModelMessage {
        id: "b1d2c3e4-0000-4000-8000-000000000001".to_owned(),
        role: Role::Assistant,
        participant: "Assistant".to_owned(),
        time_created: ts("2026-08-02T10:04:15.289931Z"),
        time_modified: Some(ts("2026-08-02T10:04:16.000001Z")),
        content: content.to_owned(),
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
            turn(
                true,
                Some(0),
                vec![human(Role::Assistant, "Assistant", "The scene opens.")],
            ),
            turn(true, Some(0), vec![human(Role::User, "User", "Hello.")]),
            turn(
                true,
                Some(1),
                vec![
                    generated("Hi."),
                    generated("Hey there."),
                    generated("Greetings."),
                ],
            ),
            turn(
                false,
                Some(0),
                vec![human(Role::User, "Ünïcödé", "日本語のテキスト — ✓ 🍵")],
            ),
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
        content: String::new(),
        content_tokens: None,
        content_hash: None,
    };
    let null_model = ModelMessage {
        id: "b1d2c3e4-0000-4000-8000-000000000002".to_owned(),
        role: Role::Assistant,
        participant: "Assistant".to_owned(),
        time_created: ts("2026-08-02T10:04:15.289931Z"),
        time_modified: None,
        content: String::new(),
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
    };
    let null_selection = || Selection {
        preset: None,
        overrides: Map::new(),
    };
    let null_sampler = || SamplerSelection {
        preset: None,
        overrides: Map::new(),
        hidden_groups: Vec::new(),
    };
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
            Turn {
                time_modified: None,
                ..turn(true, None, Vec::new())
            },
            Turn {
                time_modified: None,
                ..turn(
                    true,
                    Some(0),
                    vec![Message::Model(null_model), Message::Human(null_human)],
                )
            },
        ],
    }
}

fn round_trip(name: &str, bundle: &Bundle) {
    let dir = scratch::dir(name);
    bundle.write(&dir).unwrap();
    assert_eq!(&Bundle::read(&dir).unwrap(), bundle);
    let names = |dir: &PathBuf| {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    assert_eq!(names(&dir), ["messages.jsonl", "meta.json", "state.json"]);
}

#[test]
fn full_bundle_round_trips() {
    round_trip("full", &full_bundle());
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
fn empty_transcript_round_trips_as_an_empty_file() {
    let bundle = Bundle {
        turns: Vec::new(),
        ..full_bundle()
    };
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
      },
      "hidden_groups": [
        "penalties"
      ]
    },
    "text_completions": {
      "preset": "Precise",
      "overrides": {},
      "hidden_groups": []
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
    vec![
        turn(true, Some(0), vec![human(Role::User, "User", "Hello.")]),
        turn(false, Some(0), vec![generated("Hi.")]),
    ]
}

const MESSAGES_TEXT: &str = concat!(
    r#"{"kind":"turn","id":"a38c453f-749b-4fdd-9b10-1fc566c03e11","enabled":true,"time_created":"2026-08-02T10:04:15.291899Z","time_modified":"2026-08-02T10:04:15.292679Z","active_message":0,"alternates":[{"id":"b1d2c3e4-0000-4000-8000-000000000001","role":"user","participant":"User","time_created":"2026-08-02T10:04:15.289931Z","time_modified":"2026-08-02T10:04:16.000001Z","content":"Hello.","content_tokens":4,"content_hash":"ab12","generated":false}]}"#,
    "\n",
    r#"{"kind":"turn","id":"a38c453f-749b-4fdd-9b10-1fc566c03e11","enabled":false,"time_created":"2026-08-02T10:04:15.291899Z","time_modified":"2026-08-02T10:04:15.292679Z","active_message":0,"alternates":[{"id":"b1d2c3e4-0000-4000-8000-000000000001","role":"assistant","participant":"Assistant","time_created":"2026-08-02T10:04:15.289931Z","time_modified":"2026-08-02T10:04:16.000001Z","content":"Hi.","content_tokens":4,"content_hash":"ab12","generated":true,"provider":"KoboldCpp","model":"mistral","reasoning":"Think.","completion_tokens":12,"reasoning_tokens":3,"reasoning_hash":"cd34","content_duration":1.25,"reasoning_duration":0.5,"reply_received_time":"2026-08-02T10:04:17.123456Z","finish_reason":"stop"}]}"#,
    "\n",
);

#[test]
fn files_have_the_exact_wire_text() {
    let dir = scratch::dir("wire");
    let bundle = Bundle {
        meta: meta(),
        state: state(),
        turns: small_turns(),
    };
    bundle.write(&dir).unwrap();
    let read = |name| fs::read_to_string(dir.join(name)).unwrap();
    assert_eq!(read("meta.json"), META_TEXT);
    assert_eq!(read("state.json"), STATE_TEXT);
    assert_eq!(read("messages.jsonl"), MESSAGES_TEXT);
    assert_eq!(parse_meta(META_TEXT).unwrap(), bundle.meta);
    assert_eq!(parse_state(STATE_TEXT).unwrap(), bundle.state);
    assert_eq!(parse_messages(MESSAGES_TEXT).unwrap(), bundle.turns);
}

/// The second, labeled, hanging from the first and the leaf.
fn tree_bundle() -> Bundle {
    let mut turns = small_turns();
    turns[0].id = "a38c453f-749b-4fdd-9b10-1fc566c03e10".to_owned();
    turns[1].parent = Some(turns[0].id.clone());
    turns[1].label = Some("Kept — ✓".to_owned());
    Bundle {
        meta: meta(),
        state: State {
            leaf: Some(turns[1].id.clone()),
            ..state()
        },
        turns,
    }
}

#[test]
fn a_parent_a_label_and_the_leaf_are_written_only_when_set() {
    let bundle = tree_bundle();
    round_trip("tree", &bundle);
    let messages = messages_to_string(&bundle.turns);
    let lines: Vec<&str> = messages.lines().collect();
    assert!(
        lines[0].starts_with(
            r#"{"kind":"turn","id":"a38c453f-749b-4fdd-9b10-1fc566c03e10","enabled":true,"#
        ),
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
    let state = state_to_string(&bundle.state);
    assert!(
        state.ends_with(concat!(
            "  },\n",
            r#"  "leaf": "a38c453f-749b-4fdd-9b10-1fc566c03e11""#,
            "\n}"
        )),
        "{state}"
    );
    assert!(!STATE_TEXT.contains("leaf") && !MESSAGES_TEXT.contains("parent"));
    assert!(!MESSAGES_TEXT.contains("label"));
    assert_eq!(parse_state(&state).unwrap(), bundle.state);
    assert_eq!(parse_messages(&messages).unwrap(), bundle.turns);
}

#[test]
fn a_parent_must_name_a_turn_of_the_file_and_never_lead_back_to_its_turn() {
    for (parent, line) in [
        (json!("zz"), 1),
        (json!(null), 1),
        (json!(5), 1),
        (json!("a38c453f-749b-4fdd-9b10-1fc566c03e11"), 1),
    ] {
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
fn a_written_label_must_be_one_a_turn_can_hold() {
    for label in [
        json!(""),
        json!(" padded"),
        json!("two\nlines"),
        json!("é".repeat(81)),
        json!(null),
    ] {
        let (error, path) = messages_error(|values| {
            values[1]["label"] = label.clone();
        });
        assert!(matches!(error, Error::InvalidValue { .. }), "{label}");
        assert_eq!(path, "messages[1].label", "{label}");
    }
    let mut values = messages_values();
    values[1]["label"] = json!("é".repeat(80));
    assert!(parse_messages(&messages_text(&values)).is_ok());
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
    for text in [
        "1970-01-01T00:00:00.000000Z",
        "2026-08-02T10:04:15.282725Z",
        "2026-12-31T23:59:59.999999Z",
    ] {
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
    MESSAGES_TEXT
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn messages_text(values: &[Value]) -> String {
    values.iter().map(|value| format!("{value}\n")).collect()
}

fn messages_error(edit: impl FnOnce(&mut Vec<Value>)) -> (Error, String) {
    let mut values = messages_values();
    edit(&mut values);
    let error = parse_messages(&messages_text(&values)).unwrap_err();
    let path = error.path().expect("a validation error").to_owned();
    (error, path)
}

fn alternate(values: &mut [Value], line: usize) -> &mut Map<String, Value> {
    values[line]["alternates"][0].as_object_mut().unwrap()
}

#[test]
fn unknown_keys_are_rejected_with_their_path() {
    let mut meta = meta_value();
    meta["extra"] = json!("x");
    let error = parse_meta(&meta.to_string()).unwrap_err();
    assert!(matches!(error, Error::UnknownKey { .. }));
    assert_eq!(error.path(), Some("meta.extra"));

    let mut state = state_value();
    state["samplers"]["text_completions"]["extra"] = json!(1);
    let error = parse_state(&state.to_string()).unwrap_err();
    assert!(matches!(error, Error::UnknownKey { .. }));
    assert_eq!(error.path(), Some("state.samplers.text_completions.extra"));

    let mut state = state_value();
    state["prompt"]["context_template"]["overrides"] = json!({});
    let error = parse_state(&state.to_string()).unwrap_err();
    assert_eq!(
        error.path(),
        Some("state.prompt.context_template.overrides")
    );

    let (error, path) = messages_error(|values| {
        alternate(values, 1).insert("extra".to_owned(), json!("Assistant"));
    });
    assert!(matches!(error, Error::UnknownKey { .. }));
    assert_eq!(path, "messages[1].alternates[0].extra");

    let (error, path) = messages_error(|values| {
        values[0]["extra"] = json!(0);
    });
    assert!(matches!(error, Error::UnknownKey { .. }));
    assert_eq!(path, "messages[0].extra");
}

#[test]
fn missing_keys_are_rejected_with_their_path() {
    let mut meta = meta_value();
    meta.as_object_mut().unwrap().remove("time_saved");
    let error = parse_meta(&meta.to_string()).unwrap_err();
    assert!(matches!(error, Error::MissingKey { .. }));
    assert_eq!(error.path(), Some("meta.time_saved"));

    let mut state = state_value();
    state["samplers"]["chat_completions"]
        .as_object_mut()
        .unwrap()
        .remove("preset");
    let error = parse_state(&state.to_string()).unwrap_err();
    assert!(matches!(error, Error::MissingKey { .. }));
    assert_eq!(error.path(), Some("state.samplers.chat_completions.preset"));

    let (error, path) = messages_error(|values| {
        alternate(values, 1).remove("finish_reason");
    });
    assert!(matches!(error, Error::MissingKey { .. }));
    assert_eq!(path, "messages[1].alternates[0].finish_reason");

    let (error, path) = messages_error(|values| {
        alternate(values, 0).remove("generated");
    });
    assert!(matches!(error, Error::MissingKey { .. }));
    assert_eq!(path, "messages[0].alternates[0].generated");

    for line in [0, 1] {
        let (error, path) = messages_error(|values| {
            alternate(values, line).remove("participant");
        });
        assert!(matches!(error, Error::MissingKey { .. }));
        assert_eq!(path, format!("messages[{line}].alternates[0].participant"));
    }
}

#[test]
fn wrong_types_are_rejected_with_their_path() {
    let mut meta = meta_value();
    meta["name"] = json!(5);
    let error = parse_meta(&meta.to_string()).unwrap_err();
    assert!(matches!(error, Error::InvalidValue { .. }));
    assert_eq!(error.path(), Some("meta.name"));

    let mut meta = meta_value();
    meta["personas"] = json!(["User", 1]);
    assert_eq!(
        parse_meta(&meta.to_string()).unwrap_err().path(),
        Some("meta.personas[1]")
    );

    let mut meta = meta_value();
    meta["turn_count"] = json!(-1);
    assert_eq!(
        parse_meta(&meta.to_string()).unwrap_err().path(),
        Some("meta.turn_count")
    );

    let mut state = state_value();
    state["participants"]["persona"]["preset"] = Value::Null;
    let error = parse_state(&state.to_string()).unwrap_err();
    assert!(matches!(error, Error::InvalidValue { .. }));
    assert_eq!(error.path(), Some("state.participants.persona.preset"));

    let mut state = state_value();
    state["samplers"]["chat_completions"]["hidden_groups"] = json!([""]);
    assert_eq!(
        parse_state(&state.to_string()).unwrap_err().path(),
        Some("state.samplers.chat_completions.hidden_groups[0]")
    );

    let mut state = state_value();
    state["connection"]["overrides"] = json!([]);
    assert_eq!(
        parse_state(&state.to_string()).unwrap_err().path(),
        Some("state.connection.overrides")
    );

    let (error, path) = messages_error(|values| {
        alternate(values, 0).insert("content".to_owned(), json!(null));
    });
    assert!(matches!(error, Error::InvalidValue { .. }));
    assert_eq!(path, "messages[0].alternates[0].content");

    let (error, path) = messages_error(|values| {
        alternate(values, 1).insert("participant".to_owned(), json!(null));
    });
    assert!(matches!(error, Error::InvalidValue { .. }));
    assert_eq!(path, "messages[1].alternates[0].participant");

    let (_, path) = messages_error(|values| {
        alternate(values, 1).insert("content_duration".to_owned(), json!("1s"));
    });
    assert_eq!(path, "messages[1].alternates[0].content_duration");

    let (_, path) = messages_error(|values| {
        values[1]["enabled"] = json!("no");
    });
    assert_eq!(path, "messages[1].enabled");
}

#[test]
fn active_message_must_index_an_alternate() {
    for (active, alternates) in [
        (json!(1), true),
        (json!(null), true),
        (json!(0), false),
        (json!(-1), true),
    ] {
        let (error, path) = messages_error(|values| {
            values[1]["active_message"] = active;
            if !alternates {
                values[1]["alternates"] = json!([]);
            }
        });
        assert!(matches!(error, Error::InvalidValue { .. }));
        assert_eq!(path, "messages[1].active_message");
    }
}

#[test]
fn bad_kinds_are_rejected() {
    let mut meta = meta_value();
    meta["kind"] = json!("state");
    let error = parse_meta(&meta.to_string()).unwrap_err();
    assert!(matches!(error, Error::InvalidValue { .. }));
    assert_eq!(error.path(), Some("meta.kind"));

    let mut state = state_value();
    state.as_object_mut().unwrap().remove("kind");
    let error = parse_state(&state.to_string()).unwrap_err();
    assert!(matches!(error, Error::MissingKey { .. }));
    assert_eq!(error.path(), Some("state.kind"));

    let (error, path) = messages_error(|values| {
        values[1]["kind"] = json!("meta");
    });
    assert!(matches!(error, Error::InvalidValue { .. }));
    assert_eq!(path, "messages[1].kind");
}

#[test]
fn bad_roles_are_rejected() {
    for role in [
        json!("system"),
        json!("narrator"),
        json!("User"),
        json!(null),
    ] {
        let (error, path) = messages_error(|values| {
            alternate(values, 0).insert("role".to_owned(), role);
        });
        assert!(matches!(error, Error::InvalidValue { .. }));
        assert_eq!(path, "messages[0].alternates[0].role");
    }
}

#[test]
fn model_fields_on_a_human_message_are_rejected() {
    let (error, path) = messages_error(|values| {
        alternate(values, 0).insert("provider".to_owned(), json!(null));
    });
    assert!(matches!(error, Error::UnknownKey { .. }));
    assert_eq!(path, "messages[0].alternates[0].provider");

    let (error, path) = messages_error(|values| {
        alternate(values, 1).insert("generated".to_owned(), json!(false));
    });
    assert!(matches!(error, Error::UnknownKey { .. }));
    assert_eq!(path, "messages[1].alternates[0].provider");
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
    assert!(matches!(
        Bundle::read(&dir).unwrap_err(),
        Error::NotAChat { .. }
    ));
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

// API keys moved to accounts.

/// A bundle on OpenRouter overriding its API key with `key`, named `name`.
fn keyed_bundle(id: &str, name: Option<&str>, key: &str) -> Bundle {
    let mut state = bundle::participants_state("User", "Assistant");
    state.connection.overrides = map(json!({
        "provider": "openrouter", "protocol": "chat_completions", "api_key": key
    }));
    Bundle {
        meta: Meta {
            id: id.to_owned(),
            name: name.map(str::to_owned),
            ..meta()
        },
        state,
        turns: Vec::new(),
    }
}

#[test]
fn a_bundles_api_key_becomes_an_account_its_chat_overrides() {
    use ashyo::provider::openrouter;
    use ashyo::runtime::Runtime;
    let (paths, runtime) = scratch::prepared("held-key");
    let credential = json!({"type": "api_key", "api_key": "other"});
    runtime
        .set_credential(openrouter::KEY, "Tea", credential)
        .unwrap();
    let ids = [
        "c0ffee00-0000-4000-8000-000000000001",
        "c0ffee00-0000-4000-8000-000000000002",
    ];
    let ids = ids.map(str::to_owned);
    let unnamed = "c0ffee00-0000-4000-8000-000000000003".to_owned();
    bundle::write(&paths, &keyed_bundle(&ids[0], Some("  Tea "), "chat-key"));
    bundle::write(&paths, &keyed_bundle(&ids[1], Some("Coffee"), "chat-key"));
    bundle::write(&paths, &keyed_bundle(&unnamed, None, "third-key"));
    let overrides =
        |runtime: &Runtime, id: &str| runtime.open_chat(id).unwrap().state.connection.overrides;
    let expected = |account: &str| {
        map(json!({"provider": "openrouter", "protocol": "chat_completions", "account": account}))
    };
    let check = |runtime: &Runtime| {
        assert_eq!(
            overrides(runtime, &ids[0]),
            expected("Tea-2"),
            "a clash suffixed"
        );
        assert_eq!(
            overrides(runtime, &ids[1]),
            expected("Tea-2"),
            "one key, one account"
        );
        assert_eq!(
            overrides(runtime, &unnamed),
            expected(&unnamed),
            "an unnamed chat's id"
        );
        let mut accounts = vec!["Tea".to_owned(), "Tea-2".to_owned(), unnamed.clone()];
        accounts.sort_by_key(|name| name.to_lowercase());
        assert_eq!(runtime.accounts(openrouter::KEY).unwrap(), accounts);
        let key = |name: &str| runtime.api_key(openrouter::KEY, name).unwrap().unwrap();
        assert_eq!(key("Tea-2"), "chat-key");
        assert_eq!(key(&unnamed), "third-key");
    };
    check(&runtime);
    let state = |id: &str| fs::read_to_string(paths.chats_dir.join(id).join("state.json")).unwrap();
    assert!(
        state(&ids[0]).contains("api_key"),
        "the load writes no bundle"
    );
    drop(runtime);
    let runtime = Runtime::prepare(paths.clone()).unwrap();
    check(&runtime);
    for id in ids.iter().chain([&unnamed]) {
        assert!(runtime.open_chat(id).unwrap().time_modified > meta().time_modified);
        runtime.close_chat(id).unwrap();
        assert!(
            !state(id).contains("api_key"),
            "the next save drops the key"
        );
    }
    drop(runtime);
    check(&Runtime::prepare(paths).unwrap());
}
