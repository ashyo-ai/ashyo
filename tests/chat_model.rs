use std::sync::Arc;
use std::time::Duration;

use ashyo::chat::{Bundle, Chat, Direction, Error, Message, Meta, Role, SLOTS, Source, Spliced, State, Turn, hash};
use ashyo::config::{Config, Kind};
use ashyo::storage::{Name, Storage};
use serde_json::{Value, json};

use crate::bundle;
use crate::json;
use crate::scratch;

use bundle::{contents, generated, message, name, shared, ts, turn, user, uuid as id};
use json::map;

fn chat(turns: Vec<Turn>) -> Chat {
    let mut chat = Chat::new(None);
    chat.turns = Arc::new(shared(turns));
    chat
}

fn chat_of(ids: &[&str]) -> Chat {
    chat(ids.iter().map(|id| turn(id, vec![user(&format!("{id}-m"))], 0)).collect())
}

fn stepped(chat: Chat) -> Chat {
    Chat { source: Source::stepping(ts("2026-08-02T10:00:00.000000Z"), Duration::from_secs(1)), ..chat }
}

fn turn_ids(chat: &Chat) -> Vec<String> {
    chat.turns.iter().map(|t| name(t.id)).collect()
}

#[test]
fn a_turn_and_a_message_are_found_by_their_ids() {
    let chat = chat_of(&["a"]);
    assert_eq!(chat.find_turn(id("a")).unwrap().id, id("a"));
    assert_eq!(chat.find_message(id("a-m")).unwrap().id, id("a-m"));
}

#[test]
fn finding_an_unknown_turn_fails() {
    let error = chat_of(&["a"]).find_turn(id("zz")).unwrap_err();
    assert!(matches!(error, Error::TurnNotFound));
    assert_eq!(error.to_string(), "Turn not found.");
}

#[test]
fn finding_an_unknown_message_fails() {
    let error = chat_of(&["a"]).find_message(id("zz")).unwrap_err();
    assert!(matches!(error, Error::MessageNotFound));
    assert_eq!(error.to_string(), "Message not found.");
}

#[test]
fn constructors_stamp_the_selected_persona_and_character() {
    let mut chat = Chat::new(None);
    chat.state.select(Kind::Persona, Some("Ada".to_owned()));
    chat.state.select(Kind::Character, Some("Aria".to_owned()));

    let human = Message::human(&chat, &Config::default(), "Hello.".to_owned());
    assert_ne!(human.id, Message::human(&chat, &Config::default(), String::new()).id);
    assert_eq!((human.role, &*human.participant, human.content.as_str()), (Role::User, "Ada", "Hello."));

    let reply = Message::model(&chat, &Config::default());
    assert_eq!((reply.role, &*reply.participant, reply.content.as_str()), (Role::Assistant, "Aria", ""));
}

#[test]
fn a_new_turn_takes_its_message_s_time_for_both_its_times_and_stamps_the_chat_it_joins_with_it() {
    let mut chat = stepped(Chat::new(None));
    let message = Message::human(&chat, &Config::default(), "Hi.".to_owned());
    let at = Some(message.time_created);
    chat.register_turn(Turn::with_source(message, &chat.source));
    let turn = &chat.turns[0];
    assert_eq!((Some(turn.time_created), turn.time_modified, chat.time_modified), (at, at, at));
}

#[test]
fn hiding_stamps_the_turn_and_the_chat_with_one_time() {
    let mut chat = stepped(chat_of(&["a"]));
    chat.set_hidden(&[id("a")], true).unwrap();
    assert!(chat.turns[0].hidden);
    assert!(chat.time_modified.is_some());
    assert_eq!(chat.turns[0].time_modified, chat.time_modified, "one time for the turn and the chat");
    chat.set_hidden(&[id("a")], false).unwrap();
    assert!(!chat.turns[0].hidden);
}

fn three_alternates() -> Chat {
    chat(vec![turn("t", ["a", "b", "c"].map(user).to_vec(), 0)])
}

#[test]
fn cycling_left_from_the_first_wraps_to_the_last_and_marks_the_turn_modified() {
    let mut chat = three_alternates();
    chat.cycle_turn(id("t"), Direction::Left).unwrap();
    assert_eq!(chat.turns[0].active_message, 2);
    assert!(chat.turns[0].time_modified.is_some() && chat.time_modified.is_some());
}

