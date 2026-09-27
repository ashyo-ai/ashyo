use std::fs;
use std::path::{Path, PathBuf};

use ashyo::chat::{
    Bundle, Chat, Error, HumanMessage, Message, Meta, ModelMessage, Role, Timestamp, Turn,
    messages_to_string, state_to_string,
};
use ashyo::config::Config;
use serde_json::{Map, Value, json};

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("chat-model")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    dir
}

fn ts(text: &str) -> Timestamp {
    Timestamp(text.parse().unwrap())
}

fn human(id: &str, role: Role, participant: &str) -> HumanMessage {
    HumanMessage {
        id: id.to_owned(),
        role,
        participant: participant.to_owned(),
        time_created: ts("2026-08-02T10:00:00.000000Z"),
        time_modified: None,
        content: format!("{id} says hi"),
        content_tokens: None,
        content_hash: None,
    }
}

fn message(id: &str, role: Role, participant: &str) -> Message {
    Message::Human(human(id, role, participant))
}

fn user(id: &str) -> Message {
    message(id, Role::User, "User")
}

fn model(id: &str, content_duration: f64, reasoning_duration: f64) -> ModelMessage {
    ModelMessage {
        id: id.to_owned(),
        role: Role::Assistant,
        participant: "Assistant".to_owned(),
        time_created: ts("2026-08-02T10:00:00.000000Z"),
        time_modified: None,
        content: format!("{id} says hi"),
        content_tokens: None,
        content_hash: None,
        provider: Some("koboldcpp".to_owned()),
        model: None,
        reasoning: "hmm".to_owned(),
        completion_tokens: 0,
        reasoning_tokens: 0,
        reasoning_hash: None,
        content_duration,
        reasoning_duration,
        reply_received_time: None,
        finish_reason: None,
    }
}

fn generated(id: &str, content_duration: f64, reasoning_duration: f64) -> Message {
    Message::Model(model(id, content_duration, reasoning_duration))
}

fn turn(id: &str, alternates: Vec<Message>, active: usize) -> Turn {
    Turn {
        id: id.to_owned(),
        enabled: true,
        time_created: ts("2026-08-02T10:00:00.000000Z"),
        time_modified: None,
        active_message: (!alternates.is_empty()).then_some(active),
        alternates,
    }
}

/// A turn of alternates with the given ids, the one at `active` active.
fn alternates(ids: &[&str], active: usize) -> Turn {
    turn("t", ids.iter().map(|id| user(id)).collect(), active)
}

fn alternate_ids(turn: &Turn) -> Vec<&str> {
    turn.alternates.iter().map(Message::id).collect()
}

fn chat(turns: Vec<Turn>) -> Chat {
    Chat {
        turns,
        ..Chat::new(None)
    }
}

/// A chat of single-message turns with the given ids.
fn chat_of(ids: &[&str]) -> Chat {
    chat(
        ids.iter()
            .map(|id| turn(id, vec![user(&format!("{id}-m"))], 0))
            .collect(),
    )
}

fn turn_ids(chat: &Chat) -> Vec<&str> {
    chat.turns.iter().map(|t| t.id.as_str()).collect()
}

// Turn container.

#[test]
fn insert_before_the_active_alternate_shifts_the_active_index() {
    let mut turn = alternates(&["a", "b", "c"], 1);
    turn.insert_item(0, user("x"));
    assert_eq!(alternate_ids(&turn), ["x", "a", "b", "c"]);
    assert_eq!(turn.active_message, Some(2));
    assert!(turn.time_modified.is_some());
}

#[test]
fn insert_at_the_active_alternate_shifts_the_active_index() {
    let mut turn = alternates(&["a", "b", "c"], 1);
    turn.insert_item(1, user("x"));
    assert_eq!(alternate_ids(&turn), ["a", "x", "b", "c"]);
    assert_eq!(turn.active_message, Some(2));
}

#[test]
fn insert_after_the_active_alternate_keeps_the_active_index() {
    let mut turn = alternates(&["a", "b", "c"], 1);
    turn.insert_item(2, user("x"));
    assert_eq!(alternate_ids(&turn), ["a", "b", "x", "c"]);
    assert_eq!(turn.active_message, Some(1));
}

#[test]
fn append_makes_the_new_alternate_active() {
    let mut turn = alternates(&["a", "b"], 0);
    turn.append_item(user("x"));
    assert_eq!(alternate_ids(&turn), ["a", "b", "x"]);
    assert_eq!(turn.active_message, Some(2));
    assert!(turn.time_modified.is_some());
}

