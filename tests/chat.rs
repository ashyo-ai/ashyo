use std::fs;
use std::sync::Arc;

use ashyo::chat::{
    Bundle, Chat, Error, HumanMessage, Message, Meta, ModelMessage, ParticipantSelection, Participants, Prompt, Role,
    SWIPE_LIMIT, SamplerSelection, Samplers, Selection, State, Store, TemplateSelection, Timestamp, Timing,
    TreeViewKind, Turn, parse_state, state_to_string,
};
use ashyo::config::{LoreInsertionStrategy, LoreSettings};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::bundle;
use crate::json;
use crate::scratch;

use bundle::{shared, ts};
use json::map;

fn parsed(text: &str) -> Uuid {
    Uuid::parse_str(text).unwrap()
}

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
        lore: LoreSettings {
            books: vec!["World".to_owned(), "Kingdoms".to_owned()],
            lore_scan_depth: 4,
            lore_insertion_strategy: LoreInsertionStrategy::ChatFirst,
            ..LoreSettings::default()
        },
        leaf: None,
        tree_view: TreeViewKind::All,
    }
}

fn human(role: Role, participant: &str, content: &str) -> Message {
    Message::Human(HumanMessage {
        id: parsed("b1d2c3e4-0000-4000-8000-000000000001"),
        role,
        participant: participant.into(),
        time_created: ts("2026-08-02T10:04:15.289931Z"),
        time_modified: Some(ts("2026-08-02T10:04:16.000001Z")),
        content: Arc::new(content.into()),
        content_tokens: Some(4),
        content_hash: Some([0xab; 16]),
        moved: false,
    })
}

fn generated(content: &str) -> Message {
    Message::Model(Box::new(ModelMessage {
        id: parsed("b1d2c3e4-0000-4000-8000-000000000001"),
        role: Role::Assistant,
        participant: "Assistant".into(),
        time_created: ts("2026-08-02T10:04:15.289931Z"),
        time_modified: Some(ts("2026-08-02T10:04:16.000001Z")),
        content: Arc::new(content.into()),
        content_tokens: Some(4),
        content_hash: Some([0xab; 16]),
        provider: Some("KoboldCpp".into()),
        model: Some("mistral".into()),
        reasoning: Arc::new("Think.".into()),
        completion_tokens: 12,
        reasoning_tokens: 3,
        reasoning_hash: Some([0xcd; 16]),
        timing: Timing {
            content_duration: 1.25,
            reasoning_duration: 0.5,
            reply_received_time: Some(ts("2026-08-02T10:04:17.123456Z")),
        },
        finish_reason: Some("stop".to_owned()),
        moved: false,
    }))
}

fn turn(enabled: bool, active_message: Option<u16>, alternates: Vec<Message>) -> Turn {
    Turn {
        id: parsed("a38c453f-749b-4fdd-9b10-1fc566c03e11"),
        parent: None,
        label: None,
        enabled,
        time_created: ts("2026-08-02T10:04:15.291899Z"),
        time_modified: Some(ts("2026-08-02T10:04:15.292679Z")),
        active_message,
        alternates,
        shares: None,
        copy_of: None,
    }
}

fn full_bundle() -> Bundle {
    Bundle {
        meta: meta(),
        state: state(),
        turns: shared(vec![
            turn(true, Some(0), vec![human(Role::Assistant, "Assistant", "The scene opens.")]),
            turn(true, Some(0), vec![human(Role::User, "User", "Hello.")]),
            turn(true, Some(1), vec![generated("Hi."), generated("Hey there."), generated("Greetings.")]),
            turn(false, Some(0), vec![human(Role::User, "Ünïcödé", "日本語のテキスト — ✓ 🍵")]),
        ]),
        draft: "Half a thought — ✓\n🍵".to_owned(),
    }
}