#[test]
fn cycling_right_from_the_last_wraps_to_the_first() {
    let mut chat = three_alternates();
    let mut cycled = Vec::new();
    for _ in 0..3 {
        chat.cycle_turn(id("t"), Direction::Right).unwrap();
        cycled.push(chat.turns[0].active_message);
    }
    assert_eq!(cycled, [1, 2, 0]);
}

#[test]
fn cycling_a_turn_of_one_message_changes_nothing() {
    let mut chat = chat_of(&["t"]);
    chat.cycle_turn(id("t"), Direction::Left).unwrap();
    chat.cycle_turn(id("t"), Direction::Right).unwrap();
    assert_eq!((chat.turns[0].active_message, chat.time_modified), (0, None));
}

#[test]
fn append_message_activates_it() {
    let mut chat = chat_of(&["a"]);
    let message = Message::model(&chat, &Config::default());
    let made = message.id;
    chat.append_message(id("a"), message).unwrap();
    let turn = &chat.turns[0];
    assert_eq!(turn.alternates.iter().map(|message| message.id).collect::<Vec<_>>(), [id("a-m"), made]);
    assert_eq!((turn.active_message, &*turn.alternates[1].participant), (1, "Assistant"));
    assert!(turn.time_modified.is_some() && chat.time_modified.is_some());
}

#[test]
fn editing_stamps_the_message_its_turn_and_the_chat_with_one_time() {
    let mut chat = stepped(chat(vec![turn("t", vec![user("u"), generated("g", 0.0)], 0)]));
    let config = Config::default();
    chat.edit_message(&config, id("t"), id("u"), "As given.").unwrap();
    let message = &chat.turns[0].alternates[0];
    assert!(message.reply.is_none(), "a human message");
    assert_eq!((message.content.as_str(), message.time_modified.is_some()), ("As given.", true));
    let stamped = (chat.turns[0].time_modified, chat.time_modified);
    assert_eq!(stamped, (message.time_modified, message.time_modified), "one time for the message, turn and chat");
    assert!(matches!(chat.edit_message(&config, id("t"), id("zz"), "No."), Err(Error::MessageNotFound)));
    assert!(matches!(chat.edit_message(&config, id("zz"), id("u"), "No."), Err(Error::TurnNotFound)));
}

#[test]
fn an_edit_hides_the_stale_counts_and_keeps_the_generation_s_own() {
    let mut message = Message { content: Arc::new("A reply.".into()), content_tokens: Some(2), ..generated("m", 0.0) };
    message.content_hash = Some(hash("A reply."));
    let reply = message.reply_mut();
    (reply.completion_tokens, reply.reasoning, reply.reasoning_tokens) = (7, Arc::new("Thinking.".into()), 3);
    reply.reasoning_hash = Some(hash("Thinking."));
    let mut chat = chat(vec![turn("t", vec![message], 0)]);
    let current = |chat: &Chat| chat.find_message(id("m")).unwrap().current_tokens();
    let tokens = |chat: &Chat| (current(chat).completion, current(chat).reasoning);
    assert_eq!(tokens(&chat), (Some(7), Some(3)));
    chat.edit_message(&Config::default(), id("t"), id("m"), "An edited reply.").unwrap();
    assert_eq!(tokens(&chat), (None, Some(3)));
    let rethought = &mut Arc::make_mut(&mut Arc::make_mut(&mut chat.turns)[0]).alternates[0];
    rethought.reply_mut().reasoning = Arc::new("Rethought.".into());
    assert_eq!(tokens(&chat), (None, None));
    assert_eq!(current(&chat).content, None);
    let generated = chat.find_message(id("m")).unwrap().generated_tokens();
    assert_eq!((generated.completion, generated.reasoning), (Some(7), Some(3)), "the generation's own, through edits");
}

#[test]
fn rename_collapses_whitespace_and_requires_a_name() {
    let mut chat = Chat::new(None);
    for blank in ["", " \t\r\n\x0c "] {
        let error = chat.rename(blank).unwrap_err();
        assert!(matches!(error, Error::NameRequired));
        assert_eq!(error.to_string(), "Chat name is required.");
    }
    assert_eq!(chat.name, None);
    chat.rename("  Tea \n\n with\tAria ").unwrap();
    assert_eq!(chat.name.as_deref(), Some("Tea with Aria"));
    assert_eq!(chat.time_modified, None, "a rename stamps no modified time");
}

#[test]
fn excerpt_is_the_tail_turns_active_content_collapsed() {
    assert_eq!(Chat::new(None).meta().last_message_excerpt, "");
    let first = Message { content: Arc::new("first".into()), ..message("a", Role::User, "User") };
    let active = Message { content: Arc::new("  Hello,\n\n  there. ".into()), ..message("b", Role::User, "User") };
    let chat = chat(vec![turn("s", vec![first.clone()], 0), turn("t", vec![first, active], 1)]);
    assert_eq!(chat.meta().last_message_excerpt, "Hello, there.");
}