#[test]
fn delete_before_the_active_alternate_shifts_the_active_index() {
    let mut turn = alternates(&["a", "b", "c"], 1);
    assert_eq!(turn.delete_item(0).id(), "a");
    assert_eq!(alternate_ids(&turn), ["b", "c"]);
    assert_eq!(turn.active_message, Some(0));
    assert!(turn.time_modified.is_some());
}

#[test]
fn delete_at_the_active_alternate_activates_the_next_one() {
    let mut turn = alternates(&["a", "b", "c"], 1);
    turn.delete_item(1);
    assert_eq!(alternate_ids(&turn), ["a", "c"]);
    assert_eq!(turn.active_message, Some(1));
}

#[test]
fn delete_at_the_active_last_alternate_activates_the_new_last_one() {
    let mut turn = alternates(&["a", "b", "c"], 2);
    turn.delete_item(2);
    assert_eq!(alternate_ids(&turn), ["a", "b"]);
    assert_eq!(turn.active_message, Some(1));
}

#[test]
fn delete_after_the_active_alternate_keeps_the_active_index() {
    let mut turn = alternates(&["a", "b", "c"], 1);
    turn.delete_item(2);
    assert_eq!(alternate_ids(&turn), ["a", "b"]);
    assert_eq!(turn.active_message, Some(1));
}

#[test]
fn delete_of_the_only_alternate_leaves_no_active_index() {
    let mut turn = alternates(&["a"], 0);
    turn.delete_item(0);
    assert!(turn.alternates.is_empty());
    assert_eq!(turn.active_message, None);
}

#[test]
fn move_forward_across_the_active_alternate_shifts_it_back() {
    let mut turn = alternates(&["a", "b", "c", "d"], 1);
    turn.move_item(0, 2);
    assert_eq!(alternate_ids(&turn), ["b", "c", "a", "d"]);
    assert_eq!(turn.active_message, Some(0));
    assert!(turn.time_modified.is_some());
}

#[test]
fn move_backward_across_the_active_alternate_shifts_it_forward() {
    let mut turn = alternates(&["a", "b", "c", "d"], 1);
    turn.move_item(3, 0);
    assert_eq!(alternate_ids(&turn), ["d", "a", "b", "c"]);
    assert_eq!(turn.active_message, Some(2));
}

#[test]
fn moving_the_active_alternate_keeps_it_active() {
    let mut turn = alternates(&["a", "b", "c", "d"], 1);
    turn.move_item(1, 3);
    assert_eq!(alternate_ids(&turn), ["a", "c", "d", "b"]);
    assert_eq!(turn.active_message, Some(3));
    turn.move_item(3, 0);
    assert_eq!(alternate_ids(&turn), ["b", "a", "c", "d"]);
    assert_eq!(turn.active_message, Some(0));
}

#[test]
fn move_beside_the_active_alternate_keeps_the_active_index() {
    let mut turn = alternates(&["a", "b", "c", "d"], 0);
    turn.move_item(3, 2);
    assert_eq!(alternate_ids(&turn), ["a", "b", "d", "c"]);
    assert_eq!(turn.active_message, Some(0));
}

#[test]
fn move_onto_its_own_index_changes_nothing() {
    let mut turn = alternates(&["a", "b"], 0);
    turn.move_item(1, 1);
    assert_eq!(turn, alternates(&["a", "b"], 0));
}

// Chat container.

#[test]
fn chat_insert_places_the_turn_before_at_or_after_others() {
    for (index, expected) in [
        (0, ["x", "a", "b", "c"]),
        (1, ["a", "x", "b", "c"]),
        (3, ["a", "b", "c", "x"]),
    ] {
        let mut chat = chat_of(&["a", "b", "c"]);
        chat.insert_item(index, turn("x", vec![user("xm")], 0));
        assert_eq!(turn_ids(&chat), expected);
        assert!(chat.time_modified.is_some());
    }
}

#[test]
fn chat_append_adds_the_last_turn() {
    let mut chat = chat_of(&["a"]);
    chat.append_item(turn("x", vec![user("xm")], 0));
    assert_eq!(turn_ids(&chat), ["a", "x"]);
    assert_eq!(chat.tail_turn().unwrap().id, "x");
    assert_eq!(chat.item_count(), 2);
    assert!(chat.time_modified.is_some());
}

