use std::sync::{Arc, LazyLock};
use std::time::Duration;

use serde_json::{Value, json};
use uuid::Uuid;

use super::database::FIRST_DICTIONARY;
use super::{
    Bundle, Chat, Error, Message, Meta, ModelReply, Patch, Role, SLOTS, Selection, SettingsPatch, Source, State, Store,
    Timestamp, Timing, TreeViewKind, Turn, parse_state, state_to_string,
};
use crate::config::{Config, GenerationType, Kind, LoreSettings, ProviderKey};
use crate::context::{Estimator, LoreRolls, ProviderCounts, Snapshot, Transcript};
use crate::prompt::{Inputs, Macros};
use crate::support::bundle::{shared, ts};
use crate::support::json::map;
use crate::support::scratch;
use crate::support::staging::scalar;

pub(crate) fn committed(chat: &mut Chat, store: &Store) {
    let commit = chat.take_commit(store);
    store.commit(&commit).unwrap();
    chat.land_commit(&commit);
}

pub(crate) fn reopened(store: &Store, config: &Config) -> Chat {
    let (mut chat, reader) = Chat::open(store, config, usize::MAX).unwrap();
    if let Some(mut reader) = reader {
        while let Some(batch) = reader.next(usize::MAX).unwrap() {
            chat.merge(batch);
        }
        while reader.branches(usize::MAX).unwrap() {}
        chat.finish_load(reader).unwrap();
    }
    chat
}

pub(crate) struct NoCounts;

impl ProviderCounts for NoCounts {}

pub(crate) fn snapshot(chat: &Chat, config: &Config, request_type: GenerationType) -> Snapshot {
    let inputs = Inputs::freeze(chat, config).unwrap();
    let transcript = Transcript::new(chat, None, None);
    let macros = Macros::new(&inputs.persona, &inputs.character);
    let framed = (chat, &transcript, &macros);
    let rolls = LoreRolls::default();
    let mut snapshot = Snapshot::frame(framed, config, inputs, None, (request_type, None), rolls).unwrap();
    let estimator = Estimator { provider: &NoCounts };
    estimator.plan_prompt_snapshot(&mut snapshot, &transcript, false).unwrap();
    snapshot
}

pub(crate) fn replied(prompts: &[&str]) -> (Store, Config, Chat, Uuid) {
    let mut config = Config::default();
    let mut chat = Chat::new(None);
    let provider = Patch::from(ProviderKey::all().next());
    chat.update_settings(&mut config, &SettingsPatch { connection_provider: provider, ..Default::default() }).unwrap();
    for text in prompts {
        chat.register_turn(Turn::new(Message::human(&chat, &config, (*text).to_owned())));
    }
    let prompt = snapshot(&chat, &config, GenerationType::Send);
    let message = Message::model(&chat, &config);
    let reply = message.id;
    chat.register_turn(Turn::new(message));
    chat.keep_snapshot(reply, prompt);
    (scratch::store(), config, chat, reply)
}

pub(crate) fn moved(chat: &mut Chat, from: usize, to: usize) -> Uuid {
    let id = chat.path()[from].id;
    chat.move_turns(&[id], to).unwrap();
    chat.path()[to].alternates[0].id
}

fn source() -> &'static Source {
    static SOURCE: LazyLock<Source> =
        LazyLock::new(|| Source::stepping(ts("2026-08-02T10:04:15.282725Z"), Duration::from_secs(1)));
    &SOURCE
}

fn parsed(text: &str) -> Uuid {
    Uuid::parse_str(text).unwrap()
}

fn meta() -> Meta {
    Meta {
        id: "8c7f5c1e-2d0b-4f6e-9a51-3b1f0e6d2c4a".to_owned(),
        name: Some("Tea".to_owned()),
        time_created: ts("2026-08-02T10:04:15.282725Z"),
        time_modified: Some(ts("2026-08-02T10:05:00.000000Z")),
        duration: 3,
        turn_count: 1,
        last_message_excerpt: "Hi.".to_owned(),
        persona: "User".to_owned(),
        character: "Assistant".to_owned(),
    }
}