#[test]
fn only_a_model_message_has_a_duration() {
    assert_eq!(user("a").duration(), 0.0);
    assert_eq!(generated("g", 1.75).duration(), 1.75);
    assert_eq!(Chat::new(None).meta().duration, 0);
}

#[test]
fn a_chats_duration_rounds_the_sum_of_its_active_messages() {
    let chat_with = |durations: &[f64]| {
        chat(
            durations
                .iter()
                .enumerate()
                .map(|(i, &d)| turn(&i.to_string(), vec![generated(&format!("m{i}"), d), generated("x", 99.0)], 0))
                .chain([turn("u", vec![user("u")], 0)])
                .collect(),
        )
    };
    for (durations, rounded) in [(&[1.25, 1.25], 2), (&[1.75, 1.75], 4), (&[1.2, 0.2], 1)] {
        assert_eq!(chat_with(durations).meta().duration, rounded, "{durations:?}");
    }
}

#[test]
fn registering_appends_the_turn_numbered_by_its_place_in_the_list() {
    let mut chat = chat_of(&["a", "b"]);
    chat.register_turn(turn("c", vec![user("c-m")], 0));
    assert_eq!(turn_ids(&chat), ["a", "b", "c"]);
    assert_eq!((chat.turn_position(id("c")).unwrap(), chat.time_modified.is_some()), (2, true));
}

#[test]
fn a_delete_removes_its_turns_and_answers_the_span_between_its_ends() {
    let mut chat = chat_of(&["a", "b", "c", "d"]);
    let spliced = chat.delete_turns(&[id("c"), id("a")]).unwrap();
    assert_eq!(turn_ids(&chat), ["b", "d"]);
    assert_eq!(spliced, Spliced { from: 0, gone: 3, laid: 1 }, "b left between its ends");
    assert_eq!(chat.turn_position(id("d")).unwrap(), 1, "renumbered");
}

#[test]
fn a_delete_naming_a_turn_the_chat_lacks_is_refused_and_changes_nothing() {
    let mut chat = chat_of(&["a", "b"]);
    assert!(matches!(chat.delete_turns(&[id("zz"), id("a")]), Err(Error::TurnNotFound)));
    assert_eq!(turn_ids(&chat), ["a", "b"]);
}

fn moved(names: &[&str], to: usize) -> String {
    let mut chat = chat_of(&["1", "2", "3", "4", "5", "6", "7", "8", "9"]);
    chat.move_turns(&names.iter().map(|name| id(name)).collect::<Vec<_>>(), to).unwrap();
    turn_ids(&chat).join(" ")
}

#[test]
fn a_move_puts_its_turns_in_their_order_with_the_first_at_the_position() {
    assert_eq!(moved(&["7", "5", "6"], 1), "1 5 6 7 2 3 4 8 9", "5-7 to 2");
    assert_eq!(moved(&["5", "6", "7"], 5), "1 2 3 4 8 5 6 7 9", "5-7 to 6, 8 moving to 5");
    assert_eq!(moved(&["4", "2"], 0), "2 4 1 3 5 6 7 8 9", "a list with a gap");
}

#[test]
fn a_move_marks_what_changed_place_as_moved_and_answers_the_span_between_its_ends() {
    let mut chat = chat_of(&["a", "b", "c", "d", "e"]);
    let spliced = chat.move_turns(&[id("d")], 1).unwrap();
    let moved: Vec<bool> = chat.turns.iter().map(|turn| turn.alternates[0].moved).collect();
    assert_eq!(moved, [false, true, true, true, false]);
    assert_eq!(spliced, Spliced { from: 1, gone: 3, laid: 3 });
}

#[test]
fn a_move_past_the_end_or_naming_a_turn_the_chat_lacks_is_refused() {
    let mut chat = chat_of(&["a", "b", "c"]);
    assert!(matches!(chat.move_turns(&[id("b"), id("c")], 2), Err(Error::InvalidTurnIndex)));
    assert!(matches!(chat.move_turns(&[id("zz")], 0), Err(Error::TurnNotFound)));
    assert_eq!(turn_ids(&chat), ["a", "b", "c"]);
}

#[test]
fn a_move_in_place_changes_nothing() {
    let mut chat = chat_of(&["a", "b", "c"]);
    assert_eq!((chat.move_turns(&[id("b")], 1).unwrap(), chat.time_modified), (Spliced::default(), None));
}