#[test]
fn chat_delete_removes_the_first_middle_last_or_only_turn() {
    for (index, expected) in [
        (0, vec!["b", "c"]),
        (1, vec!["a", "c"]),
        (2, vec!["a", "b"]),
    ] {
        let mut chat = chat_of(&["a", "b", "c"]);
        chat.delete_item(index);
        assert_eq!(turn_ids(&chat), expected);
        assert!(chat.time_modified.is_some());
    }
    let mut chat = chat_of(&["a"]);
    assert_eq!(chat.delete_item(0).id, "a");
    assert!(chat.tail_turn().is_none());
}

#[test]
fn chat_move_shifts_the_turns_between() {
    let mut chat = chat_of(&["a", "b", "c", "d"]);
    chat.move_item(0, 2);
    assert_eq!(turn_ids(&chat), ["b", "c", "a", "d"]);
    assert!(chat.time_modified.is_some());
    chat.move_item(3, 0);
    assert_eq!(turn_ids(&chat), ["d", "b", "c", "a"]);
    let mut unmoved = chat_of(&["a", "b"]);
    unmoved.move_item(1, 1);
    assert_eq!(turn_ids(&unmoved), ["a", "b"]);
    assert_eq!(unmoved.time_modified, None);
}

#[test]
fn finding_an_unknown_turn_or_message_fails() {
    let chat = chat_of(&["a"]);
    assert_eq!(chat.find_turn("a").unwrap().id, "a");
    assert_eq!(chat.find_message("a-m").unwrap().id(), "a-m");
    let error = chat.find_turn("zz").unwrap_err();
    assert!(matches!(error, Error::TurnNotFound));
    assert_eq!(error.to_string(), "Turn not found.");
    let error = chat.find_message("zz").unwrap_err();
    assert!(matches!(error, Error::MessageNotFound));
    assert_eq!(error.to_string(), "Message not found.");
}

// Operations.

#[test]
fn register_turn_appends_it() {
    let mut chat = chat_of(&["a"]);
    chat.register_turn(turn("x", vec![message("u", Role::User, "Old")], 0));
    let turn = chat.tail_turn().unwrap();
    assert_eq!(turn.id, "x");
    assert_eq!(turn.alternates[0].participant(), "Old");
    assert!(chat.time_modified.is_some());
}

#[test]
fn constructors_stamp_the_selected_persona_and_character() {
    let mut chat = Chat::new(None);
    chat.state.participants.persona.preset = "Ada".to_owned();
    chat.state.participants.character.preset = "Aria".to_owned();

    let human = HumanMessage::new(&chat, "Hello.".to_owned());
    assert!(uuid_shape(&human.id), "{} is not a v4 uuid", human.id);
    assert_ne!(human.id, HumanMessage::new(&chat, String::new()).id);
    assert_eq!(human.role, Role::User);
    assert_eq!(human.participant, "Ada");
    assert_eq!(human.content, "Hello.");
    assert_eq!(human.time_modified, None);
    assert_eq!(human.content_tokens, None);
    assert_eq!(human.content_hash, None);

    let model = ModelMessage::new(&chat);
    assert!(uuid_shape(&model.id), "{} is not a v4 uuid", model.id);
    assert_eq!(model.role, Role::Assistant);
    assert_eq!(model.participant, "Aria");
    assert_eq!(model.content, "");
    assert_eq!(model.time_modified, None);
    assert_eq!(model.provider, None);
    assert_eq!(model.model, None);
    assert_eq!(model.reasoning, "");
    assert_eq!(model.completion_tokens, 0);
    assert_eq!(model.reasoning_tokens, 0);
    assert_eq!(model.reasoning_hash, None);
    assert_eq!(model.duration(), 0.0);
    assert_eq!(model.reply_received_time, None);
    assert_eq!(model.finish_reason, None);
}

#[test]
fn a_human_message_can_speak_as_a_given_participant_and_role() {
    let mut chat = Chat::new(None);
    chat.state.participants.persona.preset = "Ada".to_owned();
    let greeting =
        HumanMessage::with_participant(Role::Assistant, "Nyx".to_owned(), "Hi.".to_owned());
    assert!(uuid_shape(&greeting.id), "{} is not a v4 uuid", greeting.id);
    assert_eq!(greeting.role, Role::Assistant);
    assert_eq!(greeting.participant, "Nyx");
    assert_eq!(greeting.content, "Hi.");
    assert_eq!(greeting.time_modified, None);
    assert_eq!(HumanMessage::new(&chat, String::new()).participant, "Ada");
}