fn null_bundle() -> Bundle {
    let null_human = HumanMessage {
        id: parsed("b1d2c3e4-0000-4000-8000-000000000002"),
        role: Role::Assistant,
        participant: "Assistant".into(),
        time_created: ts("2026-08-02T10:04:15.289931Z"),
        time_modified: None,
        content: Arc::default(),
        content_tokens: None,
        content_hash: None,
        moved: false,
    };
    let null_model = ModelMessage {
        id: parsed("b1d2c3e4-0000-4000-8000-000000000002"),
        role: Role::Assistant,
        participant: "Assistant".into(),
        time_created: ts("2026-08-02T10:04:15.289931Z"),
        time_modified: None,
        content: Arc::default(),
        content_tokens: None,
        content_hash: None,
        provider: None,
        model: None,
        reasoning: Arc::default(),
        completion_tokens: 0,
        reasoning_tokens: 0,
        reasoning_hash: None,
        timing: Timing::default(),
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
        turns: shared(vec![
            Turn { time_modified: None, ..turn(true, None, Vec::new()) },
            Turn {
                time_modified: None,
                ..turn(true, Some(0), vec![Message::Model(Box::new(null_model)), Message::Human(null_human)])
            },
        ]),
        draft: String::new(),
    }
}

fn unique_ids(bundle: &Bundle) -> Bundle {
    let mut bundle = bundle.clone();
    let renamed = |old: Uuid, turns: &[Arc<Turn>]| {
        let index = turns.iter().position(|turn| turn.id == old).unwrap();
        parsed(&format!("a38c453f-749b-4fdd-9b10-{index:012}"))
    };
    let turns = bundle.turns.clone();
    bundle.state.leaf = bundle.state.leaf.map(|leaf| renamed(leaf, &turns));
    for (t, turn) in bundle.turns.iter_mut().map(Arc::make_mut).enumerate() {
        turn.id = parsed(&format!("a38c453f-749b-4fdd-9b10-{t:012}"));
        turn.parent = turn.parent.map(|parent| renamed(parent, &turns));
        for (m, message) in turn.alternates.iter_mut().enumerate() {
            let id = parsed(&format!("b1d2c3e4-0000-4000-8000-{t:06}{m:06}"));
            match message {
                Message::Human(message) => message.id = id,
                Message::Model(message) => message.id = id,
            }
        }
    }
    bundle
}

fn round_trip(name: &str, bundle: &Bundle) {
    let bundle = unique_ids(bundle);
    let store = Store::new(scratch::dir(name).join("chat.db"));
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    let mut chat = Chat::from_bundle(bundle.clone());
    chat.save(&store).unwrap();
    let saved = store.open().unwrap();
    assert_eq!(saved.turns, bundle.turns);
    let fitted = saved.turns.iter().all(|turn| turn.alternates.capacity() == turn.alternates.len());
    assert!(fitted, "each turn's messages are held in a list sized to them");
    assert_eq!((saved.meta, saved.state, saved.draft), (chat.meta(), chat.state, bundle.draft.clone()));
    let draft: Option<String> = (rusqlite::Connection::open(store.path()).unwrap())
        .query_row("SELECT draft FROM chat", [], |row| row.get(0))
        .unwrap();
    assert_eq!(draft, Some(bundle.draft).filter(|draft| !draft.is_empty()), "an empty draft is stored as NULL");
}

#[test]
fn a_path_longer_than_one_message_query_loads_every_message_onto_its_own_turn() {
    let store = Store::new(scratch::dir("long-path").join("chat.db"));
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    let id = |n: usize| parsed(&format!("a38c453f-749b-4fdd-9b10-{n:012}"));
    let said = |n: usize, parent: usize, text: String| {
        let mut said = human(if n.is_multiple_of(2) { Role::User } else { Role::Assistant }, "Ada", &text);
        if let Message::Human(message) = &mut said {
            message.id = parsed(&format!("b1d2c3e4-0000-4000-8000-{n:012}"));
        }
        Turn { id: id(n), parent: parent.checked_sub(1).map(id), ..turn(true, Some(0), vec![said]) }
    };
    let mut turns: Vec<Turn> = (0..8200).map(|n| said(n, n, format!("Line {}.", n % 8000))).collect();
    turns.insert(8000, said(9000, 7999, "Aside.".to_owned()));
    let bundle = Bundle { state: State { leaf: Some(id(8199)), ..state() }, turns: shared(turns), ..full_bundle() };
    store.save(&bundle).unwrap();
    let loaded = Chat::load(&store, &ashyo::config::Config::default()).unwrap();
    assert_eq!(
        *loaded.turns, bundle.turns,
        "a full chunk of path turns, the rest, a branch, texts shared within and across chunks"
    );
}