fn transcript() -> Vec<Turn> {
    vec![
        turn("t1", vec![message("m1", Role::User, "Ada"), user("m2")], 0),
        turn(
            "t2",
            vec![
                message("m3", Role::Assistant, "Aria"),
                generated("m4", 0.0),
                Message { content: Arc::new(" Last\n reply ".into()), ..generated("m5", 2.5) },
            ],
            2,
        ),
        turn(
            "t3",
            vec![
                message("m6", Role::User, "Ada"),
                message("m7", Role::Assistant, "Narrator"),
                message("m8", Role::Assistant, "Aria"),
            ],
            2,
        ),
    ]
}

#[test]
fn a_chat_s_metadata_is_derived_from_its_turns_and_selections() {
    let mut chat = chat(transcript());
    chat.name = Some("Tea".to_owned());
    chat.state.select(Kind::Persona, Some("Ada".to_owned()));
    assert_eq!(
        chat.meta(),
        Meta {
            id: chat.id.clone(),
            name: Some("Tea".to_owned()),
            time_created: chat.time_created,
            time_modified: None,
            duration: 2,
            turn_count: 3,
            last_message_excerpt: "m8 says hi".to_owned(),
            persona: "Ada".to_owned(),
            character: "Assistant".to_owned(),
        }
    );
}

fn written_bundle() -> Bundle {
    let mut written = chat(transcript());
    "c".clone_into(&mut written.id);
    written.time_created = ts("2026-08-02T10:00:00.000000Z");
    written.time_modified = Some(ts("2026-08-02T10:04:00.000000Z"));
    written.name = Some("Tea".to_owned());
    contents(&written)
}

#[test]
fn a_bundle_reads_into_a_chat_as_written() {
    let bundle = written_bundle();
    let chat = Chat::from_bundle(bundle.clone());
    assert_eq!((chat.id.as_str(), chat.name.as_deref()), ("c", Some("Tea")));
    assert_eq!(contents(&chat), bundle);
}

#[test]
fn a_bundle_reads_ignoring_its_derived_metadata() {
    let bundle = written_bundle();
    let mut stale = bundle.clone();
    stale.meta.duration = 99;
    stale.meta.last_message_excerpt = "stale".to_owned();
    assert_eq!(contents(&Chat::from_bundle(stale)), bundle);
}

#[test]
fn a_bundle_selecting_no_prompt_item_reads_with_the_defaults_selected() {
    let mut unselected = written_bundle();
    for kind in [Kind::SystemPrompt, Kind::ContextTemplate, Kind::InstructTemplate] {
        unselected.state.select(kind, None);
    }
    let state = Chat::from_bundle(unselected).state;
    let selected =
        [Kind::SystemPrompt, Kind::ContextTemplate, Kind::InstructTemplate].map(|kind| state.selection(kind));
    assert_eq!(selected, [Some("Default"), Some("Default"), Some("Raw role labels")]);
}

#[test]
fn a_new_chat_selects_the_shipped_defaults() {
    let chat = Chat::new(Some("Tea".to_owned()));
    let other = Chat::new(None);
    assert_ne!(chat.id, other.id);
    let (id, bytes) = (&chat.id, chat.id.as_bytes());
    let v4 = id.len() == 36
        && [8, 13, 18, 23].iter().all(|&i| bytes[i] == b'-')
        && id.chars().all(|c| c == '-' || c.is_ascii_digit() || ('a'..='f').contains(&c))
        && bytes[14] == b'4'
        && b"89ab".contains(&bytes[19]);
    assert!(v4, "{id} is not a v4 uuid");
    assert_eq!((chat.name.as_deref(), chat.time_modified, chat.turns.is_empty()), (Some("Tea"), None, true));
    let kinds = [Kind::Connection, Kind::ChatCompletions, Kind::TextCompletions, Kind::Persona, Kind::Character];
    assert_eq!(kinds.map(|kind| chat.state.selection(kind)), [None, None, None, Some("User"), Some("Assistant")]);
}