#[test]
fn a_new_turn_holds_its_message_active() {
    let chat = Chat::new(None);
    let message = Message::Human(HumanMessage::new(&chat, "Hello.".to_owned()));
    let turn = Turn::new(message.clone());
    assert!(uuid_shape(&turn.id), "{} is not a v4 uuid", turn.id);
    assert_ne!(turn.id, Turn::new(message.clone()).id);
    assert!(turn.enabled);
    assert_eq!(turn.alternates, [message]);
    assert_eq!(turn.active_message, Some(0));
    assert!(turn.time_modified.is_some());
}

#[test]
fn unregister_turns_removes_known_ids_only() {
    let mut chat = chat_of(&["a", "b", "c"]);
    assert_eq!(chat.unregister_turn("b").unwrap().id, "b");
    assert!(matches!(
        chat.unregister_turn("b"),
        Err(Error::TurnNotFound)
    ));
    assert_eq!(chat.unregister_turns(&["zz", "c", "a"]), ["c", "a"]);
    assert!(chat.turns.is_empty());
    assert!(chat.unregister_turns(&["a"]).is_empty());
}

#[test]
fn move_turn_rejects_an_index_outside_the_turns() {
    let mut chat = chat_of(&["a", "b", "c"]);
    chat.move_turn("a", 2).unwrap();
    assert_eq!(turn_ids(&chat), ["b", "c", "a"]);
    let error = chat.move_turn("a", 3).unwrap_err();
    assert!(matches!(error, Error::InvalidTurnIndex));
    assert_eq!(error.to_string(), "Invalid turn index.");
    assert!(matches!(chat.move_turn("zz", 0), Err(Error::TurnNotFound)));
}

#[test]
fn enable_disable_and_toggle_mark_the_turn_and_chat() {
    let mut chat = chat_of(&["a"]);
    chat.disable_turn("a").unwrap();
    assert!(!chat.turns[0].enabled);
    assert!(chat.turns[0].time_modified.is_some());
    assert!(chat.time_modified.is_some());
    chat.toggle_turn("a").unwrap();
    assert!(chat.turns[0].enabled);
    chat.toggle_turn("a").unwrap();
    assert!(!chat.turns[0].enabled);
    chat.enable_turn("a").unwrap();
    assert!(chat.turns[0].enabled);
}

#[test]
fn cycling_wraps_around() {
    let mut chat = chat(vec![alternates(&["a", "b", "c"], 0)]);
    chat.cycle_turn_left("t").unwrap();
    assert_eq!(chat.turns[0].active_message, Some(2));
    assert!(chat.turns[0].time_modified.is_some());
    assert!(chat.time_modified.is_some());
    chat.cycle_turn_right("t").unwrap();
    assert_eq!(chat.turns[0].active_message, Some(0));
    chat.cycle_turn_right("t").unwrap();
    chat.cycle_turn_right("t").unwrap();
    assert_eq!(chat.turns[0].active_message, Some(2));
    chat.cycle_turn_right("t").unwrap();
    assert_eq!(chat.turns[0].active_message, Some(0));
}

#[test]
fn cycling_a_turn_without_alternates_changes_nothing() {
    let mut chat = chat(vec![turn("t", Vec::new(), 0)]);
    chat.cycle_turn_left("t").unwrap();
    chat.cycle_turn_right("t").unwrap();
    assert_eq!(chat.turns[0].active_message, None);
    assert_eq!(chat.time_modified, None);
}

#[test]
fn append_message_activates_it() {
    let mut chat = chat_of(&["a"]);
    let message = ModelMessage::new(&chat);
    let id = message.id.clone();
    chat.append_message("a", Message::Model(message)).unwrap();
    let turn = &chat.turns[0];
    assert_eq!(alternate_ids(turn), ["a-m", id.as_str()]);
    assert_eq!(turn.active_message, Some(1));
    assert_eq!(turn.alternates[1].participant(), "Assistant");
    assert!(chat.time_modified.is_some());
}