#[test]
fn a_summed_duration_round_trips_to_the_same_bits() {
    let mut bundle = full_bundle();
    let Message::Model(model) = &mut Arc::make_mut(&mut bundle.turns[2]).alternates[0] else {
        panic!("a generated message");
    };
    model.timing.content_duration = 1.4004539999999999;
    model.timing.reasoning_duration = 0.1 + 0.2;
    round_trip("summed-durations", &bundle);
}

#[test]
fn a_token_count_past_the_largest_a_message_holds_reads_as_the_largest() {
    let store = Store::new(scratch::dir("huge-token-counts").join("chat.db"));
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    store.save(&unique_ids(&full_bundle())).unwrap();
    let huge = "UPDATE message SET content_tokens = ?1, completion_tokens = ?1, reasoning_tokens = ?1 WHERE generated";
    rusqlite::Connection::open(store.path()).unwrap().execute(huge, [1_i64 << 40]).unwrap();
    let saved = store.open().unwrap();
    let Message::Model(model) = &saved.turns[2].alternates[0] else {
        panic!("a generated message");
    };
    let counts = (model.content_tokens, model.completion_tokens, model.reasoning_tokens);
    assert_eq!(counts, (Some(u32::MAX), u32::MAX, u32::MAX));
}

#[test]
fn nulls_round_trip() {
    let bundle = null_bundle();
    round_trip("nulls", &bundle);
    let state = state_to_string(&bundle.state);
    assert_eq!(state.matches(r#""preset": null"#).count(), 6, "{state}");
}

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
  },
  "lore": {
    "books": [
      "World",
      "Kingdoms"
    ],
    "lore_scan_depth": 4,
    "lore_budget_percent": 25,
    "lore_budget_cap": 0,
    "lore_min_activations": 0,
    "lore_min_activations_depth": 0,
    "lore_recursive": true,
    "lore_max_recursion_steps": 0,
    "lore_insertion_strategy": "chat_first",
    "lore_include_names": true,
    "lore_case_sensitive": false,
    "lore_match_whole_words": true,
    "lore_group_scoring": false
  }
}"#;

fn small_turns() -> Vec<Turn> {
    vec![turn(true, Some(0), vec![human(Role::User, "User", "Hello.")]), turn(false, Some(0), vec![generated("Hi.")])]
}

#[test]
fn a_system_message_is_written_and_read_under_the_system_role() {
    let turns = vec![turn(true, Some(0), vec![human(Role::System, "System", "The storm passes.")])];
    round_trip("system", &Bundle { turns: shared(turns), ..full_bundle() });
}

#[test]
fn the_state_has_the_exact_wire_text() {
    assert_eq!(state_to_string(&state()), STATE_TEXT);
    assert_eq!(parse_state(STATE_TEXT).unwrap(), state());
}

fn tree_bundle() -> Bundle {
    let mut turns = small_turns();
    turns[0].id = parsed("a38c453f-749b-4fdd-9b10-1fc566c03e10");
    turns[1].parent = Some(turns[0].id);
    turns[1].label = Some("Kept — ✓".to_owned());
    turns[1].copy_of = Some(parsed("a38c453f-749b-4fdd-9b10-1fc566c03e19"));
    if let Message::Model(message) = &mut turns[1].alternates[0] {
        message.moved = true;
    }
    let state = State { leaf: Some(turns[1].id), tree_view: TreeViewKind::ActiveBranch, ..state() };
    Bundle { meta: meta(), state, turns: shared(turns), draft: String::new() }
}

#[test]
fn a_tree_round_trips_and_its_state_writes_leaf_and_tree_view_only_when_set() {
    let bundle = tree_bundle();
    round_trip("tree", &bundle);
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
    assert!(!STATE_TEXT.contains("leaf") && !STATE_TEXT.contains("tree_view"));
    let mut all = state_value();
    all["tree_view"] = json!("all");
    assert_eq!(parse_state(&all.to_string()).unwrap(), self::state(), "all, written out, reads as when left out");
    assert_eq!(parse_state(&state).unwrap(), bundle.state);
}