fn loads_without(kind: &str, remove: fn(&mut Value)) {
    let port = 5001;
    let mut full_config = json!({
        "connection_presets": [
            {"name": "Local", "provider": "koboldcpp", "protocol": "text_completions"}
        ],
        "sampler_presets": {
            "chat_completions": [{"name": "Creative"}],
            "text_completions": [{"name": "Precise"}]
        },
        "system_prompts": [{"name": "Neutral", "content": "Be brief."}],
        "context_templates": [{"name": "Story"}],
        "instruct_templates": [{"name": "Plain"}],
        "personas": [{"name": "Ada", "description": "Me."}],
        "characters": [{"name": "Aria", "description": "Her."}]
    });
    let mut full_state = State::default();
    full_state.select(Kind::Connection, Some("Local".to_owned()));
    *full_state.overrides_mut(Kind::Connection).unwrap() = map(json!({"port": port}));
    full_state.select(Kind::ChatCompletions, Some("Creative".to_owned()));
    *full_state.overrides_mut(Kind::ChatCompletions).unwrap() = map(json!({"temperature": 1.2}));
    full_state.select(Kind::TextCompletions, Some("Precise".to_owned()));
    *full_state.overrides_mut(Kind::TextCompletions).unwrap() = map(json!({"top_k": 40}));
    full_state.select(Kind::SystemPrompt, Some("Neutral".to_owned()));
    *full_state.overrides_mut(Kind::SystemPrompt).unwrap() = map(json!({"content": "Be terse."}));
    full_state.select(Kind::ContextTemplate, Some("Story".to_owned()));
    full_state.select(Kind::InstructTemplate, Some("Plain".to_owned()));
    full_state.select(Kind::Persona, Some("Ada".to_owned()));
    *full_state.overrides_mut(Kind::Persona).unwrap() = map(json!({"description": "Tired."}));
    full_state.select(Kind::Character, Some("Aria".to_owned()));
    *full_state.overrides_mut(Kind::Character).unwrap() = map(json!({"description": "Tea."}));
    let loaded_turns = vec![turn(
        "t",
        vec![message("a", Role::User, "Ada"), message("b", Role::Assistant, "Aria"), generated("c", 1.5)],
        0,
    )];
    let (memory, runtime) = scratch::seeded(&full_config);
    let id = runtime.create_chat();
    let written = |chat: &mut Chat| {
        chat.state = full_state;
        for turn in loaded_turns {
            chat.register_turn(turn);
        }
        (chat.state.clone(), chat.turns.to_vec())
    };
    let (mut expected, turns) = runtime.with_chat(&id, written).unwrap();
    runtime.close_chat(&id).unwrap();
    runtime.flush();
    drop(runtime);
    remove(&mut full_config);
    memory.write(Name::Config, &full_config.to_string()).unwrap();
    let runtime = scratch::prepare(&memory);
    let chat = runtime.open_chat(&id).unwrap();
    let reset = |expected: &mut State, key: &str| {
        let (kind, preset) = match key {
            "connection" => (Kind::Connection, None),
            "chat_completions" => (Kind::ChatCompletions, None),
            "text_completions" => (Kind::TextCompletions, None),
            "system_prompt" => (Kind::SystemPrompt, Some("Default")),
            "context_template" => (Kind::ContextTemplate, Some("Default")),
            "instruct_template" => (Kind::InstructTemplate, Some("Raw role labels")),
            "persona" => (Kind::Persona, Some("User")),
            "character" => (Kind::Character, Some("Assistant")),
            _ => return,
        };
        expected.select(kind, preset.map(str::to_owned));
        if kind != Kind::Connection {
            expected.clear_overrides(kind);
        }
    };
    match kind {
        "all" => SLOTS.iter().for_each(|slot| reset(&mut expected, slot.key)),
        kind => reset(&mut expected, kind),
    }
    assert_eq!(chat.state, expected);
    assert_eq!(*chat.state.overrides(Kind::Connection).unwrap(), map(json!({"port": port})), "kept");
    assert_eq!(*chat.turns, turns);
    assert_eq!(chat.unsaved(), kind != "none", "a normalized state is left to write");
    let written = memory.store(&scratch::saved(&runtime, &id)).open().unwrap();
    assert_eq!((written.state, written.turns), (expected, turns));
}

scenarios! { loading_resets_only_the_selections_whose_items_are_absent:
    with_no_connection_presets => loads_without("connection", |c| c["connection_presets"] = json!([]));
    with_no_chat_completions_presets =>
        loads_without("chat_completions", |c| c["sampler_presets"]["chat_completions"] = json!([]));
    with_no_personas => loads_without("persona", |c| c["personas"] = json!([]));
    with_every_item_present => loads_without("none", |_| {});
    with_no_items_at_all => loads_without("all", |c| *c = json!({}));
}

#[test]
fn opening_a_name_without_a_chat_fails() {
    assert!(matches!(scratch::store().open(), Err(Error::NotAChat { .. })));
}