#[test]
fn editing_marks_the_message_turn_and_chat() {
    let mut chat = chat(vec![turn(
        "t",
        vec![user("u"), generated("g", 0.0, 0.0)],
        0,
    )]);
    chat.change_message("u", |message| message.edit("  as given\n".to_owned()))
        .unwrap();
    let Message::Human(message) = &chat.turns[0].alternates[0] else {
        panic!("a human message");
    };
    assert_eq!(message.content, "  as given\n");
    assert!(message.time_modified.is_some());
    assert!(chat.turns[0].time_modified.is_some());
    assert!(chat.time_modified.is_some());

    let mut chat = self::chat(vec![turn("t", vec![generated("g", 0.0, 0.0)], 0)]);
    chat.change_message("g", |message| message.edit("new".to_owned()))
        .unwrap();
    assert_eq!(chat.turns[0].alternates[0].content(), "new");
}

#[test]
fn editing_reasoning_marks_the_model_message_turn_and_chat() {
    let mut model = model("g", 0.0, 0.0);
    model.edit_reasoning("alone".to_owned());
    assert_eq!(model.reasoning, "alone");
    assert!(model.time_modified.is_some());

    let mut chat = chat(vec![turn("t", vec![generated("g", 0.0, 0.0)], 0)]);
    chat.change_message("g", |message| {
        if let Message::Model(model) = message {
            model.edit_reasoning("because".to_owned());
        }
    })
    .unwrap();
    let Message::Model(model) = &chat.turns[0].alternates[0] else {
        panic!("a model message");
    };
    assert_eq!(model.reasoning, "because");
    assert!(model.time_modified.is_some());
    assert!(chat.turns[0].time_modified.is_some());
    assert!(chat.time_modified.is_some());
    assert!(matches!(
        chat.change_message("zz", |_| ()),
        Err(Error::MessageNotFound)
    ));
}

#[test]
fn deleting_the_last_alternate_unregisters_the_turn() {
    let mut chat = chat(vec![
        alternates(&["a", "b"], 1),
        turn("u", vec![user("c")], 0),
    ]);
    assert!(!chat.delete_message("b").unwrap());
    assert_eq!(alternate_ids(&chat.turns[0]), ["a"]);
    assert_eq!(chat.turns[0].active_message, Some(0));
    assert!(chat.time_modified.is_some());
    assert!(chat.delete_message("a").unwrap());
    assert_eq!(turn_ids(&chat), ["u"]);
    assert!(matches!(
        chat.delete_message("a"),
        Err(Error::MessageNotFound)
    ));
}

#[test]
fn swiping_is_refused_off_the_tail_turn() {
    let mut chat = chat(vec![
        alternates(&["a", "b"], 0),
        turn("u", vec![user("c"), user("d")], 0),
    ]);
    assert_eq!(chat.swipe_message_left("a").unwrap(), None);
    assert_eq!(chat.swipe_message_right("b").unwrap(), None);
    assert_eq!(chat.turns[0].active_message, Some(0));
    assert_eq!(chat.time_modified, None);
    assert_eq!(chat.swipe_message_right("c").unwrap().unwrap().id(), "d");
    assert_eq!(chat.swipe_message_right("c").unwrap().unwrap().id(), "c");
    assert_eq!(chat.swipe_message_left("c").unwrap().unwrap().id(), "d");
    assert!(chat.time_modified.is_some());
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
    assert_eq!(chat.time_modified, None);
    chat.rename("  Tea \n\n with\tAria ").unwrap();
    assert_eq!(chat.name.as_deref(), Some("Tea with Aria"));
    assert!(chat.time_modified.is_some());
}

#[test]
fn excerpt_is_the_tail_turns_active_content_collapsed() {
    assert_eq!(Chat::new(None).excerpt(), "");
    assert_eq!(chat(vec![turn("t", Vec::new(), 0)]).excerpt(), "");
    let first = Message::Human(HumanMessage {
        content: "first".to_owned(),
        ..human("a", Role::User, "User")
    });
    let active = Message::Human(HumanMessage {
        content: "  Hello,\n\n  there. ".to_owned(),
        ..human("b", Role::User, "User")
    });
    let chat = chat(vec![
        turn("s", vec![first.clone()], 0),
        turn("t", vec![first, active], 1),
    ]);
    assert_eq!(chat.excerpt(), "Hello, there.");
}

#[test]
fn message_duration_is_zero_for_a_human_message_and_summed_for_a_model_message() {
    assert_eq!(user("a").duration(), 0.0);
    assert_eq!(model("g", 1.5, 0.25).duration(), 1.75);
    assert_eq!(generated("g", 1.5, 0.25).duration(), 1.75);
}