#[test]
fn the_leaf_must_name_a_turn_of_the_chat() {
    let mut state = state_value();
    state["leaf"] = json!(null);
    let error = parse_state(&state.to_string()).unwrap_err();
    assert_eq!(error.path(), Some("state.leaf"));

    let store = Store::new(scratch::dir("stray-leaf").join("chat.db"));
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    let mut bundle = unique_ids(&tree_bundle());
    bundle.state.leaf = Some(parsed("a38c453f-749b-4fdd-9b10-1fc566c03e12"));
    store.save(&bundle).unwrap();
    let error = store.open().unwrap_err().to_string();
    assert!(error.contains("the leaf is not valid"), "{error}");
}

#[test]
fn a_time_holds_every_microsecond_jiff_supports_in_eight_bytes() {
    let last = jiff::Timestamp::from_second(jiff::Timestamp::MAX.as_second()).unwrap();
    for time in [jiff::Timestamp::MIN, jiff::Timestamp::UNIX_EPOCH, last] {
        let microseconds = time.as_microsecond();
        assert_eq!(Timestamp::from_microsecond(microseconds).map(Timestamp::as_microsecond), Some(microseconds));
    }
    assert_eq!(Timestamp::from_microsecond(i64::MIN), None);
    let past = serde_json::from_value::<Timestamp>(json!(format!("{:.6}", jiff::Timestamp::MAX)));
    assert!(past.is_err(), "a time past the last microsecond jiff reads back is refused, not a crash");
    assert_eq!(size_of::<Option<Timestamp>>(), 8);
}

#[test]
fn timestamps_round_trip_exactly() {
    for text in ["1970-01-01T00:00:00.000000Z", "2026-08-02T10:04:15.282725Z", "2026-12-31T23:59:59.999999Z"] {
        let timestamp: Timestamp = serde_json::from_value(json!(text)).unwrap();
        assert_eq!(timestamp.to_string(), text);
        assert_eq!(serde_json::to_value(timestamp).unwrap(), json!(text));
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
        assert!(serde_json::from_value::<Timestamp>(json!(text)).is_err(), "{text}");
    }
}

fn state_value() -> Value {
    serde_json::from_str(STATE_TEXT).unwrap()
}