fn state() -> State {
    let selected = [
        (Kind::Connection, "Local", json!({"port": 5001})),
        (Kind::ChatCompletions, "Creative", json!({"temperature": 1.2, "stop": ["\n"]})),
        (Kind::TextCompletions, "Precise", json!({})),
        (Kind::SystemPrompt, "Neutral", json!({"content": "Be brief."})),
        (Kind::ContextTemplate, "Default", json!({})),
        (Kind::InstructTemplate, "ChatML", json!({})),
        (Kind::Persona, "User", json!({})),
        (Kind::Character, "Assistant", json!({"description": "Kind."})),
    ];
    let selection = |(kind, preset, overrides): (Kind, &str, Value)| {
        (kind, Selection { preset: Some(preset.to_owned()), overrides: map(overrides) })
    };
    State {
        selections: selected.into_iter().map(selection).collect(),
        lore: LoreSettings {
            books: vec!["World".to_owned(), "Kingdoms".to_owned()],
            lore_scan_depth: 4,
            ..LoreSettings::default()
        },
        leaf: None,
        tree_view: TreeViewKind::All,
    }
}

fn human(role: Role, participant: &str, content: &str) -> Message {
    Message {
        id: source().id(),
        role,
        participant: participant.into(),
        time_created: ts("2026-08-02T10:04:15.289931Z"),
        time_modified: Some(ts("2026-08-02T10:04:16.000001Z")),
        content: Arc::new(content.into()),
        content_tokens: Some(4),
        content_hash: Some([0xab; 16]),
        moved: false,
        greeting: false,
        reply: None,
    }
}

fn generated(content: &str) -> Message {
    let model = ModelReply {
        provider: Some("KoboldCpp".into()),
        model: Some("mistral".into()),
        reasoning: Arc::new("Think.".into()),
        completion_tokens: 12,
        reasoning_tokens: 3,
        reasoning_hash: Some([0xcd; 16]),
        timing: Timing { generation_duration: 1.75, reply_received_time: Some(ts("2026-08-02T10:04:17.123456Z")) },
    };
    Message { reply: Some(Box::new(model)), ..human(Role::Assistant, "Assistant", content) }
}

fn turn(hidden: bool, active_message: Option<u16>, alternates: Vec<Message>) -> Turn {
    Turn {
        id: source().id(),
        parent: None,
        label: None,
        hidden,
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
            turn(false, Some(0), vec![human(Role::Assistant, "Assistant", "The scene opens.")]),
            turn(false, Some(0), vec![human(Role::User, "User", "Hello.")]),
            turn(false, Some(1), vec![generated("Hi."), generated("Hey there."), generated("Greetings.")]),
            turn(true, Some(0), vec![human(Role::User, "Ünïcödé", "日本語のテキスト — ✓ 🍵")]),
        ]),
        draft: "Half a thought — ✓\n🍵".to_owned(),
        inputs: vec!["Hello.".to_owned(), "/rename Tea — ✓\n🍵".to_owned()],
    }
}

fn round_trip(bundle: &Bundle) {
    let (memory, store) = scratch::stored();
    let mut chat = Chat::from_bundle(bundle.clone());
    committed(&mut chat, &store);
    let saved = store.open().unwrap();
    assert_eq!(saved.turns, bundle.turns);
    let fitted = saved.turns.iter().all(|turn| turn.alternates.capacity() == turn.alternates.len());
    assert!(fitted, "each turn's messages are held in a list sized to them");
    let (draft, inputs) = (bundle.draft.clone(), bundle.inputs.clone());
    assert_eq!((saved.meta, saved.state, saved.draft, saved.inputs), (chat.meta(), chat.state, draft, inputs));
    let connection = memory.connection(store.name());
    let draft: Option<String> = connection.query_row("SELECT draft FROM chat", [], |row| row.get(0)).unwrap();
    assert_eq!(draft, Some(bundle.draft.clone()).filter(|draft| !draft.is_empty()), "an empty draft is stored as NULL");
    let hidden: Vec<i64> = (connection.prepare("SELECT hidden FROM turn ORDER BY seq").unwrap())
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(hidden, bundle.turns.iter().map(|turn| i64::from(turn.hidden)).collect::<Vec<_>>(), "hidden as 1");
}

#[test]
fn a_token_count_past_the_largest_a_message_holds_reads_as_the_largest() {
    let (memory, store) = scratch::stored();
    committed(&mut Chat::from_bundle(full_bundle()), &store);
    let huge = "UPDATE message SET content_tokens = ?1, completion_tokens = ?1, reasoning_tokens = ?1 WHERE generated";
    memory.connection(store.name()).execute(huge, [1_i64 << 40]).unwrap();
    let saved = store.open().unwrap();
    let message = &saved.turns[2].alternates[0];
    let Some(model) = &message.reply else {
        panic!("a generated message");
    };
    let counts = (message.content_tokens, model.completion_tokens, model.reasoning_tokens);
    assert_eq!(counts, (Some(u32::MAX), u32::MAX, u32::MAX));
}