#[test]
fn chat_duration_rounds_the_active_messages_sum() {
    assert_eq!(Chat::new(None).duration(), 0);
    let chat_with = |durations: &[f64]| {
        chat(
            durations
                .iter()
                .enumerate()
                .map(|(i, &d)| {
                    turn(
                        &i.to_string(),
                        vec![
                            generated(&format!("m{i}"), d, 0.0),
                            generated("x", 99.0, 0.0),
                        ],
                        0,
                    )
                })
                .chain([turn("u", vec![user("u")], 0)])
                .collect(),
        )
    };
    assert_eq!(chat_with(&[1.25, 1.25]).duration(), 2);
    assert_eq!(chat_with(&[1.75, 1.75]).duration(), 4);
    assert_eq!(chat_with(&[1.2, 0.2]).duration(), 1);
}

// Bundle conversion.

fn transcript() -> Vec<Turn> {
    vec![
        turn("t1", vec![message("m1", Role::User, "Ada"), user("m2")], 0),
        turn(
            "t2",
            vec![
                message("m3", Role::Assistant, "Aria"),
                generated("m4", 0.0, 0.0),
                Message::Model(ModelMessage {
                    content: " Last\n reply ".to_owned(),
                    ..model("m5", 2.0, 0.5)
                }),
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
fn to_bundle_derives_the_metadata() {
    let mut chat = chat(transcript());
    chat.name = Some("Tea".to_owned());
    chat.time_saved = Some(ts("2026-08-02T10:05:00.000000Z"));
    chat.state.participants.persona.preset = "Ada".to_owned();
    let bundle = chat.to_bundle();
    assert_eq!(
        bundle.meta,
        Meta {
            id: chat.id.clone(),
            name: Some("Tea".to_owned()),
            time_created: chat.time_created,
            time_modified: None,
            time_saved: Some(ts("2026-08-02T10:05:00.000000Z")),
            duration: 2,
            turn_count: 3,
            last_message_excerpt: "m8 says hi".to_owned(),
            persona: "Ada".to_owned(),
            personas: vec!["Ada".to_owned(), "User".to_owned()],
            character: "Assistant".to_owned(),
            characters: vec![
                "Aria".to_owned(),
                "Assistant".to_owned(),
                "Narrator".to_owned(),
            ],
        }
    );
    assert_eq!(bundle.state, chat.state);
    assert_eq!(bundle.turns, chat.turns);
}

fn bundle() -> Bundle {
    let mut chat = chat(transcript());
    chat.id = "c".to_owned();
    chat.time_created = ts("2026-08-02T10:00:00.000000Z");
    chat.time_modified = Some(ts("2026-08-02T10:04:00.000000Z"));
    chat.time_saved = Some(ts("2026-08-02T10:05:00.000000Z"));
    chat.name = Some("Tea".to_owned());
    chat.to_bundle()
}

#[test]
fn from_bundle_then_to_bundle_round_trips() {
    let bundle = bundle();
    let chat = Chat::from_bundle(bundle.clone());
    assert_eq!(chat.id, "c");
    assert_eq!(chat.name.as_deref(), Some("Tea"));
    assert_eq!(chat.time_modified, bundle.meta.time_modified);
    assert_eq!(chat.time_saved, bundle.meta.time_saved);
    assert_eq!(chat.to_bundle(), bundle);
}

#[test]
fn from_bundle_reads_only_the_identity_and_times_of_the_metadata() {
    let mut bundle = bundle();
    bundle.meta.duration = 99;
    bundle.meta.personas.clear();
    bundle.meta.last_message_excerpt = "stale".to_owned();
    assert_eq!(Chat::from_bundle(bundle).to_bundle(), self::bundle());
}

#[test]
fn from_bundle_selects_the_default_prompt_items_for_none() {
    let mut bundle = bundle();
    let prompt = &mut bundle.state.prompt;
    prompt.system_prompt.preset = None;
    prompt.context_template.preset = None;
    prompt.instruct_template.preset = None;
    let prompt = Chat::from_bundle(bundle).state.prompt;
    assert_eq!(prompt.system_prompt.preset.as_deref(), Some("Default"));
    assert_eq!(prompt.context_template.preset.as_deref(), Some("Default"));
    assert_eq!(
        prompt.instruct_template.preset.as_deref(),
        Some("Raw role labels")
    );
}

#[test]
fn a_new_chat_selects_the_shipped_defaults() {
    let chat = Chat::new(Some("Tea".to_owned()));
    let other = Chat::new(None);
    assert_ne!(chat.id, other.id);
    let id = uuid_shape(&chat.id);
    assert!(id, "{} is not a v4 uuid", chat.id);
    assert_eq!(chat.name.as_deref(), Some("Tea"));
    assert_eq!(chat.time_modified, None);
    assert_eq!(chat.state.connection.preset, None);
    assert_eq!(chat.state.samplers.chat_completions.preset, None);
    assert_eq!(chat.state.samplers.text_completions.preset, None);
    assert_eq!(chat.state.participants.persona.preset, "User");
    assert_eq!(chat.state.participants.character.preset, "Assistant");
    assert!(chat.turns.is_empty());
}

/// Whether `id` is a lowercase hyphenated version 4, variant 1 uuid.
fn uuid_shape(id: &str) -> bool {
    let bytes = id.as_bytes();
    id.len() == 36
        && [8, 13, 18, 23].iter().all(|&i| bytes[i] == b'-')
        && id
            .chars()
            .all(|c| c == '-' || c.is_ascii_digit() || ('a'..='f').contains(&c))
        && bytes[14] == b'4'
        && b"89ab".contains(&bytes[19])
}

// Loading with normalization.

/// A config holding every item the full state names.
fn full_config() -> Config {
    Config::from_value(&json!({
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
    }))
    .unwrap()
}

fn overrides(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

/// A bundle selecting every item of [`full_config`], each selection with overrides.
fn full_bundle(turns: Vec<Turn>) -> Bundle {
    let mut bundle = bundle();
    bundle.turns = turns;
    let state = &mut bundle.state;
    state.connection.preset = Some("Local".to_owned());
    state.connection.overrides = overrides(json!({"port": 5002}));
    state.samplers.chat_completions.preset = Some("Creative".to_owned());
    state.samplers.chat_completions.overrides = overrides(json!({"temperature": 1.2}));
    state.samplers.chat_completions.hidden_groups = vec!["penalties".to_owned()];
    state.samplers.text_completions.preset = Some("Precise".to_owned());
    state.samplers.text_completions.overrides = overrides(json!({"top_k": 40}));
    state.prompt.system_prompt.preset = Some("Neutral".to_owned());
    state.prompt.system_prompt.overrides = overrides(json!({"content": "Be terse."}));
    state.prompt.context_template.preset = Some("Story".to_owned());
    state.prompt.instruct_template.preset = Some("Plain".to_owned());
    state.participants.persona.preset = "Ada".to_owned();
    state.participants.persona.overrides = overrides(json!({"description": "Tired."}));
    state.participants.character.preset = "Aria".to_owned();
    state.participants.character.overrides = overrides(json!({"scenario": "Tea."}));
    bundle
}

/// The files of a bundle written into `dir` in a form no rewrite produces: `state.json`
/// compact, and every line of `messages.jsonl` with a trailing space.
struct Written {
    state: String,
    messages: String,
}

fn write_marked(dir: &Path, bundle: &Bundle) -> Written {
    bundle.write(dir).unwrap();
    let state: Value = serde_json::from_str(&state_to_string(&bundle.state)).unwrap();
    let written = Written {
        state: state.to_string(),
        messages: messages_to_string(&bundle.turns).replace('\n', " \n"),
    };
    fs::write(dir.join("state.json"), &written.state).unwrap();
    fs::write(dir.join("messages.jsonl"), &written.messages).unwrap();
    written
}

fn read(dir: &Path, name: &str) -> String {
    fs::read_to_string(dir.join(name)).unwrap()
}

fn loaded_turns() -> Vec<Turn> {
    vec![turn(
        "t",
        vec![
            message("a", Role::User, "Ada"),
            message("b", Role::Assistant, "Aria"),
            generated("c", 1.0, 0.5),
        ],
        0,
    )]
}

#[test]
fn loading_with_every_item_present_changes_and_rewrites_nothing() {
    let dir = scratch("present");
    let bundle = full_bundle(loaded_turns());
    let written = write_marked(&dir, &bundle);
    let chat = Chat::load(&dir, &full_config()).unwrap();
    assert_eq!(chat.state, bundle.state);
    assert_eq!(chat.turns, bundle.turns);
    assert_eq!(read(&dir, "state.json"), written.state);
    assert_eq!(read(&dir, "messages.jsonl"), written.messages);
}

#[test]
fn loading_with_every_item_absent_resets_each_selection() {
    let dir = scratch("absent");
    let bundle = full_bundle(loaded_turns());
    let written = write_marked(&dir, &bundle);
    let chat = Chat::load(&dir, &Config::default()).unwrap();

    let mut expected = bundle.state.clone();
    expected.connection.preset = None;
    expected.samplers.chat_completions.preset = None;
    expected.samplers.chat_completions.overrides.clear();
    expected.samplers.text_completions.preset = None;
    expected.samplers.text_completions.overrides.clear();
    expected.prompt.system_prompt.preset = Some("Default".to_owned());
    expected.prompt.system_prompt.overrides.clear();
    expected.prompt.context_template.preset = Some("Default".to_owned());
    expected.prompt.instruct_template.preset = Some("Raw role labels".to_owned());
    expected.participants.persona.preset = "User".to_owned();
    expected.participants.persona.overrides.clear();
    expected.participants.character.preset = "Assistant".to_owned();
    expected.participants.character.overrides.clear();
    assert_eq!(chat.state, expected);
    assert_eq!(
        chat.state.connection.overrides,
        overrides(json!({"port": 5002}))
    );
    assert_eq!(
        chat.state.samplers.chat_completions.hidden_groups,
        ["penalties"]
    );
    assert_eq!(chat.turns, bundle.turns);
    assert_eq!(read(&dir, "state.json"), state_to_string(&expected));
    assert_eq!(read(&dir, "messages.jsonl"), written.messages);
}

#[test]
fn loading_resets_only_the_selection_whose_item_is_absent() {
    type Remove = fn(&mut Config);
    let cases: [(&str, Remove); 9] = [
        ("connection", |c| c.connection_presets.clear()),
        ("chat_completions", |c| {
            c.sampler_presets.chat_completions.clear()
        }),
        ("text_completions", |c| {
            c.sampler_presets.text_completions.clear()
        }),
        ("system_prompt", |c| {
            c.system_prompts.retain(|i| i.name != "Neutral")
        }),
        ("context_template", |c| {
            c.context_templates.retain(|i| i.name != "Story")
        }),
        ("instruct_template", |c| {
            c.instruct_templates.retain(|i| i.name != "Plain")
        }),
        ("persona", |c| c.personas.retain(|i| i.name != "Ada")),
        ("character", |c| c.characters.retain(|i| i.name != "Aria")),
        ("none", |_| {}),
    ];
    let full = Chat::load(
        &{
            let dir = scratch("only-full");
            write_marked(&dir, &full_bundle(loaded_turns()));
            dir
        },
        &full_config(),
    )
    .unwrap()
    .state;
    for (kind, remove) in cases {
        let dir = scratch(&format!("only-{kind}"));
        let written = write_marked(&dir, &full_bundle(loaded_turns()));
        let mut config = full_config();
        remove(&mut config);
        let state = Chat::load(&dir, &config).unwrap().state;
        let mut expected = full.clone();
        match kind {
            "connection" => expected.connection.preset = None,
            "chat_completions" => {
                expected.samplers.chat_completions.preset = None;
                expected.samplers.chat_completions.overrides.clear();
            }
            "text_completions" => {
                expected.samplers.text_completions.preset = None;
                expected.samplers.text_completions.overrides.clear();
            }
            "system_prompt" => {
                expected.prompt.system_prompt.preset = Some("Default".to_owned());
                expected.prompt.system_prompt.overrides.clear();
            }
            "context_template" => {
                expected.prompt.context_template.preset = Some("Default".to_owned())
            }
            "instruct_template" => {
                expected.prompt.instruct_template.preset = Some("Raw role labels".to_owned())
            }
            "persona" => {
                expected.participants.persona.preset = "User".to_owned();
                expected.participants.persona.overrides.clear();
            }
            "character" => {
                expected.participants.character.preset = "Assistant".to_owned();
                expected.participants.character.overrides.clear();
            }
            _ => {}
        }
        assert_eq!(state, expected, "{kind}");
        let rewritten = if kind == "none" {
            written.state.clone()
        } else {
            state_to_string(&expected)
        };
        assert_eq!(read(&dir, "state.json"), rewritten, "{kind}");
        assert_eq!(read(&dir, "messages.jsonl"), written.messages, "{kind}");
    }
}

#[test]
fn loading_a_directory_without_a_chat_fails() {
    let dir = scratch("missing");
    assert!(matches!(
        Chat::load(&dir, &Config::default()),
        Err(Error::NotAChat { .. })
    ));
}