fn state_error(edit: &dyn Fn(&mut Value)) -> Error {
    let mut value = state_value();
    edit(&mut value);
    parse_state(&value.to_string()).unwrap_err()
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

fn remove(value: &mut Value, key: &str) {
    value.as_object_mut().unwrap().shift_remove(key);
}

#[test]
fn a_bad_key_or_value_is_rejected_with_its_path() {
    use Rejected::*;
    type Case<'a> = (&'a dyn Fn(&mut Value), Rejected, &'a str);
    let cases: &[Case] = &[
        (
            &|v| v["samplers"]["text_completions"]["extra"] = json!(1),
            UnknownKey,
            "state.samplers.text_completions.extra",
        ),
        (&|v| v["samplers"]["extra"] = json!({}), UnknownKey, "state.samplers.extra"),
        (
            &|v| v["prompt"]["context_template"]["overrides"] = json!({}),
            UnknownKey,
            "state.prompt.context_template.overrides",
        ),
        (&|v| remove(v, "kind"), MissingKey, "state.kind"),
        (
            &|v| remove(&mut v["samplers"]["chat_completions"], "preset"),
            MissingKey,
            "state.samplers.chat_completions.preset",
        ),
        (&|v| v["participants"]["persona"]["preset"] = Value::Null, InvalidValue, "state.participants.persona.preset"),
        (&|v| v["connection"]["overrides"] = json!([]), InvalidValue, "state.connection.overrides"),
        (&|v| remove(v, "lore"), MissingKey, "state.lore"),
        (&|v| remove(&mut v["lore"], "books"), MissingKey, "state.lore.books"),
        (&|v| v["lore"]["extra"] = json!(1), UnknownKey, "state.lore.extra"),
        (&|v| v["lore"]["books"] = json!("World"), InvalidValue, "state.lore.books"),
        (&|v| v["lore"]["books"] = json!(["World", 1]), InvalidValue, "state.lore.books"),
        (&|v| remove(&mut v["lore"], "lore_group_scoring"), MissingKey, "state.lore.lore_group_scoring"),
        (&|v| v["lore"]["lore_scan_depth"] = json!(1001), InvalidValue, "state.lore.lore_scan_depth"),
        (
            &|v| v["lore"]["lore_insertion_strategy"] = json!("global_first"),
            InvalidValue,
            "state.lore.lore_insertion_strategy",
        ),
        (
            &|v| (v["lore"]["lore_min_activations"], v["lore"]["lore_max_recursion_steps"]) = (json!(1), json!(2)),
            InvalidValue,
            "state.lore.lore_max_recursion_steps",
        ),
        (&|v| v["tree_view"] = json!("labels-only"), InvalidValue, "state.tree_view"),
        (&|v| v["tree_view"] = json!(null), InvalidValue, "state.tree_view"),
    ];
    for &(edit, expected, path) in cases {
        let error = state_error(edit);
        assert_eq!((rejected(&error), error.path()), (expected, Some(path)), "at {path}");
    }
}

#[test]
fn malformed_state_json_names_the_state() {
    assert!(matches!(
        parse_state("").unwrap_err(),
        Error::Parse { path, .. } if path == "state"
    ));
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

fn query<T: rusqlite::types::FromSql>(store: &Store, sql: &str) -> Vec<T> {
    let connection = rusqlite::Connection::open(store.path()).unwrap();
    let mut statement = connection.prepare(sql).unwrap();
    statement.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
}

#[test]
fn text_is_compressed_against_a_dictionary_trained_at_two_mebibytes_and_again_each_time_it_doubles() {
    let store = Store::new(scratch::dir("dictionaries").join("chat.db"));
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    let mut chat = Chat::new(None);
    let add = |chat: &mut Chat, seeds: std::ops::Range<usize>| {
        for seed in seeds {
            let message = HumanMessage::new(chat, &ashyo::config::Config::default(), passage(seed));
            chat.register_turn(Turn::new(Message::Human(message)));
        }
    };
    add(&mut chat, 0..300);
    chat.save(&store).unwrap();
    let first: Vec<i64> = query(&store, "SELECT size FROM dictionary");
    assert_eq!(first.len(), 1);
    assert!(first[0] >= 2 * 1024 * 1024, "{first:?}");
    let plain: Vec<i64> = query(&store, "SELECT sum(size) FROM text WHERE dictionary IS NULL");
    assert_eq!(plain, first, "the rows before it stay without one");
    assert_eq!(query::<i64>(&store, "SELECT count(*) FROM text WHERE dictionary = 1"), [44]);

    add(&mut chat, 300..560);
    chat.save(&store).unwrap();
    let sizes: Vec<i64> = query(&store, "SELECT size FROM dictionary ORDER BY id");
    assert_eq!(sizes.len(), 2);
    assert!(sizes[1] >= 2 * sizes[0], "{sizes:?}");
    let [stored, size] = [query::<i64>(&store, "SELECT sum(length(data)) FROM text")[0], 560 * 8192];
    assert!(stored * 2 < size, "{stored} of {size} bytes");
    let saved = store.open().unwrap();
    assert_eq!(saved.turns, *chat.turns, "every row reads back through its own dictionary");

    let compressed: Vec<Vec<u8>> =
        query(&store, "SELECT m.id FROM message m JOIN text t ON t.id = m.content WHERE t.dictionary IS NOT NULL");
    for id in compressed {
        let id = Uuid::from_slice(&id).unwrap();
        let turn = chat.message_turn(id).unwrap().id;
        chat.change_message(turn, id, |message| message.edit(String::new())).unwrap();
    }
    chat.save(&store).unwrap();
    let before = fs::metadata(store.path()).unwrap().len();
    store.sweep(&chat.id).unwrap();
    assert_eq!(query::<i64>(&store, "SELECT id FROM dictionary"), [2], "the newest stays though no row uses it");
    assert_eq!(query::<i64>(&store, "SELECT count(*) FROM text WHERE dictionary IS NOT NULL"), [0]);
    assert_eq!(query::<i64>(&store, "PRAGMA freelist_count"), [0]);
    assert!(fs::metadata(store.path()).unwrap().len() < before, "the freed space is given back");
}

#[test]
fn a_load_shares_each_name_and_each_text_among_the_messages_that_repeat_it_as_content_or_reasoning() {
    let store = Store::new(scratch::dir("shared-names").join("chat.db"));
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    let mut chat = Chat::new(None);
    for (content, reasoning) in [("Why.", "Hmm."), ("Hmm.", "Why."), ("A.", ""), ("B.", "")] {
        let mut message = ModelMessage::new(&chat, &ashyo::config::Config::default());
        message.content = Arc::new(content.into());
        message.reasoning = Arc::new(reasoning.into());
        (message.provider, message.model) = (Some("KoboldCpp".into()), Some("m".into()));
        chat.register_turn(Turn::new(Message::Model(Box::new(message))));
    }
    chat.save(&store).unwrap();
    let loaded = Chat::load(&store, &ashyo::config::Config::default()).unwrap();
    let models: Vec<&ModelMessage> = (loaded.turns.iter())
        .map(|turn| match turn.active() {
            Some(Message::Model(message)) => &**message,
            message => panic!("not a model message: {message:?}"),
        })
        .collect();
    let [first, second, third, fourth] = models[..] else { panic!("four turns") };
    assert!(Arc::ptr_eq(&first.participant, &second.participant), "one participant name");
    let shared = |name: fn(&ModelMessage) -> &Option<Arc<str>>| match (name(first), name(second)) {
        (Some(first), Some(second)) => Arc::ptr_eq(first, second),
        _ => false,
    };
    assert!(shared(|message| &message.provider) && shared(|message| &message.model), "one provider and model name");
    assert!(Arc::ptr_eq(&first.reasoning, &second.content), "one text as reasoning and as content");
    assert!(Arc::ptr_eq(&first.content, &second.reasoning), "one text as content and as reasoning");
    assert_eq!((first.content.as_str(), first.reasoning.as_str()), ("Why.", "Hmm."));
    assert!(Arc::ptr_eq(&third.reasoning, &fourth.reasoning), "one empty reasoning, not one each");
}

#[test]
fn a_turn_holding_more_messages_than_a_turn_can_is_refused() {
    let store = Store::new(scratch::dir("too-many-swipes").join("chat.db"));
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    let said = |_| Message::Human(HumanMessage::with_participant(Role::User, "Ada".to_owned(), "Hi.".to_owned()));
    let turn = turn(true, Some(0), (0..=SWIPE_LIMIT).map(said).collect());
    let bundle = Bundle { state: State { leaf: Some(turn.id), ..state() }, turns: shared(vec![turn]), ..full_bundle() };
    store.save(&bundle).unwrap();
    let error = store.open().unwrap_err().to_string();
    assert!(error.contains("a turn's message count is not valid"), "{error}");
}

#[test]
fn a_database_whose_turns_loop_or_whose_link_misses_its_stretch_is_refused() {
    let store = Store::new(scratch::dir("database-loop").join("chat.db"));
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    let mut chat = Chat::new(None);
    for text in ["Hello.", "Again.", "Bye."] {
        let message = HumanMessage::new(&chat, &ashyo::config::Config::default(), text.to_owned());
        chat.register_turn(Turn::new(Message::Human(message)));
    }
    let first = chat.turns[0].id;
    chat.delete_turns(&[first]).unwrap();
    chat.save(&store).unwrap();
    let corrupted = |sql: &str| {
        let backup = store.path().with_extension("backup");
        fs::copy(store.path(), &backup).unwrap();
        rusqlite::Connection::open(&backup).unwrap().execute(sql, []).unwrap();
        Store::new(&backup).open().unwrap_err().to_string()
    };
    let error = corrupted("UPDATE turn SET parent = id");
    assert!(error.contains("a turn's parent is not valid"), "{error}");
    let error = corrupted("UPDATE turn SET parent = randomblob(16) WHERE seq = (SELECT max(seq) FROM turn)");
    assert!(error.contains("a turn's parent is not valid"), "a parent missing from the file: {error}");
    let error =
        corrupted("UPDATE turn SET first_turn = last_turn, last_turn = first_turn WHERE first_turn IS NOT NULL");
    assert!(error.contains("a link's stretch is not valid"), "never reaching its first turn: {error}");
    let error = corrupted("UPDATE turn SET last_turn = NULL WHERE first_turn IS NOT NULL");
    assert!(error.contains("a link's stretch is not valid"), "half a stretch: {error}");
}