#[test]
fn nulls_round_trip() {
    let at = ts("2026-08-02T10:04:15.289931Z");
    let null_human = Message {
        time_created: at,
        ..Message::with_participant(Role::Assistant, "Assistant", String::new(), source())
    };
    let chat = Chat::with_source(None, source().clone());
    let null_model = Message { time_created: at, ..Message::model(&chat, &Config::default()) };
    let mut state = state();
    for slot in SLOTS.iter().filter(|slot| !slot.required) {
        state.select(slot.kind, None);
        state.clear_overrides(slot.kind);
    }
    let null_bundle = Bundle {
        meta: Meta { name: None, time_modified: None, ..meta() },
        state,
        turns: shared(vec![
            Turn { time_modified: None, ..turn(false, None, Vec::new()) },
            Turn { time_modified: None, ..turn(false, Some(0), vec![null_model, null_human]) },
        ]),
        draft: String::new(),
        inputs: Vec::new(),
    };
    round_trip(&null_bundle);
}

#[test]
fn a_system_message_is_written_and_read_under_the_system_role() {
    let turns = vec![turn(false, Some(0), vec![human(Role::System, "System", "The storm passes.")])];
    round_trip(&Bundle { turns: shared(turns), ..full_bundle() });
}

#[test]
fn a_greeting_is_written_and_read_as_a_greeting() {
    let greeting = Message { greeting: true, ..human(Role::Assistant, "Assistant", "The scene opens.") };
    let turns = vec![turn(false, Some(0), vec![greeting, human(Role::Assistant, "Assistant", "Welcome back.")])];
    round_trip(&Bundle { turns: shared(turns), ..full_bundle() });
}

#[test]
fn a_chat_keeps_its_newest_distinct_inputs_up_to_its_limit_across_a_reopen() {
    let store = scratch::store();
    let mut chat = Chat::with_source(None, source().clone());
    for text in ["one", "two", "one", ""] {
        chat.keep_input(text, 3);
    }
    committed(&mut chat, &store);
    for text in ["three", "two", "four"] {
        chat.keep_input(text, 3);
    }
    committed(&mut chat, &store);
    assert_eq!(chat.inputs, ["four", "two", "three"], "a repeat moves to the front and the oldest past the limit goes");
    assert_eq!(reopened(&store, &Config::default()).inputs, chat.inputs, "read back as kept");
}

fn tree_bundle() -> Bundle {
    let mut turns = vec![
        turn(false, Some(0), vec![human(Role::User, "User", "Hello.")]),
        turn(true, Some(0), vec![generated("Hi.")]),
    ];
    turns[1].parent = Some(turns[0].id);
    turns[1].label = Some("Kept — ✓".to_owned());
    turns[1].copy_of = Some(parsed("a38c453f-749b-4fdd-9b10-1fc566c03e19"));
    turns[1].alternates[0].moved = true;
    let state = State { leaf: Some(turns[1].id), tree_view: TreeViewKind::ActiveBranch, ..state() };
    Bundle { meta: meta(), state, turns: shared(turns), draft: String::new(), inputs: Vec::new() }
}

#[test]
fn a_tree_round_trips_with_its_leaf_and_tree_view() {
    round_trip(&tree_bundle());
}

#[test]
fn a_tree_view_of_all_written_out_reads_as_when_left_out() {
    let mut all = state_value();
    all["tree_view"] = json!("all");
    assert_eq!(parse_state(&all.to_string()).unwrap(), self::state());
}

#[test]
fn the_leaf_must_name_a_turn_of_the_chat() {
    let mut state = state_value();
    state["leaf"] = json!(null);
    let error = parse_state(&state.to_string()).unwrap_err();
    assert_eq!(error.path(), Some("state.leaf"));

    let store = scratch::store();
    let mut bundle = tree_bundle();
    bundle.state.leaf = Some(parsed("a38c453f-749b-4fdd-9b10-1fc566c03e12"));
    committed(&mut Chat::from_bundle(bundle), &store);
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
    serde_json::from_str(&state_to_string(&state())).unwrap()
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
        (&|v| v["text_completions"]["extra"] = json!(1), UnknownKey, "state.text_completions.extra"),
        (&|v| v["extra"] = json!({}), UnknownKey, "state.extra"),
        (&|v| v["context_template"]["overrides"] = json!({}), UnknownKey, "state.context_template.overrides"),
        (&|v| remove(v, "kind"), MissingKey, "state.kind"),
        (&|v| remove(&mut v["chat_completions"], "preset"), MissingKey, "state.chat_completions.preset"),
        (&|v| v["persona"]["preset"] = Value::Null, InvalidValue, "state.persona.preset"),
        (&|v| v["connection"]["overrides"] = json!([]), InvalidValue, "state.connection.overrides"),
        (&|v| remove(v, "lore"), MissingKey, "state.lore"),
        (&|v| remove(&mut v["lore"], "books"), MissingKey, "state.lore.books"),
        (&|v| v["lore"]["extra"] = json!(1), UnknownKey, "state.lore.extra"),
        (&|v| v["lore"]["books"] = json!("World"), InvalidValue, "state.lore.books"),
        (&|v| v["lore"]["books"] = json!(["World", 1]), InvalidValue, "state.lore.books"),
        (&|v| remove(&mut v["lore"], "lore_group_scoring"), MissingKey, "state.lore.lore_group_scoring"),
        (&|v| v["lore"]["lore_scan_depth"] = json!(1001), InvalidValue, "state.lore.lore_scan_depth"),
        (
            &|v| (v["lore"]["lore_min_activations"], v["lore"]["lore_max_recursion_steps"]) = (json!(1), json!(2)),
            InvalidValue,
            "state.lore.lore_max_recursion_steps",
        ),
        (&|v| v["tree_view"] = json!("labels-only"), InvalidValue, "state.tree_view"),
        (&|v| v["tree_view"] = json!(null), InvalidValue, "state.tree_view"),
    ];
    for &(edit, expected, path) in cases {
        let mut value = state_value();
        edit(&mut value);
        let error = parse_state(&value.to_string()).unwrap_err();
        assert_eq!((rejected(&error), error.path()), (expected, Some(path)), "at {path}");
    }
}

#[test]
fn malformed_state_json_names_the_state() {
    let error = parse_state("").unwrap_err();
    assert!(matches!(error, Error::Parse(_)) && error.to_string().starts_with("state is not valid JSON: "), "{error}");
}

#[test]
fn text_saved_past_the_first_dictionary_threshold_is_compressed_against_a_trained_dictionary_and_reads_back() {
    const PASSAGE: usize = 8192;
    const WORDS: [&str; 24] = [
        "lantern", "river", "quietly", "the", "mill", "beyond", "copper", "village", "wind", "and", "stone", "night",
        "a", "bridge", "under", "climbs", "old", "pass", "warm", "of", "glass", "slowly", "tower", "over",
    ];
    let (memory, store) = scratch::stored();
    let mut chat = Chat::new(None);
    let passages = usize::try_from(FIRST_DICTIONARY).unwrap().div_ceil(PASSAGE) + 1;
    for seed in 0..passages {
        let step = |state: u64| state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        let mut state = step(seed as u64);
        let mut text = format!("Passage {seed}.");
        while text.len() < PASSAGE {
            state = step(state);
            text.push(' ');
            text.push_str(WORDS[(state >> 33) as usize % WORDS.len()]);
        }
        let message = Message::human(&chat, &Config::default(), text);
        chat.register_turn(Turn::new(message));
    }
    committed(&mut chat, &store);
    assert_eq!(scalar(&memory, store.name(), "SELECT count(*) FROM dictionary"), 1);
    assert_ne!(scalar(&memory, store.name(), "SELECT count(*) FROM text WHERE dictionary = 1"), 0);
    assert_eq!(store.open().unwrap().turns, *chat.turns, "every row reads back through its dictionary");
}

fn repeating() -> Chat {
    let store = scratch::store();
    let mut chat = Chat::new(None);
    for (content, reasoning) in [("Why.", "Hmm."), ("Hmm.", "Why."), ("A.", ""), ("B.", "")] {
        let mut message = Message::model(&chat, &Config::default());
        message.content = Arc::new(content.into());
        let model = message.reply_mut();
        model.reasoning = Arc::new(reasoning.into());
        (model.provider, model.model) = (Some("KoboldCpp".into()), Some("m".into()));
        chat.register_turn(Turn::new(message));
    }
    committed(&mut chat, &store);
    reopened(&store, &Config::default())
}

fn model_messages(chat: &Chat) -> Vec<(&Message, &ModelReply)> {
    (chat.turns.iter())
        .map(|turn| match turn.active() {
            Some(message @ Message { reply: Some(model), .. }) => (message, &**model),
            message => panic!("not a model message: {message:?}"),
        })
        .collect()
}

#[test]
fn a_load_shares_each_name_among_the_messages_that_repeat_it() {
    let loaded = repeating();
    let models = model_messages(&loaded);
    let [(first, first_model), (second, second_model), ..] = models[..] else { panic!("four turns") };
    assert!(Arc::ptr_eq(&first.participant, &second.participant), "one participant name");
    let shared = |name: fn(&ModelReply) -> &Option<Arc<str>>| match (name(first_model), name(second_model)) {
        (Some(first), Some(second)) => Arc::ptr_eq(first, second),
        _ => false,
    };
    assert!(shared(|model| &model.provider) && shared(|model| &model.model), "one provider and model name");
}

#[test]
fn a_load_shares_each_text_among_the_messages_that_repeat_it_as_content_or_reasoning() {
    let loaded = repeating();
    let models = model_messages(&loaded);
    let [(first, first_model), (second, second_model), (_, third), (_, fourth)] = models[..] else {
        panic!("four turns")
    };
    assert!(Arc::ptr_eq(&first_model.reasoning, &second.content), "one text as reasoning and as content");
    assert!(Arc::ptr_eq(&first.content, &second_model.reasoning), "one text as content and as reasoning");
    assert_eq!((first.content.as_str(), first_model.reasoning.as_str()), ("Why.", "Hmm."));
    assert!(Arc::ptr_eq(&third.reasoning, &fourth.reasoning), "one empty reasoning, not one each");
}

#[test]
fn a_database_whose_turns_loop_or_whose_link_misses_its_stretch_is_refused() {
    let mut chat = Chat::new(None);
    for text in ["Hello.", "Again.", "Bye."] {
        let message = Message::human(&chat, &Config::default(), text.to_owned());
        chat.register_turn(Turn::new(message));
    }
    let first = chat.turns[0].id;
    chat.delete_turns(&[first]).unwrap();
    let corrupted = |sql: &str| {
        let (memory, store) = scratch::stored();
        committed(&mut chat.clone(), &store);
        memory.connection(store.name()).execute(sql, []).unwrap();
        store.open().unwrap_err().to_string()
    };
    let error = corrupted("UPDATE turn SET parent = id");
    assert!(error.contains("a turn's parent is not valid"), "{error}");
    let error = corrupted("UPDATE turn SET parent = zeroblob(16) WHERE seq = (SELECT max(seq) FROM turn)");
    assert!(error.contains("a turn's parent is not valid"), "a parent missing from the file: {error}");
    let error =
        corrupted("UPDATE turn SET first_turn = last_turn, last_turn = first_turn WHERE first_turn IS NOT NULL");
    assert!(error.contains("a link's stretch is not valid"), "never reaching its first turn: {error}");
    let error = corrupted("UPDATE turn SET last_turn = NULL WHERE first_turn IS NOT NULL");
    assert!(error.contains("a link's stretch is not valid"), "half a stretch: {error}");
}

#[test]
fn a_chat_whose_file_name_another_chat_holds_is_refused_and_leaves_that_chats_file_as_it_was() {
    let store = scratch::store();
    let chat = |id: &str| {
        let meta = Meta { id: id.to_owned(), ..meta() };
        let turns = shared(Vec::new());
        Chat::from_bundle(Bundle { meta, state: State::default(), turns, draft: String::new(), inputs: Vec::new() })
    };
    let (mut first, mut second) =
        (chat("8c7f5c1e-2d0b-4f6e-9a51-3b1f0e6d2c4a"), chat("8c7f5c1e-0000-4000-8000-000000000001"));
    let whole = second.take_commit(&store);
    committed(&mut first, &store);
    let refusal = |commit: &_| store.commit(commit).unwrap_err().to_string();
    assert!(refusal(&whole).ends_with("another chat's file has this name"), "a new file");
    second.restore_commit(whole);
    let update = second.take_commit(&store);
    assert!(refusal(&update).ends_with("another chat's file has this name"), "an update");
    assert_eq!(store.open().unwrap().meta, first.meta());
}
